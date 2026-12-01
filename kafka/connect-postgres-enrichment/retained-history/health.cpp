#include "report.hpp"
#include <algorithm>
#include <charconv>
#include <filesystem>
#include <limits>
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
const std::set<std::string> storage_roles{
    "kafka-controller-1", "kafka-controller-2", "kafka-controller-3",
    "kafka-broker-1",     "kafka-broker-2",     "kafka-broker-3",
    "postgres",           "connect-1",          "connect-2",
    "processor"};
json mounts(const json &row) {
  require(row.at("Mounts").is_array(), "invalid persistent mount inventory");
  json result = json::object();
  for (const auto &mount : row.at("Mounts")) {
    const auto path = mount.at("Destination").get<std::string>();
    const std::filesystem::path parsed(path);
    require(!path.empty() && path.find('\0') == path.npos &&
                path.find_first_of("\t\r\n") == path.npos &&
                parsed.is_absolute() && parsed == parsed.lexically_normal() &&
                std::find(parsed.begin(), parsed.end(), "..") == parsed.end() &&
                !result.contains(path),
            "duplicate or invalid persistent mount destination");
    require(mount.at("Type").is_string(), "invalid persistent mount type");
    result[path] = mount;
  }
  return result;
}
void storage_owner(const json &row, const std::string &role,
                   const std::string &root) {
  const auto id = row.at("Id").get<std::string>();
  const auto &labels = row.at("Config").at("Labels");
  require(id.size() == 64 &&
              id.find_first_not_of("0123456789abcdef") == id.npos &&
              labels.at("com.docker.compose.project") ==
                  "kafka-connect-postgres-enrichment" &&
              labels.at("com.docker.compose.service") == role &&
              labels.at("com.docker.compose.project.working_dir") == root,
          "foreign persistent storage container");
  const auto started = row.at("State").at("StartedAt").get<std::string>();
  require(!started.empty() && started.find('\0') == started.npos &&
              row.at("State").at("Running").is_boolean(),
          "invalid persistent storage incarnation");
}
json storage_plan(const json &request) {
  const auto root = request.at("root").get<std::string>();
  require(!root.empty(), "missing persistent storage checkout");
  const auto &before = request.at("before");
  require(before.is_object() && before.size() == storage_roles.size(),
          "incomplete persistent storage role roster");
  json result = json::object();
  std::set<std::string> identities;
  for (const auto &role : storage_roles) {
    const auto &row = before.at(role);
    storage_owner(row, role, root);
    require(identities.insert(row.at("Id").get<std::string>()).second,
            "duplicate persistent storage container ID");
    const auto inventory = mounts(row);
    json paths = json::array();
    for (const auto &[path, mount] : inventory.items())
      if (mount.at("Type") == "volume")
        paths.push_back(path);
    if (!paths.empty())
      result[role] = {{"paths", paths},
                      {"running", row.at("State").at("Running")}};
  }
  return result;
}
json storage(const json &request) {
  const auto plan = storage_plan(request);
  const auto &after = request.at("after"), &outputs = request.at("outputs");
  require(after.is_object() && outputs.is_object(),
          "invalid persistent storage captures");
  json result = json::object();
  std::size_t measured = 0;
  for (const auto &[role, entry] : plan.items()) {
    if (entry.at("running") == false) {
      result[role] = {{"available", false}, {"reason", "container stopped"}};
      continue;
    }
    ++measured;
    const auto &before = request.at("before").at(role),
               &current = after.at(role);
    storage_owner(current, role, request.at("root").get<std::string>());
    require(current.at("Id") == before.at("Id") &&
                current.at("State").at("Running") == true &&
                current.at("State").at("StartedAt") ==
                    before.at("State").at("StartedAt") &&
                mounts(current) == mounts(before),
            "persistent storage incarnation or mounts changed during du");
    std::set<std::string> wanted;
    for (const auto &path : entry.at("paths"))
      wanted.insert(path.get<std::string>());
    const auto text = outputs.at(role).get<std::string>();
    require(text.find('\0') == text.npos, "NUL in persistent storage output");
    std::istringstream stream(text);
    json allocated = json::object();
    for (std::string line; std::getline(stream, line);) {
      if (!line.empty() && line.back() == '\r')
        line.pop_back();
      const auto separator = line.find_first_of(" \t");
      require(separator != line.npos, "invalid persistent du row");
      const auto begin = line.find_first_not_of(" \t", separator);
      require(begin != line.npos, "missing persistent du path");
      const auto path = line.substr(begin);
      std::uint64_t kib{};
      const auto parsed =
          std::from_chars(line.data(), line.data() + separator, kib);
      require(separator > 0 && parsed.ec == std::errc{} &&
                  parsed.ptr == line.data() + separator &&
                  kib <= std::numeric_limits<std::uint64_t>::max() / 1024 &&
                  wanted.erase(path) == 1 && !allocated.contains(path),
              "invalid, duplicate or foreign persistent du row");
      allocated[path] = kib * 1024;
    }
    require(wanted.empty(), "incomplete persistent-volume usage");
    result[role] = {{"available", true}, {"allocated_bytes", allocated}};
  }
  require(after.size() == measured && outputs.size() == measured,
          "extra persistent storage capture");
  return result;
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
  if (mode == "storage-plan")
    return storage_plan(request);
  if (mode == "storage")
    return storage(request);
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
