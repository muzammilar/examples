#include <algorithm>
#include <cctype>
#include <charconv>
#include <cstdint>
#include <filesystem>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>

#include <nlohmann/json.hpp>

namespace {
using Json = nlohmann::json;

void require(bool valid, std::string_view message) {
  if (!valid)
    throw std::runtime_error(std::string(message));
}

bool pid_number(std::string_view pid) {
  std::int32_t number = 0;
  const auto [end, error] =
      std::from_chars(pid.data(), pid.data() + pid.size(), number);
  return error == std::errc{} && end == pid.data() + pid.size() && number > 1;
}

bool blank(std::string_view text) {
  return std::all_of(text.begin(), text.end(), [](unsigned char character) {
    return std::isspace(character) != 0;
  });
}

void preflight(const Json &request) {
  const auto old = request.at("node").get<std::string>();
  require(old == "nn1" || old == "nn2", "Unexpected NameNode role");
  const auto standby = old == "nn1" ? "nn2" : "nn1";
  const auto &roles = request.at("roles");
  require(roles.is_object() && roles.size() == 2 &&
              roles.at(old).at("State") == "active" &&
              roles.at(standby).at("State") == "standby",
          "Expected one active and one standby NameNode");
  const auto id = request.at("container_id").get<std::string>();
  const auto root_text = request.at("checkout").get<std::string>();
  const std::filesystem::path root(root_text);
  require(id.size() == 64 &&
              std::all_of(id.begin(), id.end(),
                          [](char character) {
                            return (character >= '0' && character <= '9') ||
                                   (character >= 'a' && character <= 'f');
                          }) &&
              request.at("project") == "hadoop-metadata-ha" &&
              request.at("service") == old && root.is_absolute() &&
              root_text.find('\0') == root_text.npos &&
              std::filesystem::canonical(root) == root &&
              request.at("working_dir") == root_text,
          "Wrong fault ownership or incomplete NameNode container identity");
  const auto pid = request.at("pid").get<std::string>();
  require(pid_number(pid), "Unexpected native daemon PID");
  const auto start = request.at("start_ticks").get<std::string>();
  std::uint64_t start_ticks = 0;
  const auto [end, error] =
      std::from_chars(start.data(), start.data() + start.size(), start_ticks);
  require(error == std::errc{} && end == start.data() + start.size() &&
              start_ticks > 0,
          "Missing NameNode process start time");
  const auto command = request.at("cmdline").get<std::string>();
  std::istringstream tokens(command);
  std::string argument;
  while (std::getline(tokens, argument, '\0')) {
    if (argument == "org.apache.hadoop.hdfs.server.namenode.NameNode")
      return;
  }
  throw std::runtime_error("PID does not identify NameNode");
}

void paused(const Json &request) {
  const auto pid = request.at("pid").get<std::string>();
  require(pid_number(pid), "Unexpected native daemon PID");
  std::istringstream lines(request.at("status").get<std::string>());
  std::string line, actual_pid, state;
  bool seen_pid = false, seen_state = false;
  while (std::getline(lines, line)) {
    std::istringstream fields(line);
    std::string key;
    if (!(fields >> key))
      continue;
    if (key == "Pid:") {
      require(!seen_pid && bool(fields >> actual_pid),
              "Invalid paused process PID field");
      seen_pid = true;
    } else if (key == "State:") {
      require(!seen_state && bool(fields >> state),
              "Invalid paused process state field");
      seen_state = true;
    }
  }
  require(seen_pid && seen_state && actual_pid == pid && state == "T",
          "Target NameNode process not observed stopped");
}

void fenced(const Json &request) {
  const auto pid = request.at("pid").get<std::string>();
  const auto old = request.at("node").get<std::string>();
  require(pid_number(pid) && (old == "nn1" || old == "nn2"),
          "Invalid fenced NameNode identity");
  const auto next = old == "nn1" ? "nn2" : "nn1";
  const auto &roles = request.at("roles");
  require(roles.at(next).value("State", "") == "active" &&
              roles.at(old).value("State", "") != "active",
          "Native fencing did not end with the standby active");
  std::istringstream lines(request.at("logs").get<std::string>());
  std::string line;
  bool proved = false;
  constexpr std::string_view marker = "OPENSSH_FENCE ";
  while (std::getline(lines, line)) {
    const auto position = line.find(marker);
    if (position == line.npos)
      continue;
    const auto body = line.substr(position + marker.size());
    if (!body.starts_with('{'))
      continue;
    require(body.find('\0') == body.npos, "NUL in native SSH proof");
    const auto proof = Json::parse(body);
    const auto &pids = proof.at("pids");
    require(pids.is_array(), "Invalid native SSH PID roster");
    const auto &port = proof.at("port");
    if (proof.at("host") == old && port.is_number_unsigned() && port == 9000 &&
        proof.at("listener") == "refused" &&
        std::find(pids.begin(), pids.end(), pid) != pids.end())
      proved = true;
  }
  require(proved, "No exact native SSH kill proof for the old NameNode");
  const auto &probe = request.at("absence");
  const auto &exit = probe.at("exit");
  require(
      exit.is_number_unsigned() && exit == 1 &&
          blank(probe.at("stdout").get<std::string>()) &&
          blank(probe.at("stderr").get<std::string>()),
      "Old NameNode disappearance was not proved by a clean missing-file exit");
}
} // namespace

nlohmann::json verify_fence(std::string_view mode,
                            const nlohmann::json &request) {
  if (mode == "fence-preflight")
    preflight(request);
  else if (mode == "fence-paused")
    paused(request);
  else if (mode == "fence-complete")
    fenced(request);
  else
    throw std::runtime_error("Unknown native fencing operation");
  return true;
}
