#include <algorithm>
#include <array>
#include <charconv>
#include <cstdint>
#include <iostream>
#include <limits>
#include <nlohmann/json.hpp>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

namespace {
using nlohmann::json;
using Count = std::uint64_t;

void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}

json parse(std::string_view raw) {
  require(raw.find('\0') == raw.npos, "NUL in replica evidence");
  using Event = json::parse_event_t;
  std::vector<std::set<std::string>> keys;
  return json::parse(raw, [&](int depth, Event event, json &value) {
    require(depth <= 32, "replica evidence nesting exceeds 32");
    if (event == Event::object_start)
      keys.emplace_back();
    else if (event == Event::key)
      require(keys.back().insert(value.get<std::string>()).second,
              "duplicate key in replica evidence");
    else if (event == Event::object_end)
      keys.pop_back();
    return true;
  });
}

bool hex(std::string_view value, std::size_t length) {
  return value.size() == length &&
         value.find_first_not_of("0123456789abcdef") == value.npos;
}

Count counter(std::string_view value) {
  Count parsed = 0;
  const auto end = value.data() + value.size();
  const auto [tail, status] = std::from_chars(value.data(), end, parsed);
  require(status == std::errc{} && tail == end, "invalid unsigned fsck count");
  return parsed;
}

Count counter(const json &value) {
  require(value.is_number_unsigned(), "invalid unsigned replica count");
  return value.get<Count>();
}

void add(Count &total, Count increment) {
  require(increment <= std::numeric_limits<Count>::max() - total,
          "replica byte or block count overflow");
  total += increment;
}

json namespace_files(const std::string &text, const std::string &pool) {
  const std::regex directory{R"(^/lab/objects(?:/[a-f0-9]{32})? <dir>$)"};
  const std::regex file{
      R"(^(/lab/objects/[a-f0-9]{32}/[0-9]+) ([0-9]+) bytes, replicated: replication=3, ([0-9]+) block\(s\): +OK$)"};
  const std::regex block{
      R"(^([0-9]+)\. ([^ ]+):(blk_-?[0-9]+)_[0-9]+ len=([0-9]+) Live_repl=3(?: |$))"};
  const std::regex location{
      R"(DatanodeInfoWithStorage\[([^,]+),([^,]+),DISK\])"};
  std::istringstream input(text);
  json files = json::object();
  std::set<std::string> identities;
  std::string current;
  Count expected_blocks = 0, current_bytes = 0, healthy = 0;
  auto finish = [&] {
    if (current.empty())
      return;
    const auto &entry = files.at(current);
    require(expected_blocks > 0 &&
                entry.at("blocks").size() == expected_blocks &&
                current_bytes == counter(entry.at("bytes")),
            "fsck block totals do not match the published file");
    current.clear();
  };
  for (std::string line; std::getline(input, line);) {
    if (line == "Status: HEALTHY") {
      ++healthy;
      finish();
    } else if (line.starts_with('/')) {
      finish();
      if (std::regex_match(line, directory))
        continue;
      std::smatch fields;
      require(std::regex_match(line, fields, file),
              "unknown or under-replicated published file in fsck");
      current = fields[1].str();
      require(!files.contains(current), "duplicate published file in fsck");
      expected_blocks =
          counter(std::string_view(fields[3].first, fields[3].second));
      current_bytes = 0;
      files[current] = {{"bytes", counter(std::string_view(fields[2].first,
                                                           fields[2].second))},
                        {"blocks", json::array()}};
    } else if (line.find(":blk_") != line.npos) {
      std::smatch fields;
      require(!current.empty() && std::regex_search(line, fields, block),
              "missing or under-replicated published block in fsck");
      auto &blocks = files.at(current).at("blocks");
      require(fields[2].str() == pool &&
                  counter(std::string_view(fields[1].first,
                                           fields[1].second)) == blocks.size(),
              "HDFS block pool or sequence differs from the file plan");
      std::set<std::string> hosts, stores;
      std::size_t locations = 0;
      for (auto item = std::sregex_iterator(line.begin(), line.end(), location);
           item != std::sregex_iterator(); ++item) {
        hosts.insert((*item)[1].str());
        stores.insert((*item)[2].str());
        ++locations;
      }
      require(locations == 3 && hosts.size() == 3 && stores.size() == 3,
              "published block lacks three distinct native storage locations");
      const auto identifier = fields[3].str();
      require(identities.insert(identifier).second,
              "duplicate physical block ID");
      const auto bytes =
          counter(std::string_view(fields[4].first, fields[4].second));
      add(current_bytes, bytes);
      blocks.push_back({{"id", identifier}, {"bytes", bytes}});
    }
  }
  finish();
  require(healthy == 1 && !files.empty(), "no complete healthy fsck namespace");
  return files;
}

