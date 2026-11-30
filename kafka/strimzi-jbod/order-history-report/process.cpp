#include "report.hpp"
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <limits>
#include <set>
#include <sstream>
#include <stdexcept>

namespace orders {
std::string_view process_source_sha256() noexcept {
  return ORDER_REPORT_SOURCE_SHA256;
}

namespace {
using nlohmann::json;

void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}

std::uint64_t count(const json &value) {
  require(value.is_number_unsigned() ||
              (value.is_number_integer() && value.get<std::int64_t>() >= 0),
          "invalid process evidence counter");
  return value.get<std::uint64_t>();
}

double timestamp(const json &value) {
  require(value.is_number(), "expected process evidence timestamp");
  const auto time = value.get<double>();
  require(std::isfinite(time) && time > 0,
          "invalid process evidence timestamp");
  return time;
}

const std::array roles{"kafka-controllers-0", "kafka-controllers-1",
                       "kafka-controllers-2", "kafka-brokers-3",
                       "kafka-brokers-4",     "kafka-brokers-5"};

bool full_roster(const json &pods) {
  require(pods.is_object(), "expected a Kubernetes process roster");
  return pods.size() == roles.size() &&
         std::ranges::all_of(
             roles, [&](const char *role) { return pods.contains(role); });
}

const std::string &identifier(const json &value) {
  const auto &id = value.get_ref<const std::string &>();
  require(id.size() == 64 &&
              id.find_first_not_of("0123456789abcdef") == id.npos,
          "invalid CRI container ID");
  return id;
}

void validate_roster(const json &pods) {
  require(full_roster(pods), "expected three brokers and three controllers");
  std::set<std::string_view> containers, pods_seen;
  for (const auto &[role, member] : pods.items()) {
    const auto &uid = member.at("uid").get_ref<const std::string &>();
    const auto &node = member.at("node").get_ref<const std::string &>();
    require(!uid.empty() && !node.empty() && pods_seen.insert(uid).second &&
                containers.insert(identifier(member.at("container"))).second &&
                member.at("ready").is_boolean(),
            "invalid or duplicate Kafka process identity");
    count(member.at("restarts"));
  }
}

std::uint64_t crash_pid(const json &request, const json &old,
                        std::string_view target) {
  const auto &inspection = request.at("inspection");
  const auto &status = inspection.at("status");
  const auto &labels = status.at("labels");
  const auto &id = identifier(old.at("container"));
  require(old.at("ready") == true && status.at("id") == id &&
              status.at("state") == "CONTAINER_RUNNING" &&
              labels.at("io.kubernetes.container.name") == "kafka" &&
              labels.at("io.kubernetes.pod.uid") == old.at("uid") &&
              labels.at("io.kubernetes.pod.name") == target &&
              labels.at("io.kubernetes.pod.namespace") == "kafka",
          "CRI target identity is not the running Kafka role owner");
  const auto pid = count(inspection.at("info").at("pid"));
  require(pid > 1 && pid <= static_cast<std::uint64_t>(
                                std::numeric_limits<int>::max()),
          "refusing unsafe PID");
  return pid;
}

bool cgroup_owner(const json &request, const std::string &id) {
  std::istringstream lines(request.at("cgroup").get<std::string>());
  const auto scope = "cri-containerd-" + id + ".scope";
  bool matched = false;
  for (std::string line; std::getline(lines, line);) {
    const auto hierarchy = line.find(':');
    require(hierarchy != line.npos && hierarchy > 0 &&
                std::string_view(line)
                        .substr(0, hierarchy)
                        .find_first_not_of("0123456789") == line.npos &&
                line.find('\0') == line.npos,
            "invalid proc cgroup record");
    const auto delimiter = line.find(':', hierarchy + 1);
    require(delimiter != line.npos && delimiter + 1 < line.size() &&
                line[delimiter + 1] == '/',
            "invalid proc cgroup path");
    const auto slash = line.rfind('/');
    const auto leaf = std::string_view(line).substr(slash + 1);
    matched |= leaf == id || leaf == scope;
  }
  return matched;
}

bool exited(const json &request, const std::string &id) {
  const auto &rows = request.at("records").at("containers");
  require(rows.is_array(), "invalid CRI container roster");
  std::set<std::string_view> seen;
  const std::string *target_state = nullptr;
  for (const auto &record : rows) {
    const auto &container = identifier(record.at("id"));
    const auto &state = record.at("state").get_ref<const std::string &>();
    require(seen.insert(container).second,
            "duplicate CRI container observation");
    require(state == "CONTAINER_CREATED" || state == "CONTAINER_RUNNING" ||
                state == "CONTAINER_EXITED" || state == "CONTAINER_UNKNOWN",
            "unknown CRI container state");
    if (container == id)
      target_state = &state;
  }
  return target_state == nullptr || *target_state == "CONTAINER_EXITED";
}

bool restarted(const json &before, const json &after,
               const std::string &target) {
  if (!full_roster(after))
    return false;
  validate_roster(after);
  for (const auto &[role, member] : before.items()) {
    const auto &current = after.at(role);
    require(member.at("uid") == current.at("uid") &&
                member.at("node") == current.at("node"),
            "Kafka Pod ownership changed during the process fault");
    if (role != target) {
      require(member.at("container") == current.at("container") &&
                  count(member.at("restarts")) == count(current.at("restarts")),
              "unrelated Kafka survivor restarted");
    }
  }
  const auto &original = before.at(target);
  const auto &current = after.at(target);
  if (current.at("container") == original.at("container") ||
      current.at("ready") != true)
    return false;
  const auto previous = count(original.at("restarts"));
  const auto observed = count(current.at("restarts"));
  require(observed > previous && observed - previous == 1,
          "target must have restarted exactly once");
  return true;
}

std::array<std::uint64_t, 2> progress(const json &values,
                                      const std::string &run) {
  require(values.is_array() && values.size() == 2,
          "expected independent producer and reader progress");
  for (const auto &row : values) {
    require(row.at("run_id") == run && row.at("topic") == "orders-" + run,
            "foreign live workload progress");
    timestamp(row.at("time"));
  }
  const auto acks = count(values[0].at("acknowledged"));
  const auto reads = count(values[1].at("unique_messages"));
  require(!values[0].contains("aborted") &&
              values[0].at("finish_requested") == false &&
              values[1].at("stopped_by_controller") == false,
          "workload progress comes from a stopping actor");
  require(acks <= count(values[0].at("enqueued")) &&
              reads <= count(values[1].at("deliveries")),
          "progress exceeds observed sends or reads");
  return {acks, reads};
}
} // namespace

