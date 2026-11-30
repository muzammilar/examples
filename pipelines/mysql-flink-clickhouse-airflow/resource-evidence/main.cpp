#include <algorithm>
#include <charconv>
#include <chrono>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <limits>
#include <map>
#include <nlohmann/json.hpp>
#include <optional>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace {
namespace fs = std::filesystem;
using nlohmann::json;
using Bytes = std::uint64_t;
using Counters = std::map<std::string, Bytes>;

void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}

Bytes counter(const json &value) {
  require(value.is_number_unsigned(), "expected an unsigned Docker counter");
  return value.get<Bytes>();
}

void add(Bytes &total, Bytes increment) {
  require(increment <= std::numeric_limits<Bytes>::max() - total,
          "Docker counter sum overflow");
  total += increment;
}

const json &member(const json &object, const char *key) {
  static const json missing;
  require(object.is_object(), "expected a Docker counter object");
  const auto found = object.find(key);
  return found == object.end() ? missing : *found;
}

const json &group(const json &object, const char *key) {
  static const auto empty = json::object();
  require(object.is_object(), "expected a Docker counter object");
  const auto found = object.find(key);
  if (found == object.end())
    return empty;
  require(found->is_object(), "expected a Docker counter group");
  return *found;
}

Bytes zero_if_missing(const json &object, const char *key) {
  const auto found = object.find(key);
  return found == object.end() ? 0 : counter(*found);
}

unsigned digits(std::string_view text) {
  unsigned value = 0;
  const auto [end, code] =
      std::from_chars(text.data(), text.data() + text.size(), value);
  require(code == std::errc{} && end == text.data() + text.size(),
          "invalid Docker UTC timestamp");
  return value;
}

double timestamp(std::string_view text) {
  using namespace std::chrono;
  require(text.size() >= 20 && text.size() <= 30 && text[4] == '-' &&
              text[7] == '-' && text[10] == 'T' && text[13] == ':' &&
              text[16] == ':' && text.back() == 'Z',
          "expected a Docker RFC3339 UTC timestamp");
  const auto yr = digits(text.substr(0, 4));
  const auto date = year(static_cast<int>(yr)) / digits(text.substr(5, 2)) /
                    digits(text.substr(8, 2));
  const auto hour = digits(text.substr(11, 2));
  const auto minute = digits(text.substr(14, 2));
  const auto second = digits(text.substr(17, 2));
  require(yr > 0 && date.ok() && hour < 24 && minute < 60 && second < 60,
          "invalid Docker UTC timestamp");
  unsigned fraction = 0;
  if (text.size() > 20) {
    require(text.size() >= 22 && text[19] == '.',
            "invalid Docker UTC timestamp fraction");
    const auto subsecond = text.substr(20, text.size() - 21);
    // The original Python calculation used datetime's microsecond precision.
    for (std::size_t i = 0; i < subsecond.size(); ++i) {
      const auto digit = subsecond[i];
      require(digit >= '0' && digit <= '9', "invalid UTC timestamp fraction");
      if (i < 6)
        fraction = fraction * 10 + static_cast<unsigned>(digit - '0');
    }
    for (auto i = subsecond.size(); i < 6; ++i)
      fraction *= 10;
  }
  const auto micros = duration_cast<microseconds>(
                          sys_days(date).time_since_epoch() + hours(hour) +
                          minutes(minute) + seconds(second)) +
                      microseconds(fraction);
  return static_cast<double>(micros.count()) / 1e6;
}

struct Sample {
  double stamp;
  double cpu_core_s;
  Counters others;

  json values() const {
    json result = others;
    result["cpu_core_s"] = cpu_core_s;
    return result;
  }
};

