#include "report.hpp"
#include <algorithm>
#include <bitset>
#include <cstdint>
#include <map>
#include <set>
#include <sstream>
#include <stdexcept>

namespace orders {
std::string_view disk_source_sha256() noexcept {
  return ORDER_REPORT_SOURCE_SHA256;
}

namespace {
using nlohmann::json;
using Roster = std::map<std::string, std::bitset<6>>;

void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}

std::uint64_t unsigned_number(const json &value) {
  require(value.is_number_unsigned() ||
              (value.is_number_integer() && value.get<std::int64_t>() >= 0),
          "expected nonnegative integral JBOD evidence");
  return value.get<std::uint64_t>();
}

bool broker_id(std::uint64_t id) { return id >= 3 && id <= 5; }

std::uint64_t selected_broker(const json &value) {
  const auto id = unsigned_number(value);
  require(broker_id(id), "JBOD target is not an owned data broker");
  return id;
}

const json &array(const json &value) {
  require(value.is_array(), "expected an array of JBOD evidence");
  return value;
}

Roster roster(const json &rows) {
  Roster result;
  for (const auto &row : array(rows)) {
    const auto topic = row.at("topic").get<std::string>();
    const auto index = unsigned_number(row.at("partition"));
    require(!topic.empty() && index < 6,
            "invalid owned JBOD partition identity");
    auto &seen = result[topic];
    require(!seen.test(index), "duplicate owned JBOD partition evidence");
    seen.set(index);
  }
  return result;
}

void complete(const Roster &partitions) {
  require(!partitions.empty() &&
              std::all_of(partitions.begin(), partitions.end(),
                          [](const auto &topic) { return topic.second.all(); }),
          "expected all six partitions for every owned JBOD topic");
}

const json &replicas(const json &row) {
  const auto &members = array(row.at("replicas"));
  std::bitset<3> seen;
  for (const auto &value : members) {
    const auto id = selected_broker(value) - 3;
    require(!seen.test(id), "duplicate JBOD replica");
    seen.set(id);
  }
  require(seen.all(), "JBOD partition does not have all three replicas");
  return members;
}

std::string disk_name(std::uint64_t broker) {
  return "/var/lib/kafka/data-1/kafka-log" + std::to_string(broker);
}

const json &broker_logs(const json &snapshot, std::uint64_t broker) {
  const json *found = nullptr;
  for (const auto &row : array(snapshot.at("log_dirs").at("brokers"))) {
    if (unsigned_number(row.at("broker")) != broker)
      continue;
    require(found == nullptr, "duplicate native log-directory broker");
    found = &array(row.at("logDirs"));
  }
  require(found != nullptr, "native log-directory broker unavailable");
  return *found;
}

const json &second_disk(const json &snapshot, std::uint64_t broker) {
  const json *found = nullptr;
  const auto expected = disk_name(broker);
  for (const auto &row : broker_logs(snapshot, broker)) {
    const auto name = row.at("logDir").get<std::string>();
    if (!name.starts_with("/var/lib/kafka/data-1/"))
      continue;
    require(name == expected && found == nullptr,
            "unexpected or duplicate native second log directory");
    found = &row;
  }
  require(found != nullptr, "native second log directory unavailable");
  return *found;
}

json disk_plan(const json &snapshot, const std::string &topic) {
  const auto &rows = snapshot.at("partitions");
  const auto partitions = roster(rows);
  complete(partitions);
  require(partitions.contains(topic), "owned disk-fault topic unavailable");
  const auto leader =
      std::find_if(rows.begin(), rows.end(), [&](const json &p) {
        return p.at("topic") == topic && p.at("partition") == 0;
      });
  const auto broker = selected_broker(leader->at("leader"));
  const auto &disk = second_disk(snapshot, broker);
  require(disk.at("error").is_null(), "native second log directory is offline");
  const auto directory = disk_name(broker);
  json entries = json::array();
  for (const auto &row : rows) {
    if (row.at("topic") != topic)
      continue;
    const auto &members = replicas(row);
    json destinations = json::array();
    for (const auto &member : members)
      destinations.push_back(member == broker ? directory : "any");
    entries.push_back({{"topic", topic},
                       {"partition", row.at("partition")},
                       {"replicas", members},
                       {"log_dirs", destinations}});
  }
  return {{"broker", broker},
          {"pod", "kafka-brokers-" + std::to_string(broker)},
          {"directory", directory},
          {"entries", entries}};
}

bool moved(const json &disk, const std::string &topic) {
  if (!disk.at("error").is_null())
    return false;
  std::bitset<6> found;
  const auto prefix = topic + '-';
  for (const auto &row : array(disk.at("partitions"))) {
    const auto name = row.at("partition").get<std::string>();
    if (!name.starts_with(prefix))
      continue;
    const auto id = std::string_view(name).substr(prefix.size());
    require(id.size() == 1 && id.front() >= '0' && id.front() <= '5',
            "unexpected owned partition on the selected log directory");
    const auto index = static_cast<std::size_t>(id.front() - '0');
    require(!found.test(index),
            "duplicate migrated partition on selected disk");
    if (!row.at("size").is_number_integer() || row.at("size") <= 0 ||
        !row.at("offsetLag").is_number_integer() || row.at("offsetLag") != 0 ||
        row.value("isFuture", json(false)) != false)
      return false;
    found.set(index);
  }
  return found.all();
}

bool offline(const json &snapshot, const json &disk, const std::string &topic,
             std::uint64_t broker) {
  const auto &error = disk.at("error");
  if (error.is_null())
    return false;
  require(error.is_string() && !error.get_ref<const std::string &>().empty(),
          "invalid native log-directory error");
  for (const auto &row : snapshot.at("partitions")) {
    if (row.at("topic") != topic)
      continue;
    const auto &isr = array(row.at("isr"));
    if (std::none_of(isr.begin(), isr.end(), [&](const json &id) {
          return selected_broker(id) == broker;
        }))
      return true;
  }
  return false;
}

bool clean_path(std::string_view value) {
  if (value.empty() || value.back() == '/' || value.find("//") != value.npos ||
      value.find('\0') != value.npos || value.find('\r') != value.npos ||
      value.find('\n') != value.npos)
    return false;
  const std::filesystem::path path(value);
  return path.is_absolute() &&
         path.lexically_normal().generic_string() == value;
}

bool line(std::istream &input, std::string &value) {
  if (!std::getline(input, value))
    return false;
  if (value.ends_with('\r'))
    value.pop_back();
  return true;
}

bool property_space(char c) { return c == ' ' || c == '\t' || c == '\f'; }

std::string metadata_log(const std::string &text) {
  require(text.find('\0') == text.npos, "NUL in broker Properties");
  // Java Properties has CR, LF and CRLF natural lines. This guard deliberately
  // rejects logical-line continuation and escaped keys instead of interpreting
  // another spelling of a setting differently from the broker.
  auto natural_lines = text;
  std::replace(natural_lines.begin(), natural_lines.end(), '\r', '\n');
  std::istringstream input(natural_lines);
  constexpr std::string_view key = "metadata.log.dir";
  constexpr std::string_view volume = "/var/lib/kafka/data-0/";
  std::string selected;
  for (std::string row; std::getline(input, row);) {
    std::string_view property = row;
    while (!property.empty() && property_space(property.front()))
      property.remove_prefix(1);
    if (property.empty() || property.front() == '#' || property.front() == '!')
      continue;
    std::size_t slashes = 0;
    for (auto i = property.size(); i && property[i - 1] == '\\'; --i)
      ++slashes;
    require(slashes % 2 == 0, "continued broker Properties are unsupported");
    std::size_t end = 0;
    while (end < property.size() && !property_space(property[end]) &&
           property[end] != '=' && property[end] != ':') {
      require(property[end] != '\\',
              "escaped broker Properties key is unsupported");
      ++end;
    }
    if (property.substr(0, end) != key)
      continue;
    auto value = property.substr(end);
    while (!value.empty() && property_space(value.front()))
      value.remove_prefix(1);
    if (!value.empty() && (value.front() == '=' || value.front() == ':'))
      value.remove_prefix(1);
    while (!value.empty() && property_space(value.front()))
      value.remove_prefix(1);
    require(selected.empty() && value.find('\\') == value.npos &&
                value.starts_with(volume) && clean_path(value),
            "metadata log must be verified once on untouched volume 0");
    selected = value;
  }
  require(!selected.empty(), "metadata log property missing");
  return selected;
}

json restore_modes(const std::string &text, std::uint64_t broker) {
  const auto directory = disk_name(broker);
  std::istringstream input(text);
  std::set<std::string> paths;
  json result = json::array();
  for (std::string row; line(input, row);) {
    const auto split = row.find(' ');
    require(split == 3 || split == 4, "unsafe directory mode record");
    const auto mode = row.substr(0, split), path = row.substr(split + 1);
    require(mode.find_first_not_of("01234567") == mode.npos &&
                clean_path(path) &&
                (path == directory || path.starts_with(directory + '/')) &&
                paths.insert(path).second,
            "unsafe or duplicate directory mode record");
    result.push_back({mode, path});
  }
  require(paths.contains(directory), "missing selected root directory mode");
  return result;
}

json preferred(const json &snapshot, std::uint64_t broker) {
  const auto &rows = snapshot.at("partitions");
  complete(roster(rows));
  json plans = json::array(), elections = json::array();
  for (const auto &row : rows) {
    json members = json::array({broker});
    for (const auto &member : replicas(row))
      if (member != broker)
        members.push_back(member);
    json partition{{"topic", row.at("topic")},
                   {"partition", row.at("partition")}};
    elections.push_back(partition);
    partition["replicas"] = members;
    plans.push_back(partition);
  }
  return {{"partitions", plans}, {"election", {{"partitions", elections}}}};
}

bool leading(const json &snapshot, const json &election, std::uint64_t broker) {
  const auto desired = roster(election.at("partitions"));
  complete(desired);
  const auto &rows = snapshot.at("partitions");
  return roster(rows) == desired &&
         std::all_of(rows.begin(), rows.end(), [&](const json &row) {
           return row.at("leader").is_number_integer() &&
                  row.at("leader") == broker;
         });
}
} // namespace

