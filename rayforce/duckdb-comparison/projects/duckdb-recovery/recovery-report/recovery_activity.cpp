#include "report.hpp"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <map>
#include <stdexcept>
#include <string>
#include <utility>

namespace benchmark_report {
namespace {
using nlohmann::json;

void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}

std::uint64_t counter(const json &value) {
  require(value.is_number_unsigned(), "expected an unsigned recovery counter");
  return value.get<std::uint64_t>();
}

void add(std::uint64_t &total, std::uint64_t value) {
  require(value <= UINT64_MAX - total, "recovery counter overflow");
  total += value;
}

struct Sample {
  std::string phase;
  std::string generation;
  double time;
  std::uint64_t cpu;
};

struct ResourceCell {
  json network;
  std::uint64_t memory = 0, memory_max = 0, samples = 0;
  double cpu = 0, window = 0, peak = 0;

  void observe(std::uint64_t charged, const json &network_bytes) {
    add(memory, charged);
    memory_max = std::max(memory_max, charged);
    ++samples;
    network = network_bytes;
  }

  void interval(const Sample &before, const Sample &after) {
    const auto elapsed = after.time - before.time;
    require(std::isfinite(elapsed) && elapsed > 0 && after.cpu >= before.cpu,
            "sample counters moved backwards");
    const auto core_seconds = (after.cpu - before.cpu) / 1e9;
    const auto percent = 100 * core_seconds / elapsed;
    cpu += core_seconds;
    window += elapsed;
    require(std::isfinite(window) && std::isfinite(percent),
            "nonfinite resource accumulation");
    peak = std::max(peak, percent);
  }

  json report() const {
    // Keep integral means as integers. Exact integer conversion precedes
    // division for a fractional mean, matching the original statistics.mean
    // calculation.
    constexpr std::uint64_t exact_double_limit = std::uint64_t{1} << 53;
    require(memory % samples == 0 || memory <= exact_double_limit,
            "fractional sample memory mean exceeds exact conversion budget");
    const auto average = memory % samples == 0
                             ? json(memory / samples)
                             : json(static_cast<double>(memory) / samples);
    json peak_percent;
    json mean_percent;
    if (window > 0) {
      const auto rate = 100 * cpu / window;
      require(std::isfinite(rate), "nonfinite mean CPU rate");
      peak_percent = peak > 0 ? json(peak) : json(0);
      mean_percent = rate;
    }
    return {{"memory_samples", samples},
            {"memory_mean_bytes", average},
            {"memory_max_bytes", memory_max},
            {"cpu_core_seconds", window > 0 ? json(cpu) : json(0)},
            {"window_s", window > 0 ? json(window) : json(0)},
            {"cpu_peak_percent_one_core_100", peak_percent},
            {"cpu_mean_percent_one_core_100", mean_percent},
            {"network_bytes_last_sample", network}};
  }
};

struct OperationCell {
  std::uint64_t earliest = UINT64_MAX, latest = 0;
  std::uint64_t attempts = 0, successes = 0;

  void observe(const json &event) {
    const auto start = counter(event.at("invocation_ns"));
    const auto finish = counter(event.at("monotonic_ns"));
    require(finish >= start, "operation completed before invocation");
    const auto &status = event.at("status");
    require(status == "ok" || status == "error",
            "unexpected or mismatched operation outcome in passing recovery");
    earliest = std::min(earliest, start);
    latest = std::max(latest, finish);
    ++attempts;
    successes += status == "ok";
  }

  json report() const {
    require(latest > earliest, "empty operation timing window");
    const auto duration = (latest - earliest) / 1e9;
    return {{"window_s", duration},
            {"attempted", attempts},
            {"ok_per_s", successes / duration},
            {"error_per_s", (attempts - successes) / duration}};
  }
};
} // namespace

nlohmann::json duckdb_recovery_activity(const nlohmann::json &request) {
  const auto &snapshots = request.at("resources");
  const auto &events = request.at("events");
  require(snapshots.is_array() && events.is_array(),
          "expected recovery histories");
  std::map<std::pair<std::string, std::string>, ResourceCell> resources;
  std::map<std::string, Sample> previous;
  std::uint64_t disk_peak = 0;
  bool disk_observed = false;
  for (const auto &snapshot : snapshots) {
    const auto phase = snapshot.at("phase").get<std::string>();
    if (const auto disk = snapshot.find("disk");
        disk != snapshot.end() && disk->contains("files")) {
      const auto &files = disk->at("files");
      require(files.is_object(), "invalid native file inventory");
      disk_observed = true;
      std::uint64_t bytes = 0;
      for (const auto &[name, value] : files.items())
        if (name.starts_with("events.duckdb"))
          add(bytes, counter(value.at("bytes")));
      disk_peak = std::max(disk_peak, bytes);
    }
    const auto &roles = snapshot.at("roles");
    require(roles.is_object(), "invalid resource role inventory");
    for (const auto &[role, observation] : roles.items()) {
      const auto sample = observation.find("sample");
      if (sample == observation.end() || sample->is_null())
        continue;
      const auto &value = *sample;
      const auto &stamp = value.at("time");
      require(stamp.is_number(), "invalid sample timestamp");
      Sample after{phase, observation.at("started_at").get<std::string>(),
                   stamp.get<double>(), counter(value.at("cpu_ns"))};
      require(std::isfinite(after.time) && after.time >= 0 &&
                  !after.generation.empty(),
              "incomplete sample generation or timestamp");
      auto &cell = resources[{phase, role}];
      cell.observe(counter(value.at("charged_memory_bytes")),
                   value.at("network_bytes"));
      if (auto before = previous.find(role);
          before != previous.end() && before->second.phase == phase &&
          before->second.generation == after.generation)
        cell.interval(before->second, after);
      previous.insert_or_assign(role, std::move(after));
    }
  }
  require(disk_observed, "no native storage inventory was sampled");
  json phase_resources = json::object();
  for (const auto &[key, cell] : resources)
    phase_resources[key.first][key.second] = cell.report();

  std::map<std::pair<std::string, std::string>, OperationCell> operations;
  for (const auto &event : events) {
    const auto kind = event.at("kind").get<std::string>();
    if (kind == "read" || kind == "write")
      operations[{event.at("phase").get<std::string>(), kind}].observe(event);
  }
  json rates = json::object();
  for (const auto &[key, cell] : operations)
    rates[key.first + "/" + key.second] = cell.report();
  return {{"phase_sample_summaries", phase_resources},
          {"operation_rates", rates},
          {"sampled_native_file_bytes_max", disk_peak}};
}
} // namespace benchmark_report
