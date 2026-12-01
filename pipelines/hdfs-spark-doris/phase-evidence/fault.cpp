// Read-only Spark fault admission. Docker/REST collection and recovery stay in
// this example's Python controller; archived state never invents live
// ownership.
#include <algorithm>
#include <arpa/inet.h>
#include <chrono>
#include <cstdint>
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
void require(bool value, const char *message) {
  if (!value)
    throw std::runtime_error(message);
}
std::string text(const json &value) {
  require(value.is_string(), "Expected fault identity string");
  auto result = value.get<std::string>();
  require(!result.empty() && result.find('\0') == result.npos,
          "Empty or NUL fault identity");
  return result;
}
std::uint64_t integer(const json &value) {
  require(value.is_number_integer() &&
              (value.is_number_unsigned() || value.get<std::int64_t>() >= 0),
          "Expected exact nonnegative fault integer");
  return value.get<std::uint64_t>();
}
std::string batch(const json &request) {
  const auto mode = text(request.at("phase"));
  require(mode == "executor-failure" || mode == "datanode-failure",
          "Unknown fault phase");
  return mode == "executor-failure" ? "executor" : "datanode";
}
json active(const json &request) {
  const auto expected = batch(request) + "-publication-write";
  const auto &apps = request.at("applications");
  require(apps.is_null() || apps.is_array(),
          "Malformed Spark application list");
  if (apps.empty())
    return nullptr;
  const auto app = text(apps.front().at("id"));
  json jobs = json::array(), executors = json::array();
  for (const auto *key : {"jobs", "executors"})
    require(request.at(key).is_null() || request.at(key).is_array(),
            "Malformed Spark activity list");
  for (const auto &job : request.at("jobs"))
    if (job.value("jobGroup", json()) == expected) {
      require(job.at("status") == "RUNNING", "Publication job is not running");
      jobs.push_back(job);
    }
  std::set<std::string> ids;
  for (const auto &executor : request.at("executors")) {
    const auto id = text(executor.at("id"));
    require(ids.insert(id).second, "Repeated Spark executor identity");
    if (id != "driver" && integer(executor.value("activeTasks", json(0))) > 0) {
      require(executor.at("isActive") == true, "Spark executor is not active");
      executors.push_back(executor);
    }
  }
  if (jobs.empty() || executors.empty())
    return nullptr;
  return {{"app", app},
          {"active_executors", executors},
          {"publication_jobs", jobs}};
}
json victim(const json &request) {
  const auto operation = batch(request);
  const auto &proof = request.at("task_proof");
  const auto checked =
      active({{"phase", request.at("phase")},
              {"applications", json::array({{{"id", proof.at("app")}}})},
              {"jobs", proof.at("publication_jobs")},
              {"executors", proof.at("active_executors")}});
  require(!checked.is_null(), "No active publication task");
  require(checked.at("active_executors") == proof.at("active_executors") &&
              checked.at("publication_jobs") == proof.at("publication_jobs"),
          "Task proof contains unselected activity records");
  if (operation == "datanode")
    return "dn1";
  const auto host_port =
      text(proof.at("active_executors").front().at("hostPort"));
  const auto host = host_port.substr(0, host_port.find(':'));
  if (host == "worker1" || host == "worker2")
    return host;
  const auto &bindings = request.at("bindings");
  require(bindings.is_object(), "Malformed owned worker address map");
  if (bindings.empty())
    return nullptr;
  require(bindings.size() == 2 && bindings.contains("worker1") &&
              bindings.contains("worker2"),
          "Incomplete owned worker address map");
  std::set<std::string> addresses;
  json found = nullptr;
  for (const auto *role : {"worker1", "worker2"}) {
    require(bindings.at(role).is_array(), "Malformed owned worker addresses");
    for (const auto &address : bindings.at(role)) {
      const auto value = text(address);
      in_addr parsed{};
      require(::inet_pton(AF_INET, value.c_str(), &parsed) == 1,
              "Expected native owned-worker IPv4 address");
      require(addresses.insert(value).second, "Ambiguous owned worker address");
      if (value == host)
        found = role;
    }
  }
  require(!found.is_null(), "Cannot map active executor to owned worker");
  return found;
}
void stopped(const json &state, int code) {
  require(state.at("Running") == false && state.at("Paused") == false &&
              state.at("Restarting") == false && state.at("Dead") == false &&
              state.at("OOMKilled") == false &&
              state.at("Status") == "exited" && integer(state.at("Pid")) == 0 &&
              integer(state.at("ExitCode")) == static_cast<unsigned>(code) &&
              state.at("Error") == "",
          "Declared fault process exit is not proven");
}
void killed(const json &request) {
  const auto &before = request.at("before"), &after = request.at("killed");
  require(before.at("Running") == true && before.at("Status") == "running" &&
              before.at("Paused") == false &&
              before.at("Restarting") == false && before.at("Dead") == false &&
              integer(before.at("Pid")) > 0 &&
              text(before.at("StartedAt")) == text(after.at("StartedAt")) &&
              before.at("StartedAt") != "0001-01-01T00:00:00Z",
          "Fault victim process incarnation changed");
  stopped(after, 137);
}
// Docker stores an RFC3339Nano UTC finish time; Spark TaskInfo uses integer
// milliseconds. Preserve that explicit millisecond floor without float
// rounding.
std::uint64_t finished_ms(const json &value) {
  static const std::regex pattern(
      R"((\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?Z)");
  const auto time = text(value);
  std::smatch match;
  require(std::regex_match(time, match, pattern),
          "Invalid native fault finish time");
  const auto n = [&](int i) { return std::stoi(match[i]); };
  const std::chrono::year_month_day date{
      std::chrono::year(n(1)), std::chrono::month(static_cast<unsigned>(n(2))),
      std::chrono::day(static_cast<unsigned>(n(3)))};
  require(n(1) >= 1970 && date.ok() && n(4) < 24 && n(5) < 60 && n(6) < 60,
          "Invalid native fault calendar time");
  const auto seconds = std::chrono::duration_cast<std::chrono::seconds>(
                           std::chrono::sys_days(date).time_since_epoch())
                           .count() +
                       n(4) * 3600 + n(5) * 60 + n(6);
  auto fraction = match[7].str();
  fraction.resize(3, '0');
  return static_cast<std::uint64_t>(seconds) * 1000 + std::stoul(fraction);
}
json parse_event(std::string_view line) {
  std::vector<std::set<std::string>> keys;
  return json::parse(
      line, [&](int depth, json::parse_event_t event, json &value) {
        require(depth <= 64, "Excessive native Spark event nesting");
        if (event == json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == json::parse_event_t::object_end)
          keys.pop_back();
        else if (event == json::parse_event_t::key)
          require(keys.back().insert(value.get<std::string>()).second,
                  "Duplicate native Spark event field");
        return true;
      });
}
json complete(const json &request) {
  const auto operation = batch(request);
  require(integer(request.at("driver_exit")) == 0,
          "Faulted job failed; preserve its unpublished stage");
  require(
      request.at("driver_log").get<std::string>().find("PIPELINE_RESULT ") !=
          std::string::npos,
      "Missing verified publication result");
  const auto &proof = request.at("task_proof");
  require(victim(request) == request.at("victim"),
          "Unproven selected fault actor");
  const auto app = text(proof.at("app"));
  const auto role = text(request.at("victim"));
  require(
      (operation == "executor" && (role == "worker1" || role == "worker2")) ||
          (operation == "datanode" && role == "dn1"),
      "Wrong fault actor role");
  killed(request);
  stopped(request.at("driver_state"), 0);
  const auto floor = finished_ms(request.at("killed").at("FinishedAt"));
  const auto executor = text(proof.at("active_executors").front().at("id"));
  const auto host_port =
      text(proof.at("active_executors").front().at("hostPort"));
  const auto selected_host = host_port.substr(0, host_port.find(':'));
  std::istringstream input(request.at("events").get<std::string>());
  std::string current;
  json failures = json::array();
  bool matching_loss = false;
  for (std::string line; std::getline(input, line);) {
    if (!line.starts_with('{'))
      continue;
    const auto event = parse_event(line);
    if (event.value("Event", json()) == "SparkListenerApplicationStart")
      current = text(event.at("App ID"));
    if (current != app ||
        event.value("Event", json()) != "SparkListenerTaskEnd" ||
        event.value("Task End Reason", json::object())
                .value("Reason", json()) == "Success")
      continue;
    failures.push_back(event);
    const auto &reason = event.value("Task End Reason", json::object());
    const auto &task = event.at("Task Info");
    if (reason.value("Reason", json()) == "ExecutorLostFailure" &&
        reason.value("Executor ID", json()) == executor &&
        task.at("Executor ID") == executor &&
        (task.at("Host") == role || task.at("Host") == selected_host) &&
        integer(task.at("Finish Time")) >= floor) {
      require(integer(task.at("Finish Time")) <= INT64_MAX,
              "Spark task time exceeds its signed 64-bit representation");
      matching_loss = true;
    }
  }
  require(operation != "executor" || matching_loss,
          "No native post-fault loss for the selected executor");
  return failures;
}
} // namespace

nlohmann::json verify_fault(std::string_view mode,
                            const nlohmann::json &request) {
  if (mode == "fault-active")
    return active(request);
  if (mode == "fault-victim")
    return victim(request);
  if (mode == "fault-killed") {
    killed(request);
    return true;
  }
  if (mode == "fault-complete")
    return complete(request);
  throw std::runtime_error("Unknown native Spark fault decision");
}
