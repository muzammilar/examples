#include "resources.hpp"
#include "evidence.hpp"
#include <algorithm>
#include <cctype>
#include <chrono>
#include <map>
#include <regex>
#include <vector>
namespace recovery_report {
std::string_view resource_source_sha256() { return REPORT_SOURCE_SHA256; }
namespace {
using nlohmann::json;
using namespace detail;
// Docker supplies RFC3339 timestamps. Match Python's explicit truncation to
// six fractional digits before converting to the epoch double used by deltas.
double timestamp(const json &value) {
  const auto text = value.get<std::string>();
  static const std::regex pattern(
      R"((\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(Z|[+-]\d{2}:\d{2}))");
  std::smatch parts;
  require(std::regex_match(text, parts, pattern),
          "invalid Docker counter timestamp");
  const auto number = [&](int i) { return std::stoi(parts[i].str()); };
  const std::chrono::year_month_day day{std::chrono::year(number(1)),
                                        std::chrono::month(number(2)),
                                        std::chrono::day(number(3))};
  require(number(1) > 0 && day.ok() && number(4) < 24 && number(5) < 60 &&
              number(6) < 60,
          "invalid Docker counter date");
  auto fraction = parts[7].str().substr(0, 6);
  fraction.append(6 - fraction.size(), '0');
  std::int64_t seconds = std::chrono::duration_cast<std::chrono::seconds>(
                             std::chrono::sys_days(day).time_since_epoch())
                             .count() +
                         number(4) * 3600 + number(5) * 60 + number(6);
  const auto zone = parts[8].str();
  if (zone != "Z") {
    const auto hour = std::stoi(zone.substr(1, 2)),
               minute = std::stoi(zone.substr(4, 2));
    require(hour < 24 && minute < 60, "invalid timestamp offset");
    seconds += (zone[0] == '+' ? -1 : 1) * (hour * 3600 + minute * 60);
  }
  return static_cast<double>(seconds * 1000000 + std::stoll(fraction)) /
         1000000;
}
struct Actor {
  json value, last;
  std::uint64_t memory = 0, samples = 0;
  double first = 0, stamp = 0;
};
json counters(const json &c) {
  json values{{"cpu_core_s", count(c.value("cpu_stats", json::object())
                                       .value("cpu_usage", json::object())
                                       .value("total_usage", json(0))) /
                                 1e9},
              {"network_rx_bytes", 0},
              {"network_tx_bytes", 0}};
  for (const auto *direction : {"rx", "tx"}) {
    std::uint64_t total = 0;
    const auto networks = c.value("networks", json());
    if (!networks.is_null())
      for (const auto &network : networks)
        add(total, count(network.at(std::string(direction) + "_bytes")));
    values[std::string("network_") + direction + "_bytes"] = total;
  }
  for (const auto &[metric, unit] :
       std::array<std::pair<const char *, const char *>, 2>{
           {{"io_service_bytes_recursive", "bytes"},
            {"io_serviced_recursive", "ios"}}}) {
    const auto rows =
        c.value("blkio_stats", json::object()).value(metric, json());
    if (rows.is_null())
      continue;
    for (const auto &row : rows) {
      auto op = row.at("op").get<std::string>();
      std::transform(op.begin(), op.end(), op.begin(), [](unsigned char c) {
        return static_cast<char>(std::tolower(c));
      });
      const auto key = "disk_" + op + "_" + unit;
      auto total = count(values.value(key, json(0)));
      add(total, count(row.at("value")));
      values[key] = total;
    }
  }
  return values;
}
} // namespace
json resources(const std::filesystem::path &root,
               const std::filesystem::path &path) {
  const auto file =
      detail::owned(path.is_absolute() ? path : root / path, root / "results");
  const auto initial_sha = detail::digest(file, root);
  std::ifstream input(file);
  detail::require(static_cast<bool>(input), "cannot read resource window");
  std::map<std::string, std::size_t> ids;
  std::vector<Actor> actors;
  json environment;
  std::uint64_t peak = 0;
  std::uint64_t discarded = 0;
  for (std::string line; detail::read_line(input, line);) {
    const auto row = json::parse(line);
    if (row.at("type") == "environment") {
      detail::require(environment.is_null(), "duplicate resource environment");
      environment = row;
      continue;
    }
    detail::require(!environment.is_null() && row.at("type") == "resources",
                    "expected resource samples after the environment");
    std::uint64_t aggregate = 0;
    for (const auto &actor : row.at("actors")) {
      if (!actor.contains("counters"))
        continue;
      const auto id = actor.at("id").get<std::string>();
      const auto &c = actor.at("counters");
      if (c.at("read") == "0001-01-01T00:00:00Z") {
        ++discarded;
        continue;
      }
      const auto stamp = timestamp(c.at("read"));
      if (const auto previous = ids.find(id);
          previous != ids.end() && stamp <= actors.at(previous->second).stamp) {
        ++discarded;
        continue;
      }
      if (!ids.contains(id)) {
        ids[id] = actors.size();
        actors.push_back({json{{"name", actor.at("names").at(0)},
                               {"samples", 0},
                               {"peak_memory_bytes", 0}},
                          json(), 0, 0, 0, 0});
      }
      auto &record = actors.at(ids.at(id));
      const auto memory = detail::count(
          c.value("memory_stats", json::object()).value("usage", json(0)));
      detail::add(aggregate, memory);
      detail::add(record.memory, memory);
      ++record.samples;
      record.value["samples"] = record.samples;
      record.value["peak_memory_bytes"] =
          std::max(detail::count(record.value["peak_memory_bytes"]), memory);
      const auto values = counters(c);
      if (record.last.is_null())
        record.first = stamp;
      else {
        if (!record.value.contains("counter_deltas"))
          record.value["counter_deltas"] = json::object();
        auto &totals = record.value["counter_deltas"];
        for (const auto &[key, value] : values.items()) {
          if (!record.last.contains(key))
            continue;
          if (key == "cpu_core_s") {
            auto delta =
                value.get<double>() - record.last.at(key).get<double>();
            if (delta < 0) {
              record.value["counter_resets"] =
                  record.value.value("counter_resets", std::uint64_t(0)) + 1;
              delta = value.get<double>();
            }
            totals[key] = totals.value(key, 0.0) + delta;
          } else {
            const auto current = detail::count(value),
                       before = detail::count(record.last.at(key));
            if (current < before)
              record.value["counter_resets"] =
                  record.value.value("counter_resets", std::uint64_t(0)) + 1;
            auto total = detail::count(totals.value(key, json(0)));
            detail::add(total, current < before ? current : current - before);
            totals[key] = total;
          }
        }
        if (values.at("cpu_core_s").get<double>() >=
            record.last.at("cpu_core_s").get<double>()) {
          const auto utilization =
              100 *
              (values.at("cpu_core_s").get<double>() -
               record.last.at("cpu_core_s").get<double>()) /
              (stamp - record.stamp);
          record.value["cpu_utilization_pct_one_core_min"] =
              std::min(record.value.value("cpu_utilization_pct_one_core_min",
                                          utilization),
                       utilization);
          record.value["cpu_utilization_pct_one_core_max"] =
              std::max(record.value.value("cpu_utilization_pct_one_core_max",
                                          utilization),
                       utilization);
        }
      }
      record.last = values;
      record.stamp = stamp;
      if (actor.contains("configuration"))
        record.value["configuration"] = actor["configuration"];
    }
    peak = std::max(peak, aggregate);
  }
  detail::require(input.eof() && !input.bad(), "resource window read failed");
  detail::require(!environment.is_null(), "missing resource environment");
  json result = json::array();
  for (auto &actor : actors) {
    const auto duration = actor.stamp - actor.first;
    actor.value["observed_s"] = duration;
    actor.value["sampled_mean_memory_bytes"] =
        static_cast<double>(actor.memory) / actor.samples;
    if (!actor.value.contains("counter_deltas"))
      actor.value["counter_deltas"] = json::object();
    if (duration > 0)
      actor.value["cpu_utilization_pct_one_core_average"] =
          100 * actor.value["counter_deltas"].value("cpu_core_s", 0.0) /
          duration;
    result.push_back(actor.value);
  }
  detail::require(detail::digest(file, root) == initial_sha,
                  "resource window changed during reduction");
  json report = {
      {"evidence", path.generic_string()},
      {"environment", environment},
      {"sampled_aggregate_memory_peak_bytes", peak},
      {"actors", result},
      {"limits",
       json::parse(
           R"LIMITS(["Sample-window deltas exclude startup and exit outside observation. Decreasing counters are treated as restarts and the new counter is accumulated; reset intervals have no CPU utilization estimate.", "Short-lived actors may be missed; use native pre-exit cgroup counters as well.", "CPU utilization is interval-average percent of one core; short spikes may be missed.", "Docker disk bytes are not device I/O latency; absent counters are unavailable, not zero."])LIMITS")}};
  if (discarded)
    report["rejected_stale_samples"] = discarded;
  return report;
}
} // namespace recovery_report
