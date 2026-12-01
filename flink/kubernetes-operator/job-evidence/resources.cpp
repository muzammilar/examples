#include <algorithm>
#include <array>
#include <charconv>
#include <cmath>
#include <cstdint>
#include <map>
#include <optional>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

namespace {
using Json = nlohmann::json;
using Row = nlohmann::ordered_json;
using Count = std::uint64_t;
constexpr std::array<const char *, 5> keys{"rbytes", "wbytes", "rios", "wios",
                                           "cpu_usec"};
using Counters = std::array<Count, keys.size()>;

void add(Count &total, Count value) {
  if (value > UINT64_MAX - total)
    throw std::runtime_error("Flink cgroup total overflow");
  total += value;
}

Count counter(const std::string &text) {
  Count value = 0;
  const auto [end, error] =
      std::from_chars(text.data(), text.data() + text.size(), value);
  if (error != std::errc{} || end != text.data() + text.size())
    throw std::runtime_error("Invalid Flink cgroup counter");
  return value;
}

struct Sample {
  Counters counters{};
  Count current = 0, peak = 0;
};

std::optional<Sample> sample(const std::string &raw) {
  constexpr auto multi = std::regex::ECMAScript | std::regex::multiline;
  static const std::regex cpu(R"(^usage_usec ([0-9]+)$)", multi);
  static const std::regex current(R"(^memory\.current\n([0-9]+)$)", multi);
  static const std::regex peak(R"(^memory\.peak\n([0-9]+)$)", multi);
  static const std::array<std::regex, 4> io{
      std::regex(R"(\brbytes=([0-9]+))"), std::regex(R"(\bwbytes=([0-9]+))"),
      std::regex(R"(\brios=([0-9]+))"), std::regex(R"(\bwios=([0-9]+))")};
  std::smatch usage, memory, maximum;
  if (!std::regex_search(raw, usage, cpu) ||
      !std::regex_search(raw, memory, current) ||
      !std::regex_search(raw, maximum, peak))
    return std::nullopt;
  Sample result{};
  result.counters[4] = counter(usage[1]);
  result.current = counter(memory[1]);
  result.peak = counter(maximum[1]);
  for (std::size_t index = 0; index < io.size(); ++index)
    for (std::sregex_iterator match(raw.begin(), raw.end(), io[index]), end;
         match != end; ++match)
      add(result.counters[index], counter((*match)[1]));
  return result;
}

struct Actor {
  std::string name;
  Count observations = 0, current = 0, lifetime = 0;
  double first = 0, last = 0;
  Counters prior{}, deltas{};

  void observe(double seconds, const Sample &value) {
    if (observations++ == 0)
      first = seconds;
    else
      for (std::size_t index = 0; index < keys.size(); ++index)
        if (value.counters[index] > prior[index])
          add(deltas[index], value.counters[index] - prior[index]);
    last = seconds;
    prior = value.counters;
    current = std::max(current, value.current);
    lifetime = std::max(lifetime, value.peak);
  }

  Json report() const {
    const auto span = last - first;
    Json totals = Json::object();
    for (std::size_t index = 0; index < keys.size(); ++index)
      totals[keys[index]] = deltas[index];
    const auto rate = [&](double numerator, double scale = 1) -> Json {
      if (span == 0)
        return nullptr;
      const auto normalized = numerator / span * scale;
      if (!std::isfinite(normalized))
        throw std::runtime_error("Flink resource rate is not finite");
      return normalized;
    };
    return {
        {"pod", name},
        {"samples", observations},
        {"observation_s", span},
        {"average_cpu_pct_of_one_core_lower_bound", rate(deltas[4] / 1e6, 100)},
        {"sampled_memory_current_peak_bytes", current},
        {"native_cgroup_lifetime_memory_peak_bytes", lifetime},
        {"observed_positive_deltas_lower_bound", totals},
        {"read_bytes_per_s_lower_bound", rate(deltas[0])},
        {"write_bytes_per_s_lower_bound", rate(deltas[1])},
        {"read_iops_lower_bound", rate(deltas[2])},
        {"write_iops_lower_bound", rate(deltas[3])}};
  }
};
} // namespace

nlohmann::json resource_summary(const nlohmann::json &input) {
  std::set<std::string> nodes, images;
  std::vector<Actor> actors;
  std::map<std::string, std::size_t> actor_index;
  const auto name = input.at("name").get<std::string>();
  std::istringstream history(input.at("history").get<std::string>());
  Json checkpoints;
  double prior = 0;
  for (std::string line; std::getline(history, line);) {
    if (line.find('\0') != line.npos)
      throw std::runtime_error("Raw NUL in Flink history");
    const auto row = Row::parse(line);
    const auto elapsed = row.at("elapsed_s").get<double>();
    if (!std::isfinite(elapsed) || elapsed < prior)
      throw std::runtime_error("Flink observation time moved backward");
    prior = elapsed;
    if (row.contains("checkpoints"))
      checkpoints = row.at("checkpoints").at("counts");
    for (const auto &pod : row.at("pods").at("items")) {
      const auto &labels = pod.at("metadata").value("labels", Row::object());
      if (labels.value("component", "") == "taskmanager" &&
          pod.at("spec").contains("nodeName"))
        nodes.insert(pod.at("spec").at("nodeName").get<std::string>());
      for (const auto &status : pod.value("status", Row::object())
                                    .value("containerStatuses", Row::array())) {
        const auto image = status.value("imageID", std::string());
        if (!image.empty())
          images.insert(image);
      }
    }
    for (const auto &[pod, counters] : row.at("cgroups").items()) {
      if (counters.at("code") != 0)
        continue;
      const auto value = sample(counters.at("out").get<std::string>());
      if (!value)
        continue;
      const auto [index, inserted] = actor_index.emplace(pod, actors.size());
      if (inserted)
        actors.push_back(Actor{.name = pod});
      actors[index->second].observe(elapsed, *value);
    }
  }
  Json resources = Json::array();
  for (const auto &actor : actors)
    resources.push_back(actor.report());
  return {{"history", name},
          {"last_observed_checkpoint_counts", checkpoints},
          {"observed_taskmanager_workers", nodes},
          {"container_image_ids", images},
          {"resources", resources}};
}