nlohmann::json jbod_process(const json &request) {
  const auto mode = request.at("mode").get<std::string>();
  if (mode == "jbod-process-progress" || mode == "jbod-process-window") {
    const auto run = request.at("run_id").get<std::string>();
    require(run.size() == 32 &&
                run.find_first_not_of("0123456789abcdef") == run.npos,
            "invalid live workload run identity");
    const auto &after = request.at("after");
    const auto counters = progress(after, run);
    if (mode == "jbod-process-progress") {
      const auto now = timestamp(request.at("now"));
      for (const auto &row : after) {
        const auto age = now - timestamp(row.at("time"));
        require(age >= -2 && age <= 20,
                "stale or future live workload progress");
      }
      return true;
    }
    const auto &before = request.at("before");
    const auto initial = progress(before, run);
    for (std::size_t role = 0; role < counters.size(); ++role)
      require(counters[role] > initial[role] &&
                  timestamp(after[role].at("time")) >
                      timestamp(before[role].at("time")),
              "independent writer and reader did not both make progress");
    require(count(after[0].at("enqueued")) >= count(before[0].at("enqueued")) &&
                count(after[1].at("deliveries")) >=
                    count(before[1].at("deliveries")),
            "workload attempt or delivery counter moved backwards");
    return {{"ack_delta", counters[0] - initial[0]},
            {"read_delta", counters[1] - initial[1]}};
  }
  const auto &before = request.at("before");
  validate_roster(before);
  const auto target = request.at("target").get<std::string>();
  const auto &original = before.at(target);
  const auto &id = identifier(original.at("container"));
  if (mode == "jbod-process-pid") {
    require(std::ranges::all_of(
                before,
                [](const json &member) { return member.at("ready") == true; }),
            "all Kafka roles must be ready before the process fault");
    return crash_pid(request, original, target);
  }
  if (mode == "jbod-process-cgroup") {
    require(cgroup_owner(request, id),
            "CRI PID does not belong to the exact old container");
    return true;
  }
  if (mode == "jbod-process-exited")
    return exited(request, id);
  if (mode == "jbod-process-restarted")
    return restarted(before, request.at("after"), target);
  throw std::runtime_error("unknown Kafka process evidence mode");
}
} // namespace orders
