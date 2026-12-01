#include "evidence.hpp"
#include <algorithm>
#include <charconv>
#include <chrono>
#include <map>
#include <regex>
#include <set>
#include <sstream>
#include <vector>

namespace lake {
std::string_view resource_source_sha256() { return LAKE_REPORT_SOURCE_SHA256; }
namespace {
std::uint64_t decimal(const std::string &s) {
  std::uint64_t n{};
  auto [end, error] = std::from_chars(s.data(), s.data() + s.size(), n);
  require(!s.empty() && error == std::errc{} && end == s.data() + s.size(),
          "Invalid native counter text");
  return n;
}
std::vector<std::string> words(const std::string &line) {
  std::istringstream in(line);
  std::vector<std::string> result;
  for (std::string s; in >> s;)
    result.push_back(s);
  return result;
}
struct Sum {
  double high = 0, low = 0;
  void add(double value) {
    const auto next = high + value;
    low += std::abs(high) >= std::abs(value) ? (high - next) + value
                                             : (value - next) + high;
    high = next;
  }
  double value() const {
    const auto result = high + low;
    require(std::isfinite(result), "Nonfinite sampled sum");
    return result;
  }
};
} // namespace
Json counters(const std::string &text) {
  std::vector<std::pair<std::string, std::vector<std::string>>> blocks;
  std::map<std::string, std::size_t> names;
  std::optional<std::size_t> active;
  std::istringstream in(text);
  for (std::string line; std::getline(in, line);) {
    if (!line.empty() && line.back() == '\r')
      line.pop_back();
    if (line.starts_with("METRIC:")) {
      auto name = line.substr(7);
      auto [i, new_name] = names.try_emplace(name, blocks.size());
      if (new_name)
        blocks.push_back({name, {}});
      active = i->second;
    } else if (active && line.find_first_not_of(" \t\r") != line.npos)
      blocks[*active].second.push_back(line);
  }
  Json parsed = Json::object();
  for (const auto &[name, lines] : blocks) {
    if (name == "cpu.stat") {
      std::map<std::string, std::string> fields;
      for (const auto &line : lines) {
        auto parts = words(line);
        require(parts.size() == 2, "Malformed native cpu.stat");
        require(fields.emplace(parts[0], parts[1]).second,
                "Duplicate native CPU field");
      }
      require(fields.contains("usage_usec"), "Missing native CPU usage");
      parsed["cpu_us"] = decimal(fields.at("usage_usec"));
    } else if (name == "memory.current" || name == "memory.peak") {
      require(!lines.empty(), "Missing native memory gauge");
      parsed[name] = decimal(lines.front());
    } else if (name == "io.stat") {
      Json values = {{"rbytes", 0}, {"wbytes", 0}, {"rios", 0}, {"wios", 0}};
      std::set<std::string> devices;
      for (const auto &line : lines) {
        auto parts = words(line);
        require(!parts.empty() && devices.insert(parts.front()).second,
                "Duplicate native I/O device");
        std::set<std::string> fields;
        for (std::size_t i = 1; i < parts.size(); ++i) {
          const auto split = parts[i].find('=');
          require(split != parts[i].npos, "Malformed native I/O field");
          auto key = parts[i].substr(0, split);
          require(fields.insert(key).second, "Duplicate native I/O field");
          if (values.contains(key)) {
            auto value = count(values[key]);
            add(value, decimal(parts[i].substr(split + 1)));
            values[key] = value;
          }
        }
      }
      parsed.update(values);
    }
  }
  return parsed;
}
double memory_bytes(const std::string &text) {
  for (const auto &[unit, multiplier] :
       std::vector<std::pair<std::string, double>>{{"KiB", 1024},
                                                   {"MiB", 1024 * 1024},
                                                   {"GiB", 1024. * 1024 * 1024},
                                                   {"kB", 1000},
                                                   {"MB", 1000000},
                                                   {"GB", 1000000000},
                                                   {"B", 1}})
    if (text.ends_with(unit)) {
      const auto scalar = text.substr(0, text.size() - unit.size());
      std::size_t used = 0;
      const auto value = std::stod(scalar, &used) * multiplier;
      require(used == scalar.size() && std::isfinite(value) && value >= 0,
              "Invalid sampled memory");
      return value;
    }
  throw std::runtime_error("Unknown Docker memory unit");
}
std::int64_t microseconds(const std::string &text) {
  static const std::regex pattern(
      R"((\d{4})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(?:Z|\+00:00))");
  std::smatch m;
  require(std::regex_match(text, m, pattern),
          "Expected native UTC container timestamp");
  const auto year = std::stoi(m[1]), month = std::stoi(m[2]),
             day = std::stoi(m[3]), hour = std::stoi(m[4]),
             minute = std::stoi(m[5]), second = std::stoi(m[6]);
  const std::chrono::year_month_day date{
      std::chrono::year{year}, std::chrono::month{static_cast<unsigned>(month)},
      std::chrono::day{static_cast<unsigned>(day)}};
  require(year >= 1 && date.ok() && hour < 24 && minute < 60 && second < 60,
          "Invalid native container timestamp");
  auto fraction = m[7].str().substr(0, 6);
  fraction.append(6 - fraction.size(), '0');
  return std::chrono::duration_cast<std::chrono::seconds>(
             std::chrono::sys_days{date}.time_since_epoch())
                 .count() *
             1000000 +
         (hour * 3600LL + minute * 60 + second) * 1000000 +
         std::stoll(fraction);
}
Logs logs(Inputs &inputs, const fs::path &path, bool workload_records) {
  Logs result;
  for (const auto &entry : fs::directory_iterator(path))
    if (entry.path().extension() == ".log")
      inputs.lines(entry.path(), [&](const std::string &line, bool complete) {
        if (workload_records)
          static_cast<void>(Json(line).dump());
        const bool prefix = line.starts_with("ACTOR_COUNTERS ");
        const auto raw = prefix ? line.substr(15) : line;
        if (!raw.starts_with('{'))
          return;
        Json row;
        try {
          row = Json::parse(raw);
        } catch (const Json::parse_error &) {
          if (complete && !prefix && workload_records)
            throw;
          return;
        }
        if (complete && !prefix && workload_records) {
          if (row.contains("last_batch_ms"))
            result.producers.push_back(row["last_batch_ms"]);
          if (row.value("read", Json()) == "ok")
            result.reads.push_back(row.at("wall_ms"));
          if (row.contains("compaction"))
            result.compactions.push_back(row["compaction"]);
        }
        const auto data = row.value("actor_counters", prefix ? row : Json());
        if (truth(data)) {
          require(data.is_object(), "Malformed actor counters");
          std::string text;
          for (const auto &[key, value] : data.items())
            text += "METRIC:" + key + "\n" + value.get<std::string>() + "\n";
          result.actors.push_back({{"log", entry.path().filename().string()},
                                   {"counters", counters(text)}});
        }
      });
  return result;
}
Json resources(Inputs &inputs, const fs::path &path, const Json &status,
               const Logs &data) {
  auto before = inputs.get(path / "before-cgroups.json"),
       after = inputs.get(path / "after-cgroups.json");
  std::string scope = "phase end";
  if (after.empty() && inputs.exists(path / "pre-stop-cgroups.json")) {
    after = inputs.get(path / "pre-stop-cgroups.json");
    scope = "through pre-stop snapshot; shutdown tail unavailable";
  }
  require(before.is_object() && after.is_object(),
          "Malformed native resource roster");
  Json delta = Json::object(), resets = Json::array(), born = Json::array(),
       unavailable = Json::array(), stopped = Json::array();
  const auto started = count(status.at("started_ns"));
  for (const auto &[id, end] : after.items()) {
    const auto initial = before.find(id);
    const auto role = end.at("role");
    require(initial == before.end() || initial->at("role") == role,
            "Native container role changed");
    const auto us = microseconds(end.at("started").get<std::string>());
    // Convert the exact decimal microsecond ratio once. Casting a large integer
    // to double before division can double-round relative to
    // datetime.timestamp().
    const auto magnitude = static_cast<std::uint64_t>(us < 0 ? -us : us);
    auto fraction = std::to_string(magnitude % 1000000);
    fraction.insert(0, 6 - fraction.size(), '0');
    const auto seconds =
        std::stod((us < 0 ? "-" : "") + std::to_string(magnitude / 1000000) +
                  "." + fraction);
    const double ns = seconds * 1e9;
    Json a, b;
    if (initial == before.end() && ns >= 0 &&
        (ns >= 0x1p64 || static_cast<std::uint64_t>(ns) >= started)) {
      a = {{"cpu_us", 0},
           {"rbytes", 0},
           {"wbytes", 0},
           {"rios", 0},
           {"wios", 0}};
      b = counters(end.at("output").get<std::string>());
      born.push_back(role);
      if (truth(end.at("status"))) {
        unavailable.push_back(role);
        continue;
      }
    } else if (initial != before.end() &&
               initial->at("started") == end.at("started")) {
      a = counters(initial->at("output").get<std::string>());
      b = counters(end.at("output").get<std::string>());
      if (truth(initial->at("status")) || truth(end.at("status"))) {
        unavailable.push_back(role);
        continue;
      }
    } else {
      resets.push_back(role);
      continue;
    }
    for (const auto *key : {"cpu_us", "rbytes", "wbytes", "rios", "wios"})
      if (a.contains(key) && b.contains(key) &&
          count(b[key]) >= count(a[key])) {
        auto value = delta.contains(key) ? count(delta[key]) : 0;
        add(value, count(b[key]) - count(a[key]));
        delta[key] = value;
      }
  }
  for (const auto &[id, row] : before.items())
    if (!after.contains(id))
      stopped.push_back(row.at("role"));
  Json memory = Json::array(), cpu = Json::array();
  inputs.lines(path / "resources.jsonl", [&](const std::string &line, bool) {
    auto row = Json::parse(line);
    if (!row.contains("stats"))
      return;
    Sum bytes, cores;
    require(row["stats"].is_array(), "Invalid Docker resource sample");
    for (const auto &s : row["stats"]) {
      const auto raw = s.at("MemUsage").get<std::string>();
      bytes.add(memory_bytes(raw.substr(0, raw.find(" / "))));
      const auto percentage = s.at("CPUPerc").get<std::string>();
      const auto scalar =
          percentage.substr(0, percentage.find_last_not_of('%') + 1);
      std::size_t used = 0;
      auto value = std::stod(scalar, &used);
      require(used == scalar.size() && std::isfinite(value),
              "Invalid CPU sample");
      cores.add(value);
    }
    const auto rounded = std::nearbyint(bytes.value());
    require(rounded >= 0 && rounded < 0x1p63, "Sampled memory overflow");
    memory.push_back(static_cast<std::int64_t>(rounded));
    cpu.push_back(row["stats"].empty() ? Json(0) : Json(cores.value()));
  });
  auto maximum = [](const Json &samples) -> Json {
    if (samples.empty())
      return nullptr;
    Json max = samples.front();
    for (const auto &v : samples)
      if (number(v) > number(max))
        max = v;
    return max;
  };
  return {{"native_retained_role_deltas", delta},
          {"native_delta_scope", scope},
          {"restarted_roles_excluded_from_delta", resets},
          {"roles_stopped_before_final_counter", stopped},
          {"roles_created_within_phase_from_zero", born},
          {"roles_with_unavailable_native_counters", unavailable},
          {"actor_lifetime_counters", data.actors},
          {"sampled_aggregate_memory_peak_bytes", maximum(memory)},
          {"sampled_cpu_peak_percent_one_core_100", maximum(cpu)},
          {"sample_count", memory.size()},
          {"_memory_samples", memory},
          {"_cpu_samples", cpu},
          {"limitations",
           Json::array(
               {"Phase native deltas exclude restarted roles; newly created "
                "roles use their full within-phase counters. Actor lifetimes "
                "are separate.",
                "Docker memory samples use rounded display values and can miss "
                "short peaks; native actor memory.peak is separately retained.",
                "Stopped roles without a final counter are unavailable, not "
                "zero; shutdown work is not inferred.",
                "No physical device service-time measurement."})}};
}
} // namespace lake
