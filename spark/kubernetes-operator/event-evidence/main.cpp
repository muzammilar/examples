#include <array>
#include <cstdint>
#include <iostream>
#include <regex>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>

#include <nlohmann/json.hpp>

namespace {
using Json = nlohmann::json;

void require(bool condition, std::string_view error) {
  if (!condition)
    throw std::runtime_error(std::string(error));
}

std::string application(const std::string &logs) {
  static const std::regex path(
      R"(Logging events to hdfs://namenode:9000/lab/events/(orders-write-[0-9]+)\.inprogress\b)");
  std::string found;
  for (std::sregex_iterator match(logs.begin(), logs.end(), path), end;
       match != end; ++match) {
    const auto id = (*match)[1].str();
    require(found.empty() || found == id,
            "Expected one native writer event-log path");
    found = id;
  }
  require(!found.empty(), "Missing native writer event-log path");
  return found;
}

std::uint64_t millis(const Json &value) {
  require(value.is_number_unsigned(),
          "Expected a native millisecond timestamp");
  return value.get<std::uint64_t>();
}

Json proof(const Json &request) {
  const auto writer = application(request.at("driver").get<std::string>());
  const auto &fault = request.at("fault");
  const auto executor = fault.at("executor_id").get<std::string>();
  require(!executor.empty() &&
              executor.find_first_not_of("0123456789") == executor.npos,
          "Invalid injected Spark executor identity");
  const auto injected = millis(request.at("injected_at_ms"));
  require(injected > 0, "Missing executor fault time");
  std::istringstream history(request.at("history").get<std::string>());
  Json removed = Json::array(), failed = Json::array();
  unsigned starts = 0;
  for (std::string line; std::getline(history, line);) {
    if (line.find_first_not_of(" \t\r") == line.npos)
      continue;
    require(line.find('\0') == line.npos, "Invalid raw Spark event line");
    auto event = Json::parse(line);
    const auto kind = event.at("Event").get<std::string>();
    if (kind == "SparkListenerApplicationStart") {
      require(++starts == 1 && event.at("App ID") == writer,
              "Mixed or wrong Spark application history");
    } else if (kind == "SparkListenerExecutorRemoved" &&
               event.at("Executor ID") == executor &&
               millis(event.at("Timestamp")) >= injected) {
      removed.push_back(std::move(event));
    } else if (kind == "SparkListenerTaskEnd") {
      const auto &task = event.at("Task Info");
      const auto &reason = event.at("Task End Reason");
      if (task.at("Executor ID") == executor &&
          reason.value("Reason", "") == "ExecutorLostFailure" &&
          reason.value("Executor ID", "") == executor &&
          millis(task.at("Finish Time")) >= injected)
        failed.push_back(std::move(event));
    }
  }
  require(starts == 1 && !removed.empty() && !failed.empty(),
          "Missing post-fault native removal and executor-loss task");
  return {{"application_id", writer},
          {"fault", fault},
          {"matching_executor_removals", std::move(removed)},
          {"matching_failed_tasks", std::move(failed)}};
}

Json read_request() {
  std::array<char, 65536> buffer{};
  std::string bytes;
  while (std::cin.read(buffer.data(), buffer.size()) || std::cin.gcount()) {
    const auto count = static_cast<std::size_t>(std::cin.gcount());
    require(bytes.size() + count <= 16 * 1024 * 1024,
            "Spark event request exceeds 16 MiB");
    bytes.append(buffer.data(), count);
  }
  require(std::cin.eof() && !std::cin.bad() && bytes.find('\0') == bytes.npos,
          "Invalid Spark evidence request");
  return Json::parse(bytes);
}
} // namespace

int main(int argc, char **argv) {
  try {
    require(argc == 2, "Usage: spark-event-evidence application|proof");
    const std::string_view mode(argv[1]);
    if (mode == "--source-sha256")
      std::cout << SPARK_EVENT_SOURCE_SHA256 << '\n';
    else {
      require(mode == "application" || mode == "proof",
              "Unknown evidence mode");
      const auto request = read_request();
      const auto result =
          mode == "proof"
              ? proof(request)
              : Json(application(request.at("driver").get<std::string>()));
      std::cout << result.dump() << '\n';
    }
    std::cout.flush();
    return std::cout ? 0 : 2;
  } catch (const std::exception &error) {
    std::cerr << "spark-event-evidence: " << error.what() << '\n';
    return 2;
  }
}