nlohmann::json jbod_disk(const nlohmann::json &request) {
  const auto mode = request.at("mode").get<std::string>();
  if (mode == "jbod-disk-metadata")
    return metadata_log(request.at("text").get<std::string>());
  if (mode == "jbod-disk-plan")
    return disk_plan(request.at("snapshot"),
                     request.at("topic").get<std::string>());
  const auto broker = selected_broker(request.at("broker"));
  if (mode == "jbod-disk-restore-modes")
    return restore_modes(request.at("text").get<std::string>(), broker);
  const auto &snapshot = request.at("snapshot");
  if (mode == "jbod-disk-preferred")
    return preferred(snapshot, broker);
  if (snapshot.value("transitional", false))
    return false;
  if (mode == "jbod-disk-leaders")
    return leading(snapshot, request.at("election"), broker);
  require(mode == "jbod-disk-moved" || mode == "jbod-disk-offline",
          "unknown JBOD disk evidence mode");
  const auto topic = request.at("topic").get<std::string>();
  const auto partitions = roster(snapshot.at("partitions"));
  complete(partitions);
  require(partitions.contains(topic), "owned disk-fault topic unavailable");
  const auto &disk = second_disk(snapshot, broker);
  return mode == "jbod-disk-moved" ? moved(disk, topic)
                                   : offline(snapshot, disk, topic, broker);
}
} // namespace orders
