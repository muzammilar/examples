#include "report.hpp"
#include <charconv>
#include <map>
#include <set>
#include <sstream>
#include <stdexcept>
#include <vector>

namespace retained {
std::string_view health_source_sha256() { return RETAINED_SOURCE_SHA256; }
namespace {
using nlohmann::json;
void require(bool value, const char *message) {
  if (!value)
    throw std::runtime_error(message);
}
std::uint64_t count(const json &value) {
  require(value.is_number_unsigned() ||
              (value.is_number_integer() && value.get<std::int64_t>() >= 0),
          "expected nonnegative native counter");
  return value.get<std::uint64_t>();
}
std::set<std::uint64_t> ids(const json &values) {
  require(values.is_array(), "expected native member array");
  std::set<std::uint64_t> result;
  for (const auto &value : values)
    require(result.insert(count(value)).second, "duplicate native member");
  return result;
}
const std::set<std::uint64_t> brokers{4, 5, 6};
const std::map<std::string, std::uint64_t> required_topics{
    {"__consumer_offsets", 50}, {"__transaction_state", 50},
    {"connect-configs", 1},     {"connect-offsets", 25},
    {"connect-status", 5},      {"orders", 6},
    {"orders.enriched", 6},     {"pg.public.customers", 6}};
using Partitions = std::map<std::string, std::set<std::uint64_t>>;
Partitions inventory(const json &rows) {
  require(rows.is_array() && !rows.empty(), "native partitions unavailable");
  Partitions result;
  for (const auto &row : rows) {
    const auto topic = row.at("topic").get<std::string>();
    require(!topic.empty() && topic.size() <= 249 && topic != "." &&
                topic != ".." &&
                topic.find_first_not_of("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKL"
                                        "MNOPQRSTUVWXYZ0123456789._-") ==
                    topic.npos &&
                result[topic].insert(count(row.at("partition"))).second,
            "duplicate or invalid native partition");
  }
  return result;
}
bool partitions(const json &rows) {
  const auto topics = inventory(rows);
  bool ready = true;
  for (const auto &row : rows) {
    const auto &leader = row.at("leader");
    require(leader.is_number_integer(), "invalid native leader");
    ready &= ids(row.at("replicas")) == brokers &&
             ids(row.at("isr")) == brokers &&
             (leader.is_number_unsigned() || leader.get<std::int64_t>() >= 0) &&
             brokers.contains(leader.get<std::uint64_t>());
  }
  for (const auto &[topic, wanted] : required_topics) {
    const auto found = topics.find(topic);
    ready &= found != topics.end() && found->second.size() == wanted;
  }
  for (const auto &[topic, found] : topics) {
    const auto size =
        required_topics.contains(topic) ? required_topics.at(topic) : 6;
    ready &= found.size() == size && *found.begin() == 0 &&
             *found.rbegin() == size - 1;
  }
  return ready;
}
std::string trim(std::string text) {
  const auto first = text.find_first_not_of(" \t\r");
  if (first == text.npos)
    return {};
  return text.substr(first, text.find_last_not_of(" \t\r") - first + 1);
}
std::int64_t decimal(const std::string &text) {
  std::int64_t value = 0;
  const auto parsed =
      std::from_chars(text.data(), text.data() + text.size(), value);
  require(!text.empty() && parsed.ec == std::errc{} &&
              parsed.ptr == text.data() + text.size(),
          "invalid native quorum number");
  return value;
}
bool quorum(const std::string &text) {
  require(text.find('\0') == text.npos, "raw NUL in native quorum");
  std::map<std::string, std::string> fields;
  std::istringstream input(text);
  for (std::string line; std::getline(input, line);) {
    if (trim(line).empty())
      continue;
    const auto colon = line.find(':');
    require(colon != line.npos && fields
                                      .emplace(trim(line.substr(0, colon)),
                                               trim(line.substr(colon + 1)))
                                      .second,
            "invalid or duplicate native quorum field");
  }
  std::vector<std::set<std::string>> keys;
  const auto voters = json::parse(
      fields.at("CurrentVoters"),
      [&](int, json::parse_event_t event, json &value) {
        if (event == json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == json::parse_event_t::key)
          require(keys.back().insert(value.get<std::string>()).second,
                  "duplicate native voter field");
        else if (event == json::parse_event_t::object_end)
          keys.pop_back();
        return true;
      });
  require(voters.is_array(), "invalid native voters");
  json members = json::array();
  for (const auto &voter : voters)
    members.push_back(voter.at("id"));
  const auto leader = decimal(fields.at("LeaderId"));
  return ids(members) == std::set<std::uint64_t>{1, 2, 3} && leader >= 1 &&
         leader <= 3 && decimal(fields.at("MaxFollowerLag")) == 0;
}
bool logs(const json &value, const json &rows) {
  const auto topics = inventory(rows);
  std::set<std::string> expected;
  for (const auto &[topic, partitions] : topics)
    for (const auto partition : partitions)
      expected.insert(topic + "-" + std::to_string(partition));
  const auto &entries = value.at("brokers");
  require(entries.is_array(), "invalid native log inventory");
  std::set<std::uint64_t> seen;
  bool ready = true;
  for (const auto &broker : entries) {
    require(seen.insert(count(broker.at("broker"))).second,
            "duplicate native log broker");
    const auto &directories = broker.at("logDirs");
    require(directories.is_array(), "invalid native log directories");
    std::set<std::string> paths, actual;
    for (const auto &directory : directories) {
      const auto path = directory.at("logDir").get<std::string>();
      require(!path.empty() && paths.insert(path).second,
              "duplicate or empty native log path");
      ready &= path == "/var/lib/kafka/data";
      if (!directory.at("error").is_null()) {
        ready = false;
        continue;
      }
      const auto &parts = directory.at("partitions");
      require(parts.is_array(), "invalid native log partitions");
      for (const auto &part : parts) {
        require(actual.insert(part.at("partition").get<std::string>()).second,
                "duplicate native log partition");
        require(part.at("isFuture").is_boolean(), "invalid native future flag");
        require(part.at("offsetLag").is_number_integer(),
                "invalid native offset lag");
        ready &= part.at("offsetLag") == 0 && part.at("isFuture") == false;
      }
    }
    ready &= !paths.empty() && actual == expected;
  }
  return ready && seen == brokers;
}
bool connector(const json &value) {
  const auto &tasks = value.at("tasks");
  require(tasks.is_array(), "invalid native connector tasks");
  return value.at("name") == "postgres-customers" &&
         value.at("connector").at("state") == "RUNNING" && tasks.size() == 1 &&
         count(tasks.at(0).at("id")) == 0 &&
         tasks.at(0).at("state") == "RUNNING";
}
bool cdc(const json &postgres, const json &processor) {
  const auto &slot = postgres.at("slot_active");
  require((slot.is_null() || slot.is_boolean()) &&
              processor.at("ready").is_boolean(),
          "invalid native CDC readiness flag");
  return postgres.at("fsync") == "on" &&
         postgres.at("synchronous_commit") == "on" &&
         count(postgres.at("customers")) == 10000 && slot == true &&
         processor.at("ready") == true &&
         count(processor.at("customers")) == 10000 &&
         count(processor.at("cdc_probe")) >= count(postgres.at("probe"));
}
} // namespace
nlohmann::json native_health(const nlohmann::json &request) {
  const auto mode = request.at("mode").get<std::string>();
  if (mode == "partitions")
    return partitions(request.at("partitions"));
  if (mode == "quorum")
    return quorum(request.at("quorum").get<std::string>());
  if (mode == "logs")
    return logs(request.at("logs"), request.at("partitions"));
  if (mode == "connector")
    return connector(request.at("connector"));
  if (mode == "cdc")
    return cdc(request.at("postgres"), request.at("processor"));
  if (mode == "all") {
    const auto &s = request.at("snapshot");
    return partitions(s.at("partitions")) &&
           quorum(s.at("quorum").get<std::string>()) &&
           logs(s.at("logs"), s.at("partitions")) &&
           connector(s.at("connector")) &&
           cdc(s.at("postgres"), s.at("processor"));
  }
  throw std::runtime_error("unknown native health mode");
}
} // namespace retained
