#include "report.hpp"
#include <bitset>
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

bool read_line(std::istream &input, std::string &line) {
  if (!std::getline(input, line))
    return false;
  if (line.ends_with('\r'))
    line.pop_back();
  return true;
}
} // namespace

bool mirror_zero_offsets(const std::string &text, std::string_view topic) {
  if (topic.empty() ||
      topic.find_first_not_of(
          "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"
          "0123456789._-") != std::string_view::npos)
    return false;
  const auto prefix = std::string(topic) + ':';
  std::bitset<6> seen;
  std::istringstream input(text);
  for (std::string line; read_line(input, line);) {
    if (!line.starts_with(prefix))
      return false;
    const auto fields = std::string_view(line).substr(prefix.size());
    if (fields.size() != 3 || fields[0] < '0' || fields[0] > '5' ||
        fields.substr(1) != ":0")
      return false;
    const auto partition = static_cast<std::size_t>(fields[0] - '0');
    if (seen.test(partition))
      return false;
    seen.set(partition);
  }
  return seen.all();
}

std::string mirror_recovery_receipt(const json &request) {
  const auto case_id = request.at("case_id").get<std::string>();
  const auto owner = request.at("owner").get<std::string>();
  const auto &receipt = request.at("receipt");
  const auto &sealed = request.at("sealed");
  const auto &proofs = receipt.at("proofs");
  const auto digest = receipt.at("producer_witness_sha256").get<std::string>();
  constexpr std::string_view hex = "0123456789abcdef";
  if (case_id.size() != 32 || case_id.find_first_not_of(hex) != case_id.npos ||
      owner.empty() || receipt.at("original_status") != "failed" ||
      sealed.at("owner") != owner || !proofs.is_object() ||
      proofs.size() != 2 || digest.size() != 64 ||
      digest.find_first_not_of(hex) != digest.npos ||
      sealed.at("proof").dump() != proofs.dump())
    throw std::runtime_error(
        "failed-history recovery receipt does not match its sealed proof");
  const auto valid = [&](const char *side, bool mirrored) {
    const auto &proof = proofs.at(side).at("result");
    const auto &observed = proof.at("observed_acknowledged");
    const auto &expected = proof.at("acknowledged");
    const auto &lost = proof.at("acknowledged_loss");
    const auto &corrupt = proof.at("corruption");
    return proof.at("strict_verification") == true &&
           proof.at("run_id") == case_id &&
           proof.at("mirrored_offset_policy") == mirrored &&
           expected.is_number_unsigned() && observed.is_number_unsigned() &&
           observed == expected && lost.is_number_unsigned() && lost == 0 &&
           corrupt.is_number_unsigned() && corrupt == 0;
  };
  if (!valid("east", false) || !valid("west", true) ||
      proofs.at("east").at("result").at("acknowledged") !=
          proofs.at("west").at("result").at("acknowledged"))
    throw std::runtime_error(
        "recovery did not establish a strict preserved-data baseline");
  return digest;
}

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
  for (std::string line; read_line(errors, line);) {
    if (line.find("ERROR") == std::string::npos)
      continue;
    const auto timestamp_end = line.find("] ");
    std::string_view message = line;
    if (line.starts_with('[') && timestamp_end != std::string::npos)
      message.remove_prefix(timestamp_end + 2);
    std::string cause;
    if (idle_timeout || message != timeout_message ||
        !read_line(errors, cause) || cause != timeout_error)
      throw std::runtime_error(
          "native checkpoint consumer logged an unexpected error");
    idle_timeout = true;
  }
  std::istringstream input(text);
  json latest = json::object();
  constexpr std::string_view prefix = "Checkpoint{consumerGroupId=";
  for (std::string line; read_line(input, line);) {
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

json jbod_diagnostic_state(const json &proof, std::string_view run_id) {
  const auto hexadecimal = [](std::string_view value, std::size_t width) {
    return value.size() == width &&
           value.find_first_not_of("0123456789abcdef") == value.npos;
  };
  if (proof.at("diagnostic_only") != true ||
      proof.at("strict_verification") != false)
    throw std::runtime_error(
        "expected a diagnostic, never a strict passing result");
  if (!hexadecimal(run_id, 32) || proof.at("run_id") != run_id ||
      proof.at("topic") != "orders-" + std::string(run_id))
    throw std::runtime_error("foreign failed-history diagnosis");
  for (const auto key : {"acknowledged_loss", "corruption",
                         "duplicate_acknowledged_records", "poll_errors"})
    if (integer(proof.at(key)) != 0)
      throw std::runtime_error(
          "failed-state diagnosis lost, changed or duplicated ACKs");

  const auto &start = proof.at("start_offsets"), &end = proof.at("end_offsets"),
             &positions = proof.at("positions"),
             &digests = proof.at("partition_sha256");
  if (!start.is_object() || !end.is_object() || !positions.is_object() ||
      !digests.is_array() || start.size() != 6 || end.size() != 6 ||
      positions.size() != 6 || digests.size() != 6)
    throw std::runtime_error("incomplete diagnosis partition inventory");
  for (int partition = 0; partition < 6; ++partition) {
    const auto key = std::to_string(partition);
    const auto low = integer(start.at(key)), high = integer(end.at(key));
    if (low < 0 || high < low || integer(positions.at(key)) != high ||
        !hexadecimal(digests.at(partition).get_ref<const std::string &>(), 64))
      throw std::runtime_error(
          "diagnosis did not reconcile through native end offsets");
  }
  if (integer(proof.at("acknowledged")) !=
      integer(proof.at("observed_acknowledged")))
    throw std::runtime_error(
        "diagnosis did not reconcile every acknowledged record");

  json state{{"run_id", run_id},
             {"topic", proof.at("topic")},
             {"start_offsets", start},
             {"end_offsets", end},
             {"positions", positions},
             {"partition_sha256", digests},
             {"acknowledged_loss", 0},
             {"corruption", 0},
             {"duplicate_acknowledged_records", 0}};
  for (const auto key :
       {"acknowledged", "observed_acknowledged", "duplicate_logical_records",
        "unique_messages", "observed_nonack", "ambiguous_intents",
        "physical_records", "diagnostic_order_errors"}) {
    const auto count = integer(proof.at(key));
    if (count < 0)
      throw std::runtime_error("negative failed-history counter");
    state[key] = count;
  }
  return state;
}
namespace {
const std::map<std::string, std::string> &jbod_nodes() {
  static const std::map<std::string, std::string> names{
      {"kafka-strimzi-jbod-control-plane", "control-plane"},
      {"kafka-strimzi-jbod-worker", "worker"},
      {"kafka-strimzi-jbod-worker2", "worker"},
      {"kafka-strimzi-jbod-worker3", "worker"}};
  return names;
}
void owner_need(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
bool owner_hex(const std::string &text, std::size_t size) {
  return text.size() == size &&
         text.find_first_not_of("0123456789abcdef") == text.npos;
}
void owner_record(const json &record) {
  owner_need(record.at("cluster") == "kafka-strimzi-jbod" &&
                 record.at("context") == "kind-kafka-strimzi-jbod",
             "wrong cluster owner record");
  owner_need(owner_hex(record.at("owner").get<std::string>(), 32) &&
                 !record.at("kube_system_uid").get<std::string>().empty(),
             "invalid cluster owner identity");
  const auto &nodes = record.at("nodes");
  owner_need(nodes.is_object() && nodes.size() == jbod_nodes().size(),
             "owner must identify all four kind nodes");
  std::set<std::string> ids;
  for (const auto &[name, role] : jbod_nodes()) {
    (void)role;
    const auto id = nodes.at(name).get<std::string>();
    owner_need(owner_hex(id, 64) && ids.insert(id).second,
               "invalid or duplicate owned kind node ID");
  }
}
const json &kind_node(const std::string &name, const json &row) {
  const auto expected = jbod_nodes().find(name);
  owner_need(expected != jbod_nodes().end(), "unexpected kind node name");
  const auto &labels = row.at("Config").at("Labels");
  owner_need(labels.at("io.x-k8s.kind.cluster") == "kafka-strimzi-jbod" &&
                 labels.at("io.x-k8s.kind.role") == expected->second,
             "unowned kind node or role");
  owner_need(row.at("Name") == "/" + name &&
                 owner_hex(row.at("Id").get<std::string>(), 64),
             "kind node identity changed");
  return row;
}
void retained_node(const json &record, const std::string &name,
                   const json &row) {
  kind_node(name, row);
  owner_need(row.at("Id") == record.at("nodes").at(name) &&
                 row.at("State").at("Running") == true,
             "owned kind node missing/stopped");
}
} // namespace
json jbod_owner(const json &request) {
  const auto mode = request.at("mode").get<std::string>();
  if (mode == "jbod-kind-node") {
    const auto &rows = request.at("rows");
    owner_need(rows.is_array() && rows.size() == 1, "ambiguous kind node");
    return kind_node(request.at("name").get<std::string>(), rows[0]);
  }
  if (mode == "jbod-kind-admission") {
    const auto &clusters = request.at("clusters");
    owner_need(clusters.is_array(), "invalid kind cluster listing");
    bool exists = false;
    std::set<std::string> found;
    for (const auto &entry : clusters) {
      const auto name = entry.get<std::string>();
      owner_need(!name.empty() && found.insert(name).second,
                 "ambiguous kind cluster listing");
      exists = exists || name == "kafka-strimzi-jbod";
    }
    const auto owned = request.at("owner_exists").get<bool>();
    if (exists) {
      owner_need(owned, "existing cluster lacks this example ownership proof; "
                        "refusing adoption");
      return "reuse";
    }
    owner_need(!owned && !request.at("histories_exist").get<bool>(),
               "missing cluster with retained ownership/ACK histories; "
               "diagnose before recreating");
    owner_need(!request.at("marker_exists").get<bool>(),
               "retained witness marker without cluster; preserve/retire it "
               "before setup");
    return "create";
  }
  const auto &record = request.at("record");
  owner_record(record);
  if (mode == "jbod-owner-record")
    return record;
  if (mode == "jbod-owner-nodes") {
    const auto &nodes = request.at("nodes");
    owner_need(nodes.is_object() && nodes.size() == jbod_nodes().size(),
               "incomplete inspected kind node roster");
    for (const auto &[name, role] : jbod_nodes()) {
      (void)role;
      retained_node(record, name, nodes.at(name));
    }
    return true;
  }
  if (mode == "jbod-owner-endpoint") {
    const auto &control = request.at("control");
    retained_node(record, "kafka-strimzi-jbod-control-plane", control);
    const auto &ports =
        control.at("NetworkSettings").at("Ports").at("6443/tcp");
    owner_need(ports.is_array(), "missing owned API port mapping");
    std::set<std::string> endpoints;
    for (const auto &port : ports) {
      const auto text = port.at("HostPort").get<std::string>();
      owner_need(!text.empty() &&
                     text.find_first_not_of("0123456789") == text.npos &&
                     decimal(text) > 0 && decimal(text) <= 65535,
                 "invalid owned API port");
      endpoints.insert("https://127.0.0.1:" + text);
      endpoints.insert("https://localhost:" + text);
    }
    const auto endpoint = request.at("endpoint").get<std::string>();
    owner_need(endpoints.contains(endpoint) &&
                   record.at("api_server") == endpoint,
               "kubeconfig endpoint is not the owned control plane");
    return true;
  }
  if (mode == "jbod-owner-system" || mode == "jbod-owner-cluster") {
    owner_need(request.at("system").at("metadata").at("uid") ==
                   record.at("kube_system_uid"),
               "Kubernetes cluster identity changed");
    if (mode == "jbod-owner-system")
      return true;
    owner_need(request.at("marker") == record.at("owner"),
               "external witness mount differs from this lab");
    return record;
  }
  if (mode == "jbod-owner-namespace") {
    owner_need(request.at("namespace")
                       .at("metadata")
                       .at("labels")
                       .at("lab.example/owner") == record.at("owner"),
               "namespace is not owned by this lab");
    return true;
  }
  throw std::runtime_error("unknown JBOD ownership mode");
}
} // namespace orders