json plan(const json &request) {
  const auto pool = request.at("blockpool").get<std::string>();
  require(pool.starts_with("BP-") && pool.size() > 3 && pool.size() <= 255 &&
              pool.find_first_of("/\\ \t\r\n") == pool.npos &&
              pool.find('\0') == pool.npos,
          "invalid fixture block pool identity");
  auto files = namespace_files(request.at("fsck").get<std::string>(), pool);
  const auto &witnesses = request.at("witnesses");
  require(witnesses.is_object() && !witnesses.empty(),
          "no HDFS case witnesses");
  auto expected = json::object();
  for (const auto &[run, witness] : witnesses.items()) {
    require(hex(run, 32), "invalid journal run identity");
    const auto &raw = witness.at("journal").get_ref<const std::string &>();
    require(raw.empty() || raw.ends_with('\n'), "incomplete HDFS journal");
    std::istringstream journal(raw);
    json attempts = json::object();
    std::set<std::string> terminal;
    Count acks = 0;
    for (std::string line; std::getline(journal, line);) {
      const auto event = parse(line);
      const auto stage = event.at("event").get<std::string>();
      const auto path = event.at("path").get<std::string>();
      const auto expected_path = "/lab/objects/" + run + "/" +
                                 std::to_string(counter(event.at("sequence")));
      const auto bytes = counter(event.at("bytes"));
      const auto digest = event.at("sha256").get<std::string>();
      require(path == expected_path && bytes > 0 && hex(digest, 64),
              "journal object path, size or digest differs");
      const json body{{"bytes", bytes}, {"sha256", digest}};
      if (stage == "attempt") {
        require(!attempts.contains(path), "duplicate HDFS attempt");
        attempts[path] = body;
        continue;
      }
      require((stage == "ack" || stage == "ambiguous") &&
                  attempts.contains(path) && attempts.at(path) == body &&
                  terminal.insert(path).second,
              "HDFS terminal record lacks a matching unique attempt");
      if (stage == "ack") {
        ++acks;
        require(files.contains(path), "acknowledged file missing from fsck");
      }
    }
    require(acks == counter(witness.at("acks")),
            "live verifier and journal acknowledge different counts");
    for (const auto &[path, body] : attempts.items()) {
      if (files.contains(path))
        expected[path] = body;
    }
  }
  require(expected.size() == files.size(), "unwitnessed file in fsck");
  for (const auto &[path, file] : files.items())
    require(file.at("bytes") == expected.at(path).at("bytes"),
            "published file size differs from witness");
  return {{"expected", std::move(expected)}, {"files", std::move(files)}};
}

json verify(const json &request) {
  const auto layout = plan(request);
  const auto &files = layout.at("files");
  const auto &expected = layout.at("expected");
  const auto &copies = request.at("copies");
  require(copies.is_object() && copies.size() == 3,
          "replica proof lacks physical node coverage");
  const auto expected_bodies = expected.dump();
  for (const auto *role : {"dn1", "dn2", "dn3"}) {
    if (!copies.contains(role) || copies.at(role).dump() != expected_bodies)
      throw std::runtime_error(
          std::string("wrong or incomplete physical replica bodies on ") +
          role);
  }
  Count blocks = 0, bytes = 0;
  for (const auto &file : files) {
    add(bytes, counter(file.at("bytes")));
    add(blocks, file.at("blocks").size());
  }
  return {{"published_files", files.size()},
          {"blocks", blocks},
          {"logical_body_bytes", bytes},
          {"copies", copies},
          {"all_three_physical_hashes_match", true}};
}
} // namespace

nlohmann::json verify_fence(std::string_view mode,
                            const nlohmann::json &request);
nlohmann::json verify_witness_archive(const nlohmann::json &request);

int main(int argc, char **argv) {
  try {
    require(argc == 2,
            "usage: hdfs-replica-evidence "
            "plan|verify|fence-preflight|fence-paused|fence-complete|witness-archive");
    const std::string_view command(argv[1]);
    if (command == "--source-sha256") {
      std::cout << HDFS_EVIDENCE_SOURCE_SHA256 << '\n';
      return 0;
    }
    std::string request;
    const std::size_t limit = 16 * 1024 * 1024;
    std::array<char, 4096> buffer;
    while (std::cin) {
      std::cin.read(buffer.data(), buffer.size());
      request.append(buffer.data(),
                     static_cast<std::size_t>(std::cin.gcount()));
      require(request.size() <= limit,
              "replica evidence request exceeds 16 MiB");
    }
    require(!std::cin.bad(), "cannot read replica evidence request");
    const auto input = parse(request);
    nlohmann::json result;
    if (command == "plan")
      result = plan(input);
    else if (command == "verify")
      result = verify(input);
    else if (command == "witness-archive")
      result = verify_witness_archive(input);
    else
      result = verify_fence(command, input);
    std::cout << result.dump() << '\n';
    std::cout.flush();
    return std::cout ? 0 : 1;
  } catch (const std::exception &error) {
    std::cerr << "hdfs-replica-evidence: " << error.what() << '\n';
    return 2;
  }
}
