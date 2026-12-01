#include <array>
#include <cstdint>
#include <iostream>
#include <regex>
#include <stdexcept>
#include <string>
#include <string_view>

#include <nlohmann/json.hpp>

namespace {
using Json = nlohmann::json;

void require(bool condition, std::string_view message) {
  if (!condition)
    throw std::runtime_error(std::string(message));
}

std::uint64_t counter(const Json &value) {
  require(value.is_number_unsigned(), "Invalid Flink checkpoint count");
  return value.get<std::uint64_t>();
}

std::string job_id(const Json &status) {
  const auto value = status.at("jobId").get<std::string>();
  require(status.at("jobName") == "orders" && value.size() == 32 &&
              value.find_first_not_of("0123456789abcdef") == value.npos,
          "Checkpoint observation belongs to a different Flink job");
  return value;
}

bool uid(const std::string &value) {
  static const std::regex pattern(
      R"([0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12})");
  return std::regex_match(value, pattern);
}

Json victim(const Json &request) {
  const auto &job = request.at("job");
  require(job.at("state") == "RUNNING", "Flink job is not running");
  const auto running = job_id(job);
  const auto &counts = request.at("checkpoints").at("counts");
  const auto before = counter(counts.at("restored"));
  if (counter(counts.at("completed")) == 0)
    return nullptr;
  const auto &manager = request.at("manager");
  const auto owner = manager.at("uid").get<std::string>();
  require(manager.at("name") == "orders" &&
              manager.at("namespace") == "flink-lab" && uid(owner),
          "Missing owned Flink Deployment identity");
  for (const auto &pod : request.at("pods").at("items")) {
    const auto &meta = pod.at("metadata");
    const auto labels = meta.value("labels", Json::object());
    if (labels.value("component", "") != "taskmanager" ||
        labels.value("app", "") != "orders" ||
        pod.at("status").value("phase", "") != "Running" ||
        meta.contains("deletionTimestamp"))
      continue;
    const auto owners = meta.value("ownerReferences", Json::array());
    if (owners.size() != 1)
      continue;
    const auto &reference = owners.front();
    if (reference.value("kind", "") != "Deployment" ||
        reference.value("name", "") != "orders" ||
        reference.value("uid", "") != owner ||
        reference.value("controller", false) != true)
      continue;
    static const std::regex name_pattern(R"(orders-taskmanager-[0-9]+-[0-9]+)");
    const auto name = meta.at("name").get<std::string>();
    const auto epoch = meta.at("uid").get<std::string>();
    require(meta.at("namespace") == "flink-lab" && uid(epoch) &&
                std::regex_match(name, name_pattern),
            "Invalid owned Flink worker identity");
    return {{"pod", name},
            {"uid", epoch},
            {"job_id", running},
            {"restored_before", before}};
  }
  throw std::runtime_error("No running worker owned by this Flink Deployment");
}

Json restoration(const Json &request) {
  const auto &job = request.at("job"), &fault = request.at("fault");
  require(job_id(job) == fault.at("job_id").get<std::string>(),
          "Flink job identity changed after worker loss");
  const auto before = counter(fault.at("restored_before"));
  const auto now =
      counter(request.at("checkpoints").at("counts").at("restored"));
  require(now >= before, "Flink checkpoint restore count decreased");
  return {{"restored", now}, {"recovered", now > before}};
}

Json read_request() {
  std::array<char, 65536> buffer{};
  std::string bytes;
  while (std::cin.read(buffer.data(), buffer.size()) || std::cin.gcount()) {
    const auto count = static_cast<std::size_t>(std::cin.gcount());
    require(bytes.size() + count <= 8 * 1024 * 1024,
            "Flink evidence exceeds 8 MiB");
    bytes.append(buffer.data(), count);
  }
  require(std::cin.eof() && !std::cin.bad() && bytes.find('\0') == bytes.npos,
          "Invalid Flink request bytes");
  return Json::parse(bytes);
}
} // namespace

nlohmann::json resource_summary(const nlohmann::json &input);

int main(int argc, char **argv) {
  try {
    require(argc == 2,
            "Usage: flink-job-evidence victim|restoration|resources");
    const std::string_view mode(argv[1]);
    if (mode == "--source-sha256")
      std::cout << FLINK_SOURCE_SHA256 << '\n';
    else {
      const auto input = read_request();
      Json result;
      if (mode == "victim")
        result = victim(input);
      else if (mode == "restoration")
        result = restoration(input);
      else if (mode == "resources")
        result = resource_summary(input);
      else
        throw std::runtime_error("Unknown Flink evidence mode");
      std::cout << result.dump() << '\n';
    }
    std::cout.flush();
    return std::cout ? 0 : 2;
  } catch (const std::exception &error) {
    std::cerr << "flink-job-evidence: " << error.what() << '\n';
    return 2;
  }
}
