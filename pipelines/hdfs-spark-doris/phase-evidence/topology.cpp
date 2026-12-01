#include <charconv>
#include <cstdint>
#include <limits>
#include <map>
#include <optional>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>

#include <nlohmann/json.hpp>

namespace {
using Json = nlohmann::json;
using Count = std::uint64_t;

void require(bool valid, std::string_view message) {
  if (!valid)
    throw std::runtime_error(std::string(message));
}

Count number(const std::string &text) {
  Count value = 0;
  const auto [end, error] =
      std::from_chars(text.data(), text.data() + text.size(), value);
  require(error == std::errc{} && end == text.data() + text.size(),
          "Invalid topology counter");
  return value;
}

std::set<std::string> unique(const Json &rows, const char *field) {
  std::set<std::string> values;
  for (const auto &row : rows) {
    const auto key = row.at(field).get<std::string>();
    require(!key.empty() && values.insert(key).second,
            std::string("Repeated or empty topology field: ") + field);
  }
  return values;
}

Json doris_topology(const Json &events) {
  const std::set<std::string> queries{"SHOW FRONTENDS", "SHOW BACKENDS",
                                      "SHOW TABLETS FROM pipeline.orders",
                                      "SHOW TABLETS FROM pipeline.regions"};
  std::map<std::string, Json> native;
  require(events.is_array(), "Doris topology records must be an array");
  for (const auto &event : events) {
    const auto query = event.value("query", std::string{});
    if (queries.contains(query))
      require(native.emplace(query, event.at("rows")).second,
              "Repeated Doris topology query");
  }
  require(native.size() == queries.size(), "Missing Doris topology query");
  const auto &frontends = native.at("SHOW FRONTENDS");
  const auto &backends = native.at("SHOW BACKENDS");
  require(frontends.is_array() && frontends.size() == 3 &&
              backends.is_array() && backends.size() == 3,
          "Three frontends and three backends required");
  unique(frontends, "Name");
  unique(frontends, "Host");
  unique(backends, "Host");
  const auto backend_ids = unique(backends, "BackendId");
  unsigned leaders = 0;
  for (const auto &row : frontends) {
    require(row.at("Alive") == "true" && row.at("Role") == "FOLLOWER" &&
                (row.at("IsMaster") == "true" || row.at("IsMaster") == "false"),
            "Expected three live voting frontends with a known role");
    leaders += row.at("IsMaster") == "true";
  }
  require(leaders == 1, "Expected one Doris frontend leader");
  for (const auto &row : backends)
    require(row.at("Alive") == "true", "Expected three live backends");
  std::set<std::string> tablets;
  for (const auto *query : {"SHOW TABLETS FROM pipeline.orders",
                            "SHOW TABLETS FROM pipeline.regions"}) {
    const auto &rows = native.at(query);
    require(rows.is_array() && rows.size() == 9, "Expected nine tablet copies");
    std::map<std::string, Json> grouped;
    for (const auto &row : rows) {
      require(row.at("State") == "NORMAL", "Doris tablet is not normal");
      grouped[row.at("TabletId").get<std::string>()].push_back(row);
    }
    require(grouped.size() == 3, "Expected three tablets per table");
    for (const auto &[id, replicas] : grouped) {
      require(!id.empty() && tablets.insert(id).second &&
                  unique(replicas, "BackendId") == backend_ids,
              "Tablet copies do not match the three live backends");
      const auto &version = replicas.front().at("Version");
      number(version.get<std::string>());
      for (const auto &replica : replicas)
        require(replica.at("Version") == version,
                "Doris tablet versions differ");
    }
  }
  return {{"voting_fes", frontends.size()},
          {"live_bes", backends.size()},
          {"tablets", tablets.size()},
          {"current_replicas", tablets.size() * backend_ids.size()}};
}

std::optional<std::map<std::string, Count>>
hdfs_blocks(const std::string &text) {
  static const std::regex block(
      R"(^\s*[0-9]+\. BP-[^:\s]+:(blk_-?[0-9]+)_[0-9]+ len=([0-9]+) Live_repl=([0-9]+)(\s.*)?$)");
  static const std::regex total(
      R"(^\s*Total blocks \(validated\):\s*([0-9]+)(\s.*)?$)");
  std::map<std::string, Count> expected;
  std::optional<Count> declared;
  bool healthy = false;
  std::smatch match;
  std::istringstream lines(text);
  for (std::string line; std::getline(lines, line);) {
    if (line.starts_with("Status:")) {
      if (healthy || line != "Status: HEALTHY")
        return std::nullopt;
      healthy = true;
    } else if (std::regex_match(line, match, block)) {
      if (match[3] != "3" ||
          !expected.emplace(match[1].str(), number(match[2])).second)
        return std::nullopt;
    } else if (std::regex_match(line, match, total)) {
      if (declared)
        return std::nullopt;
      declared = number(match[1]);
    }
  }
  if (!healthy || expected.empty() || !declared || *declared != expected.size())
    return std::nullopt;
  return expected;
}

Json hdfs_replicas(const std::map<std::string, Count> &expected,
                   const Json &copies) {
  require(copies.is_object() && copies.size() == 3,
          "Three DataNode body rosters required");
  std::map<std::string, std::string> hashes;
  for (const auto *role : {"dn1", "dn2", "dn3"}) {
    const auto &rows = copies.at(role);
    require(rows.is_array(), "Invalid DataNode body roster");
    std::set<std::string> seen;
    for (const auto &row : rows) {
      const auto id = row.at("block").get<std::string>();
      const auto found = expected.find(id);
      if (found == expected.end())
        continue; // DataNode inventories also include input and staging blocks.
      const auto hash = row.at("sha256").get<std::string>();
      require(seen.insert(id).second && row.at("bytes").is_number_unsigned() &&
                  row.at("bytes") == found->second && hash.size() == 64 &&
                  hash.find_first_not_of("0123456789abcdef") == hash.npos,
              "Invalid or repeated physical block on one DataNode");
      const auto [entry, inserted] = hashes.emplace(id, hash);
      require(inserted || entry->second == hash,
              "Physical HDFS block bodies differ");
    }
    require(seen.size() == expected.size(),
            "Published block missing from a DataNode");
  }
  Count bytes = 0;
  for (const auto &[id, size] : expected) {
    require(size <= std::numeric_limits<Count>::max() / 3 - bytes,
            "Published HDFS block byte count overflows");
    bytes += size;
  }
  return {{"published_blocks", expected.size()},
          {"physical_copies", 3 * expected.size()},
          {"bytes_read", 3 * bytes}};
}
} // namespace

nlohmann::json verify_topology(std::string_view mode,
                               const nlohmann::json &request) {
  if (mode == "doris-topology")
    return doris_topology(request.at("events"));
  require(mode == "hdfs-replicas" || mode == "hdfs-recovered",
          "Unknown phase operation");
  const auto expected = hdfs_blocks(request.at("fsck").get<std::string>());
  if (mode == "hdfs-recovered")
    return expected.has_value();
  require(expected.has_value(),
          "Published HDFS block roster is incomplete or degraded");
  return hdfs_replicas(*expected, request.at("copies"));
}
