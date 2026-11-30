#include "report.hpp"

#include <charconv>
#include <chrono>
#include <optional>
#include <string>
#include <utility>

namespace retained {
namespace {
using nlohmann::json;
using Timestamp = std::pair<std::string_view, unsigned>;
constexpr auto service = "com.docker.compose.service";

bool flag(const json &state, const char *field) {
  return state.at(field).get<bool>();
}

std::string label(const json &row, const char *key) {
  return row.at("Config").at("Labels").at(key).get<std::string>();
}

std::optional<Timestamp> timestamp(std::string_view text) {
  if (text.size() < 20 || text.size() > 30 || !text.ends_with('Z') ||
      text[4] != '-' || text[7] != '-' || text[10] != 'T' || text[13] != ':' ||
      text[16] != ':')
    return std::nullopt;
  const auto integer = [](std::string_view digits) {
    unsigned value{};
    const auto end = digits.data() + digits.size();
    const auto parsed = std::from_chars(digits.data(), end, value);
    if (parsed.ec != std::errc{} || parsed.ptr != end)
      return 100'000'000U;
    return value;
  };
  const auto year = integer(text.substr(0, 4));
  const auto month = integer(text.substr(5, 2));
  const auto day = integer(text.substr(8, 2));
  const std::chrono::year_month_day date{std::chrono::year{int(year)},
                                         std::chrono::month{month},
                                         std::chrono::day{day}};
  if (year <= 1 || year > 9999 || month > 12 || day > 31 || !date.ok() ||
      integer(text.substr(11, 2)) > 23 || integer(text.substr(14, 2)) > 59 ||
      integer(text.substr(17, 2)) > 59)
    return std::nullopt;
  unsigned nanos = 0;
  if (text.size() > 20) {
    const auto fraction = text.substr(20, text.size() - 21);
    if (text[19] != '.' || fraction.empty() ||
        fraction.find_first_not_of("0123456789") != fraction.npos)
      return std::nullopt;
    nanos = integer(fraction);
    for (auto digits = fraction.size(); digits < 9; ++digits)
      nanos *= 10;
  }
  return std::pair{text.substr(0, 19), nanos};
}

bool same_process(const json &previous, const json &stopped) {
  const auto &before = previous.at("State");
  const auto &after = stopped.at("State");
  const auto &identity = stopped.at("Id").get_ref<const std::string &>();
  const auto &started = after.at("StartedAt").get_ref<const std::string &>();
  const auto &finished = after.at("FinishedAt").get_ref<const std::string &>();
  const auto start_tick = timestamp(started), finish_tick = timestamp(finished);
  return identity.size() == 64 &&
         identity.find_first_not_of("0123456789abcdef") == identity.npos &&
         previous.at("Id") == identity && before.at("StartedAt") == started &&
         start_tick && finish_tick && *start_tick <= *finish_tick &&
         previous.at("RestartCount").is_number_integer() &&
         stopped.at("RestartCount").is_number_integer() &&
         previous.at("RestartCount") == stopped.at("RestartCount") &&
         after.at("Pid").is_number_integer() && after.at("Pid") == 0 &&
         label(previous, service) == label(stopped, service) &&
         label(previous, "com.docker.compose.project") ==
             label(stopped, "com.docker.compose.project") &&
         label(previous, "com.docker.compose.project.working_dir") ==
             label(stopped, "com.docker.compose.project.working_dir");
}

std::string_view trim_end(std::string_view entry) {
  const auto last = entry.find_last_not_of(" \t\r");
  return last == entry.npos ? std::string_view{} : entry.substr(0, last + 1);
}

bool separator(char ch) { return ch == ' ' || ch == '\t'; }

bool completion(std::istream &log, bool connect, std::string_view message,
                std::string_view logger, Timestamp started,
                bool docker_timestamps) {
  for (std::string line; std::getline(log, line);) {
    if (log.eof())
      break;
    auto entry = trim_end(line);
    if (entry.size() <= logger.size() || !entry.ends_with(logger) ||
        !separator(entry[entry.size() - logger.size() - 1]))
      continue;
    entry = trim_end(entry.substr(0, entry.size() - logger.size()));
    if (entry.size() <= message.size() || !entry.ends_with(message) ||
        !separator(entry[entry.size() - message.size() - 1]))
      continue;
    entry = trim_end(entry.substr(0, entry.size() - message.size()));
    if (docker_timestamps) {
      const auto separator_at = entry.find(' ');
      const auto tick = timestamp(entry.substr(0, separator_at));
      if (separator_at == entry.npos || !tick || *tick < started)
        continue;
      entry.remove_prefix(separator_at + 1);
    }
    const auto clock_offset = connect ? 0U : 1U;
    if (entry.size() <= clock_offset + 23 ||
        entry[clock_offset + 10] != (connect ? 'T' : ' ') ||
        entry[clock_offset + 19] != ',')
      continue;
    std::string clock(entry.substr(clock_offset, 23));
    clock[10] = 'T';
    clock[19] = '.';
    clock += 'Z';
    if (!timestamp(clock))
      continue;
    if (connect) {
      const auto level = entry.find_first_of(" \t");
      if (level == 23 && entry.size() > level + 6 &&
          entry.substr(level + 1, 4) == "INFO" && separator(entry[level + 5]) &&
          entry.find_first_not_of(" \t", level + 5) == entry.size() - 2 &&
          entry.ends_with("||"))
        return true;
    } else if (entry.size() == 30 && entry.starts_with('[') &&
               entry[11] == ' ' && entry.ends_with("] INFO")) {
      return true;
    }
  }
  if (!log.eof())
    throw std::runtime_error("shutdown log read failed");
  return false;
}

bool clean(const json &previous, const json &stopped, std::istream &log,
           bool docker_timestamps) {
  if (!same_process(previous, stopped))
    return false;
  const auto &state = stopped.at("State");
  if (flag(state, "Running") || flag(state, "OOMKilled") ||
      flag(state, "Restarting") || flag(state, "Paused") ||
      flag(state, "Dead") || state.at("Status") != "exited" ||
      state.at("Error") != "")
    return false;
  const auto &exit = state.at("ExitCode");
  if (!exit.is_number_integer())
    return false;
  const auto role = label(stopped, service);
  if (role == "processor" || role == "postgres")
    return exit == 0;
  if (exit != 0 && exit != 143)
    return false;
  const auto started =
      *timestamp(state.at("StartedAt").get_ref<const std::string &>());
  const auto matches = [&](bool connect, std::string_view message,
                           std::string_view logger) {
    return completion(log, connect, message, logger, started,
                      docker_timestamps);
  };
  if (role == "connect-1" || role == "connect-2")
    return matches(true, "Kafka Connect stopped",
                   "[org.apache.kafka.connect.runtime.Connect]");
  for (int node = 1; node <= 3; ++node) {
    if (role == "kafka-broker-" + std::to_string(node))
      return matches(false,
                     "[BrokerServer id=" + std::to_string(node + 3) +
                         "] shut down completed",
                     "(kafka.server.BrokerServer)");
    // KafkaRaftServer unregisters app-info after controller.shutdown() returns.
    if (role == "kafka-controller-" + std::to_string(node))
      return matches(false,
                     "App info kafka.server for " + std::to_string(node) +
                         " unregistered",
                     "(org.apache.kafka.common.utils.AppInfoParser)");
  }
  return false;
}
} // namespace

std::string_view shutdown_source_sha256() { return RETAINED_SOURCE_SHA256; }

json shutdown(const json &previous, const json &stopped, std::istream &log,
              bool docker_timestamps) {
  return {{"clean", clean(previous, stopped, log, docker_timestamps)}};
}
} // namespace retained
