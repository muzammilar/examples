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
std::int64_t decimal(std::string_view text) {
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

const std::set<std::int64_t> brokers{3, 4, 5};

bool full_replication(const json &row) {
  return exact_numbers(row.at("replicas"), brokers) &&
         exact_numbers(row.at("isr"), brokers) &&
         brokers.contains(integer(row.at("leader")));
}

bool healthy_quorum(const std::string &quorum) {
  if (field(quorum, "MaxFollowerLag") != "0")
    return false;
  const auto leader = field(quorum, "LeaderId");
  if (leader != "0" && leader != "1" && leader != "2")
    return false;
  const auto voter_text = field(quorum, "CurrentVoters");
  if (voter_text.empty())
    return false;
  const auto voters = json::parse(voter_text);
  if (!voters.is_array())
    return false;
  json voter_ids = json::array();
  for (const auto &voter : voters)
    voter_ids.push_back(voter.at("id"));
  return exact_numbers(voter_ids, {0, 1, 2});
}

bool healthy_log_dirs(const json &report, const std::set<std::string> &expected,
                      const std::set<std::string> *owned_topics = nullptr) {
  std::set<std::int64_t> seen_brokers;
  const auto &reported_brokers = report.at("brokers");
  if (!reported_brokers.is_array())
    return false;
  for (const auto &broker : reported_brokers) {
    if (!seen_brokers.insert(integer(broker.at("broker"))).second)
      return false;
    std::set<std::string> found, directories;
    const auto &log_dirs = broker.at("logDirs");
    if (!log_dirs.is_array() || log_dirs.empty())
      return false;
    for (const auto &directory : log_dirs) {
      if (!directories.insert(directory.at("logDir").get<std::string>())
               .second ||
          !directory.at("error").is_null())
        return false;
      const auto &partitions = directory.at("partitions");
      if (!partitions.is_array())
        return false;
      for (const auto &part : partitions) {
        const auto name = part.at("partition").get<std::string>();
        // Split the final separator so an unrelated topic sharing a prefix
        // never contributes an extra partition to an owned topic.
        if (owned_topics &&
            !owned_topics->contains(name.substr(0, name.rfind('-'))))
          continue;
        if (integer(part.at("offsetLag")) != 0 ||
            part.value("isFuture", false) || !found.insert(name).second)
          return false;
      }
    }
    if (found != expected)
      return false;
  }
  return seen_brokers == brokers;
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

namespace {
[[noreturn]] void invalid_checkpoint() {
  throw std::runtime_error("unexpected native formatter output");
}

std::string_view take_field(std::string_view &body,
                            std::string_view separator) {
  const auto pos = body.find(separator);
  if (pos == std::string_view::npos)
    invalid_checkpoint();
  const auto field = body.substr(0, pos);
  body.remove_prefix(pos + separator.size());
  return field;
}

bool digits(std::string_view value) {
  return !value.empty() && value.find_first_not_of("0123456789") == value.npos;
}

bool checkpoint_line(std::istream &input, std::string &line) {
  if (!std::getline(input, line))
    return false;
  if (line.ends_with('\r'))
    line.pop_back();
  return true;
}
} // namespace

json native_checkpoints(const std::string &text, const std::string &diagnostics,
                        std::string_view group, std::string_view topic) {
  // Kafka's console consumer exits zero after its intentional idle timeout.
  constexpr std::string_view timeout_message =
      "ERROR Error processing message, terminating consumer process:  "
      "(org.apache.kafka.tools.consumer.ConsoleConsumer)";
  constexpr std::string_view timeout_error =
      "org.apache.kafka.common.errors.TimeoutException";
  std::istringstream errors(diagnostics);
  bool idle_timeout = false;
  for (std::string line; checkpoint_line(errors, line);) {
    if (line.find("ERROR") == std::string::npos)
      continue;
    const auto timestamp_end = line.find("] ");
    std::string_view message = line;
    if (line.starts_with('[') && timestamp_end != std::string::npos)
      message.remove_prefix(timestamp_end + 2);
    std::string cause;
    if (idle_timeout || message != timeout_message ||
        !checkpoint_line(errors, cause) || cause != timeout_error)
      throw std::runtime_error(
          "native checkpoint consumer logged an unexpected error");
    idle_timeout = true;
  }
  std::istringstream input(text);
  json latest = json::object();
  constexpr std::string_view prefix = "Checkpoint{consumerGroupId=";
  for (std::string line; checkpoint_line(input, line);) {
    std::string_view fields = line;
    if (!fields.starts_with(prefix) || !fields.ends_with('}'))
      invalid_checkpoint();
    fields.remove_prefix(prefix.size());
    fields.remove_suffix(1);
    const auto observed_group = take_field(fields, ", topicPartition=");
    const auto observed_partition = take_field(fields, ", upstreamOffset=");
    const auto upstream = take_field(fields, ", downstreamOffset=");
    const auto downstream = take_field(fields, ", metadata=");
    const auto dash = observed_partition.rfind('-');
    if (observed_group.empty() ||
        observed_group.find(',') != observed_group.npos ||
        dash == observed_partition.npos || dash == 0 || !digits(upstream) ||
        !digits(downstream) || !digits(observed_partition.substr(dash + 1)))
      invalid_checkpoint();
    if (observed_group != group || observed_partition.substr(0, dash) != topic)
      continue;
    const auto partition = decimal(observed_partition.substr(dash + 1));
    if (partition < 0 || partition >= 6)
      throw std::runtime_error("unexpected checkpoint partition");
    latest[std::to_string(partition)] = {decimal(upstream),
                                         decimal(downstream)};
  }
  if (latest.size() != 6)
    throw std::runtime_error(
        "native checkpoints do not cover all six partitions");
  return latest;
}

bool jbod_healthy(const json &snapshot, const json &topics,
                  const std::string &cluster) {
  if (snapshot.value("transitional", false))
    return false;
  if (!topics.is_array())
    throw std::runtime_error("expected native topic array");
  const auto owned = topics.get<std::set<std::string>>();
  std::set<std::string> expected, observed;
  for (const auto &topic : owned)
    for (int partition = 0; partition < 6; ++partition)
      expected.insert(topic + "-" + std::to_string(partition));
  const auto &rows = snapshot.at("partitions");
  if (!rows.is_array())
    return false;
  for (const auto &row : rows) {
    const auto topic = row.at("topic").get<std::string>();
    const auto partition = integer(row.at("partition"));
    if (!owned.contains(topic) || partition < 0 || partition >= 6 ||
        !observed.insert(topic + "-" + std::to_string(partition)).second ||
        !full_replication(row))
      return false;
  }
  const auto &ids = snapshot.at("identities");
  if (!ids.is_object() || ids.size() != 6)
    return false;
  const std::set<std::string> workers{cluster + "-worker", cluster + "-worker2",
                                      cluster + "-worker3"};
  for (const std::string role : {"controllers", "brokers"}) {
    std::set<std::string> placement;
    const int start = role == "controllers" ? 0 : 3;
    for (int i = start; i < start + 3; ++i) {
      const auto identity = ids.find("kafka-" + role + "-" + std::to_string(i));
      if (identity == ids.end() || identity->at("ready") != true)
        return false;
      placement.insert(identity->at("node").get<std::string>());
    }
    if (placement != workers)
      return false;
  }
  return observed == expected &&
         healthy_log_dirs(snapshot.at("log_dirs"), expected, &owned) &&
         healthy_quorum(snapshot.at("quorum").get<std::string>());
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
    const auto &rows = side.at("partitions");
    if (!rows.is_array())
      return false;
    for (const auto &row : rows) {
      const auto topic = row.at("topic").get<std::string>();
      const auto partition = integer(row.at("partition"));
      if (!native.insert(topic + "-" + std::to_string(partition)).second)
        return false;
      if (requested.contains(topic))
        selected.emplace(topic, partition);
      if (!full_replication(row))
        return false;
    }
    if (selected != expected)
      return false;
    if (!healthy_log_dirs(side.at("logs"), native) || !healthy_quorum(quorum))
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