Sample sample(const json &raw) {
  const auto cpu = zero_if_missing(group(group(raw, "cpu_stats"), "cpu_usage"),
                                   "total_usage");
  Sample sample{timestamp(raw.at("read").get<std::string>()),
                static_cast<double>(cpu) / 1e9,
                {}};
  const auto &networks = member(raw, "networks");
  require(networks.is_null() || networks.is_object(),
          "expected Docker network interfaces");
  for (const auto *direction : {"rx", "tx"}) {
    std::string bytes = std::string(direction) + "_bytes";
    auto &total = sample.others["network_" + bytes];
    for (const auto &interface : networks)
      add(total, counter(interface.at(bytes)));
  }
  const auto &block = group(raw, "blkio_stats");
  for (const auto &[metric, unit] :
       {std::pair{"io_service_bytes_recursive", "bytes"},
        std::pair{"io_serviced_recursive", "ios"}}) {
    const auto &values = member(block, metric);
    require(values.is_null() || values.is_array(),
            "expected a Docker I/O list");
    for (const auto &value : values) {
      auto op = value.at("op").get<std::string>();
      std::ranges::transform(op, op.begin(), [](char ch) {
        return ch >= 'A' && ch <= 'Z' ? static_cast<char>(ch - 'A' + 'a') : ch;
      });
      add(sample.others["disk_" + op + "_" + unit], counter(value.at("value")));
    }
  }
  return sample;
}

struct Actor {
  explicit Actor(std::string role) : name(std::move(role)) {}

  void observe(const json &entry, const json &raw, Bytes memory) {
    if (const auto config = entry.find("configuration"); config != entry.end())
      configuration = *config;
    ++samples;
    add(memory_sum, memory);
    peak_memory = std::max(peak_memory, memory);

    auto current = sample(raw);
    if (last) {
      if (current.cpu_core_s < last->cpu_core_s) {
        ++resets;
        cpu_delta += current.cpu_core_s;
      } else {
        const auto delta = current.cpu_core_s - last->cpu_core_s;
        cpu_delta += delta;
        if (current.stamp > last->stamp) {
          const auto use = 100 * delta / (current.stamp - last->stamp);
          cpu_min = std::min(cpu_min.value_or(use), use);
          cpu_max = std::max(cpu_max.value_or(use), use);
        }
      }
      for (const auto &[name, value] : current.others) {
        const auto previous = last->others.find(name);
        if (previous == last->others.end())
          continue;
        if (value < previous->second) {
          ++resets;
          add(deltas[name], value);
        } else {
          add(deltas[name], value - previous->second);
        }
      }
    } else {
      first_stamp = current.stamp;
    }
    last = std::move(current);
  }

  json summary() const {
    json totals = deltas;
    if (samples > 1)
      totals["cpu_core_s"] = cpu_delta;
    const auto observed = last->stamp - first_stamp;
    json result{{"name", name},
                {"samples", samples},
                {"observed_s", observed},
                {"peak_memory_bytes", peak_memory},
                {"sampled_mean_memory_bytes", static_cast<double>(memory_sum) /
                                                  static_cast<double>(samples)},
                {"container_lifetime_counters_at_last_sample", last->values()},
                {"counter_deltas", totals}};
    if (configuration)
      result["configuration"] = *configuration;
    if (resets)
      result["counter_resets"] = resets;
    if (cpu_min) {
      result["cpu_utilization_pct_one_core_min"] = *cpu_min;
      result["cpu_utilization_pct_one_core_max"] = *cpu_max;
    }
    if (observed > 0)
      result["cpu_utilization_pct_one_core_average"] =
          100 * cpu_delta / observed;
    return result;
  }

  std::string name;
  std::optional<json> configuration;
  std::size_t samples = 0;
  std::size_t resets = 0;
  Bytes peak_memory = 0;
  Bytes memory_sum = 0;
  double first_stamp = 0;
  std::optional<Sample> last;
  double cpu_delta = 0;
  std::optional<double> cpu_min;
  std::optional<double> cpu_max;
  Counters deltas;
};

