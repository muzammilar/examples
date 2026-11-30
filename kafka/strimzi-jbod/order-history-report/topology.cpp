#include "report.hpp"
#include <charconv>
#include <map>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>

namespace orders {
using json = nlohmann::json;
std::string_view topology_source_sha256() noexcept {
  return ORDER_REPORT_SOURCE_SHA256;
}
namespace {
std::int64_t integer(const json &value) {
  if (!value.is_number_integer() ||
      (value.is_number_unsigned() && value.get<std::uint64_t>() > INT64_MAX))
    throw std::runtime_error("invalid native topology integer");
  return value.get<std::int64_t>();
}
std::int64_t decimal(const std::string &text) {
  std::int64_t result;
  const char *first = text.data();
  if (!text.empty() && text.front() == '+') {
    ++first;
    if (first == text.data() + text.size() || *first == '-' || *first == '+')
      throw std::runtime_error("invalid native topology integer");
  }
  const auto parsed = std::from_chars(first, text.data() + text.size(), result);
  if (parsed.ec != std::errc{} || parsed.ptr != text.data() + text.size())
    throw std::runtime_error("invalid native topology integer");
  return result;
}
json comma_numbers(const std::string &text, bool empty_allowed) {
  json result = json::array();
  if (!empty_allowed && !text.empty() && text.back() == ',')
    throw std::runtime_error("invalid trailing replica separator");
  std::istringstream input(text);
  for (std::string token; std::getline(input, token, ',');) {
    if (token.empty() && empty_allowed)
      continue;
    result.push_back(decimal(token));
  }
  if (result.empty() && !empty_allowed)
    throw std::runtime_error("empty replica list");
  return result;
}
bool exact_numbers(const json &values, const std::set<std::int64_t> &expected) {
  if (!values.is_array() || values.size() != expected.size())
    return false;
  std::set<std::int64_t> seen;
  for (const auto &value : values)
    if (!seen.insert(integer(value)).second)
      return false;
  return seen == expected;
}
std::string field(const std::string &text, const std::string &name) {
  const std::regex pattern("(?:^|\\n)" + name + ":[ \\t]*([^\\r\\n]*)");
  const std::sregex_iterator begin(text.begin(), text.end(), pattern), end;
  if (begin == end)
    return "";
  auto next = begin;
  if (++next != end)
    return "";
  return (*begin)[1].str();
}

bool running(const json &status, bool source) {
  if (!status.is_object() || !status.contains("connector") ||
      status.at("connector").value("state", "") != "RUNNING")
    return false;
  const auto tasks = status.value("tasks", json::array());
  if (!tasks.is_array() || (source && tasks.size() != 3))
    return false;
  std::set<std::int64_t> ids;
  for (const auto &task : tasks)
    if (task.at("state") != "RUNNING" ||
        !ids.insert(integer(task.at("id"))).second)
      return false;
  return !source || ids == std::set<std::int64_t>{0, 1, 2};
}
} // namespace
json native_partitions(const std::string &text) {
  json rows = json::array();
  std::set<std::pair<std::string, std::int64_t>> seen;
  const std::regex pattern("(Topic|Partition|Leader|Replicas|Isr):\\s*(\\S+)");
  std::istringstream input(text);
  for (std::string line; std::getline(input, line);) {
    std::map<std::string, std::string> fields;
    for (std::sregex_iterator it(line.begin(), line.end(), pattern), end;
         it != end; ++it) {
      const auto key = (*it)[1].str();
      auto value = (*it)[2].str();
      // Kafka may append Elr/LastKnownElr after an empty ISR field.
      if (key == "Isr" && value.ends_with(':'))
        value.clear();
      if (!fields.emplace(key, value).second)
        throw std::runtime_error("duplicated native partition field");
    }
    if (!fields.contains("Partition"))
      continue;
    const auto topic = fields.at("Topic");
    const auto partition = decimal(fields.at("Partition"));
    if (!seen.emplace(topic, partition).second)
      throw std::runtime_error(
          "missing or duplicated native partition metadata");
    rows.push_back({{"topic", topic},
                    {"partition", partition},
                    {"leader", decimal(fields.at("Leader"))},
                    {"replicas", comma_numbers(fields.at("Replicas"), false)},
                    {"isr", comma_numbers(fields["Isr"], true)}});
  }
  if (rows.empty())
    throw std::runtime_error("missing or duplicated native partition metadata");
  return rows;
}
json native_embedded_json(const std::string &text) {
  std::istringstream input(text);
  for (std::string line; std::getline(input, line);)
    if (line.starts_with('{'))
      return json::parse(line);
  throw std::runtime_error("native command did not return JSON");
}
bool native_healthy(const json &snapshot, const json &topics,
                    const std::string &cluster) {
  if (snapshot.value("transitional", false))
    return false;
  if (!topics.is_array())
    throw std::runtime_error("expected native topic array");
  std::set<std::string> requested;
  for (const auto &topic : topics)
    requested.insert(topic.get<std::string>());
  const auto &ids = snapshot.at("identities");
  const std::set<std::string> workers{cluster + "-worker", cluster + "-worker2",
                                      cluster + "-worker3"};
  for (const std::string alias : {"east", "west"})
    for (const std::string role : {"controllers", "brokers"}) {
      std::set<std::string> placement;
      const int begin = role == "controllers" ? 0 : 3;
      for (int i = begin; i < begin + 3; ++i) {
        const auto key = alias + "-" + alias + "-" + role + "-" +
                         std::to_string(i) + "/kafka";
        if (!ids.contains(key) || ids.at(key).at("ready") != true)
          return false;
        placement.insert(ids.at(key).at("node").get<std::string>());
      }
      if (placement != workers)
        return false;
    }
  std::set<std::string> mm2;
  for (const auto &state : ids) {
    if (state.at("ready") != true)
      return false;
    const auto pod = state.at("pod").get<std::string>();
    if (pod.starts_with("replication-mirrormaker2-") && !mm2.insert(pod).second)
      return false;
  }
  if (mm2.size() != 2)
    return false;
  const auto &sides = snapshot.at("sides");
  if (!sides.is_object() || sides.size() != 2 || !sides.contains("east") ||
      !sides.contains("west"))
    return false;
  std::set<std::string> clusters;
  for (const auto &side : sides) {
    const auto quorum = side.at("quorum").get<std::string>();
    const auto cluster_id = field(quorum, "ClusterId");
    if (cluster_id.empty() ||
        cluster_id.find_first_of(" \t\r\n") != std::string::npos ||
        !clusters.insert(cluster_id).second)
      return false;
    std::set<std::pair<std::string, std::int64_t>> selected, expected;
    std::set<std::string> native;
    for (const auto &topic : requested)
      for (int i = 0; i < 6; ++i)
        expected.emplace(topic, i);
    for (const auto &row : side.at("partitions")) {
      const auto topic = row.at("topic").get<std::string>();
      const auto partition = integer(row.at("partition"));
      if (!native.insert(topic + "-" + std::to_string(partition)).second)
        return false;
      if (requested.contains(topic))
        selected.emplace(topic, partition);
      if (!exact_numbers(row.at("replicas"), {3, 4, 5}) ||
          !exact_numbers(row.at("isr"), {3, 4, 5}) ||
          !std::set<std::int64_t>{3, 4, 5}.contains(integer(row.at("leader"))))
        return false;
    }
    if (selected != expected)
      return false;
    std::set<std::int64_t> brokers;
    for (const auto &broker : side.at("logs").at("brokers")) {
      if (!brokers.insert(integer(broker.at("broker"))).second)
        return false;
      std::set<std::string> found, directories;
      for (const auto &directory : broker.at("logDirs")) {
        if (!directories.insert(directory.at("logDir").get<std::string>())
                 .second ||
            !directory.at("error").is_null())
          return false;
        for (const auto &part : directory.at("partitions")) {
          if (integer(part.at("offsetLag")) != 0 ||
              part.value("isFuture", false) ||
              !found.insert(part.at("partition").get<std::string>()).second)
            return false;
        }
      }
      if (found != native)
        return false;
    }
    if (brokers != std::set<std::int64_t>{3, 4, 5} ||
        field(quorum, "MaxFollowerLag") != "0")
      return false;
    const auto leader = field(quorum, "LeaderId");
    if (leader != "0" && leader != "1" && leader != "2")
      return false;
    const auto voter_text = field(quorum, "CurrentVoters");
    if (voter_text.empty())
      return false;
    json voter_ids = json::array();
    for (const auto &voter : json::parse(voter_text))
      voter_ids.push_back(voter.at("id"));
    if (!exact_numbers(voter_ids, {0, 1, 2}))
      return false;
  }
  const auto &connect = snapshot.at("connect");
  return running(
             connect.value("east->west.MirrorSourceConnector", json::object())
                 .value("status", json::object()),
             true) &&
         running(
             connect
                 .value("east->west.MirrorCheckpointConnector", json::object())
                 .value("status", json::object()),
             false);
}
} // namespace orders