std::ifstream open_stream(const fs::path &path) {
  const auto absolute = fs::absolute(path);
  require(absolute == absolute.lexically_normal(),
          "noncanonical resource path");
  for (auto part = absolute; part != part.root_path();
       part = part.parent_path())
    require(!fs::is_symlink(fs::symlink_status(part)),
            "linked resource stream");
  require(fs::is_regular_file(fs::symlink_status(absolute)),
          "missing or non-regular resource stream");
  std::ifstream stream(absolute, std::ios::binary);
  require(bool(stream), "cannot open resource stream");
  return stream;
}

json summarize(const fs::path &path) {
  auto input = open_stream(path);
  std::map<std::string, std::size_t> positions;
  std::vector<Actor> actors;
  Bytes total_memory = 0;
  Bytes peak_total_memory = 0;
  std::size_t snapshots = 0;
  std::optional<json> environment;
  for (std::string line; std::getline(input, line);) {
    require(!input.eof(), "unterminated resource observation");
    require(line.find('\0') == line.npos, "NUL in resource stream");
    const auto row = json::parse(line);
    if (!environment) {
      require(row.at("type") == "environment", "missing resource environment");
      environment = row;
      continue;
    }
    require(row.at("type") == "resources", "unexpected resource record");
    const auto &entries = row.at("actors");
    require(entries.is_array(), "expected resource actor list");
    std::set<std::string> observed;
    Bytes snapshot_memory = 0;
    for (const auto &entry : entries) {
      const auto id = entry.at("id").get<std::string>();
      require(observed.insert(id).second,
              "duplicate actor in resource snapshot");
      const auto raw = entry.find("counters");
      if (raw == entry.end())
        continue;
      const auto memory = zero_if_missing(group(*raw, "memory_stats"), "usage");
      add(snapshot_memory, memory);
      const auto [position, inserted] =
          positions.try_emplace(id, actors.size());
      if (inserted)
        actors.emplace_back(entry.at("names").at(0).get<std::string>());
      actors[position->second].observe(entry, *raw, memory);
    }
    ++snapshots;
    add(total_memory, snapshot_memory);
    peak_total_memory = std::max(peak_total_memory, snapshot_memory);
  }
  require(input.eof() && !input.bad(), "cannot read complete resource stream");
  require(environment.has_value(), "missing resource environment");
  auto records = json::array();
  for (const auto &actor : actors)
    records.push_back(actor.summary());
  const auto memory_mean = snapshots ? json(static_cast<double>(total_memory) /
                                            static_cast<double>(snapshots))
                                     : json(nullptr);
  return {
      {"evidence", path.string()},
      {"environment", *environment},
      {"sampled_aggregate_memory_peak_bytes", peak_total_memory},
      {"sampled_aggregate_memory_mean_bytes", memory_mean},
      {"actors", records},
      {"limits",
       {"Sample-window deltas exclude startup and exit outside observation. "
        "Decreasing counters are treated as restarts and the new counter is "
        "accumulated; reset intervals have no CPU utilization estimate.",
        "Short-lived actors may be missed; use native pre-exit cgroup counters "
        "as well.",
        "CPU utilization is interval-average percent of one core; short spikes "
        "may be missed.",
        "Docker disk bytes are not device I/O latency; absent counters are "
        "unavailable, not zero."}}};
}
} // namespace

int main(int argc, char **argv) {
  try {
    require(argc == 2, "usage: cdc-resource-evidence RESOURCE.jsonl");
    if (std::string_view(argv[1]) == "--source-sha256")
      std::cout << CDC_RESOURCE_SOURCE_SHA256 << '\n';
    else
      std::cout << summarize(argv[1]).dump(2) << '\n';
    std::cout.flush();
    return std::cout ? 0 : 1;
  } catch (const std::exception &error) {
    std::cerr << "cdc-resource-evidence: " << error.what() << '\n';
    return 2;
  }
}
