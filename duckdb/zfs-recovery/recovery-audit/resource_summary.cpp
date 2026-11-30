#include "history.hpp"
#include <algorithm>
#include <array>
#include <boost/multiprecision/cpp_int.hpp>
#include <charconv>
#include <cmath>
#include <cstdint>
#include <limits>
#include <map>
#include <optional>
#include <sstream>
#include <stdexcept>
#include <string_view>
namespace ducklab {
std::string_view resource_source_sha256() noexcept {
  return DUCKLAB_SOURCE_DIGEST;
}
namespace {
using Count = std::uint64_t;
using boost::multiprecision::cpp_int;
void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
Count counter(const json &value) {
  require(value.is_number_unsigned() ||
              (value.is_number_integer() && value.get<std::int64_t>() >= 0),
          "expected nonnegative integral resource counter");
  return value.get<Count>();
}
Count counter(std::string_view value) {
  const auto begin = value.find_first_not_of(" \t\r\n"),
             end = value.find_last_not_of(" \t\r\n");
  require(begin != value.npos, "empty native resource counter");
  value = value.substr(begin, end - begin + 1);
  Count number{};
  const auto parsed =
      std::from_chars(value.data(), value.data() + value.size(), number);
  require(parsed.ec == std::errc{} && parsed.ptr == value.data() + value.size(),
          "invalid native resource counter");
  return number;
}
Count native_counter(const json &value) {
  return value.is_string()
             ? counter(std::string_view(value.get_ref<const std::string &>()))
             : counter(value);
}

void add(Count &total, Count value) {
  require(value <= UINT64_MAX - total, "resource counter total overflow");
  total += value;
}
struct Sum {
  double high = 0, low = 0;
  void add(double value) {
    const auto next = high + value;
    low += std::abs(high) >= std::abs(value) ? (high - next) + value
                                             : (value - next) + high;
    high = next;
  }
  double value() const { return high + low; }
};
using Counters = std::map<std::string, Count>;
Counters fields(const std::string &text) {
  Counters output;
  std::istringstream lines(text);
  for (std::string line; std::getline(lines, line);) {
    std::istringstream row(line);
    std::string key, value, extra;
    require(bool(row >> key >> value) && !(row >> extra),
            "invalid cpu.stat line");
    output[key] = counter(std::string_view(value));
  }
  return output;
}
std::map<std::string, Counters> devices(const std::string &text) {
  std::map<std::string, Counters> output;
  std::istringstream lines(text);
  for (std::string line; std::getline(lines, line);) {
    std::istringstream row(line);
    std::string device, field;
    require(bool(row >> device), "invalid io.stat line");
    Counters values;
    while (row >> field) {
      const auto separator = field.find('=');
      require(separator != field.npos, "invalid io.stat field");
      values[field.substr(0, separator)] =
          counter(std::string_view(field).substr(separator + 1));
    }
    if (values.empty())
      for (const auto key : {"rbytes", "wbytes", "rios", "wios"})
        values[key] = 0;
    output[device] = std::move(values);
  }
  return output;
}
struct Sample {
  Count ns, cpu, user, system, memory, peak, logical = 0, allocated = 0;
  std::map<std::string, Counters> io;
  json generation;
  explicit Sample(const json &value) {
    const auto cpu_fields = fields(value.at("cpu.stat").get<std::string>());
    ns = counter(value.at("monotonic_ns"));
    generation = value.at("process_started_ticks");
    require(generation.is_string() || generation.is_number_integer(),
            "expected process generation string or integer");
    if (!generation.is_string())
      counter(generation);
    cpu = cpu_fields.at("usage_usec");
    user = cpu_fields.at("user_usec");
    system = cpu_fields.at("system_usec");
    memory = native_counter(value.at("memory.current"));
    peak = native_counter(value.at("memory.peak"));
    io = devices(value.at("io.stat").get<std::string>());
    const auto &storage = value.at("storage");
    require(storage.is_object(), "expected VM storage object");
    for (const auto &[name, file] : storage.items()) {
      (void)name;
      add(logical, counter(file.at("logical_bytes")));
      add(allocated, counter(file.at("allocated_bytes")));
    }
  }
};
struct Role {
  std::size_t samples = 0, unavailable = 0, intervals = 0, resets = 0,
              valid = 0;
  std::optional<Sample> previous;
  Sum cpu, user, system, elapsed;
  std::optional<double> cpu_peak;
  cpp_int memory_sum = 0;
  std::optional<Count> memory_peak, native_peak, logical_peak, allocated_peak;
  struct IO {
    Count delta = 0;
    double seconds = 0;
  };
  std::map<std::string, IO> io;
  void sample(const json &value) {
    ++samples;
    require(value.is_object(), "expected native resource sample object");
    if (value.contains("unavailable")) {
      ++unavailable;
      return;
    }
    const Sample current(value);
    ++valid;
    memory_sum += current.memory;
    const auto maximum = [](std::optional<Count> &peak, Count value) {
      peak = peak ? std::max(*peak, value) : value;
    };
    maximum(memory_peak, current.memory);
    maximum(native_peak, current.peak);
    maximum(logical_peak, current.logical);
    maximum(allocated_peak, current.allocated);
    if (previous) {
      if (current.cpu < previous->cpu ||
          current.generation != previous->generation)
        ++resets;
      else if (current.ns > previous->ns) {
        const double seconds =
            static_cast<double>(current.ns - previous->ns) / 1e9;
        const double used =
            static_cast<double>(current.cpu - previous->cpu) / 1e6;
        cpu.add(used);
        elapsed.add(seconds);
        ++intervals;
        const cpp_int user_delta = cpp_int(current.user) - previous->user,
                      system_delta = cpp_int(current.system) - previous->system;
        user.add(user_delta.convert_to<double>() / 1e6);
        system.add(system_delta.convert_to<double>() / 1e6);
        const auto percent = used / seconds * 100;
        cpu_peak = cpu_peak ? std::max(*cpu_peak, percent) : percent;
        for (const auto &[device, counters] : current.io) {
          const auto before = previous->io.find(device);
          if (before == previous->io.end())
            continue;
          for (const auto &[field, count] : counters) {
            const auto old = before->second.find(field);
            const auto initial =
                old == before->second.end() ? count : old->second;
            if (count < initial)
              continue;
            auto &total = io[device + ":" + field];
            add(total.delta, count - initial);
            total.seconds += seconds;
          }
        }
      }
    }
    previous = current;
  }
  json summary() const {
    json block = nullptr;
    if (!io.empty()) {
      block = json::object();
      for (const auto &[key, value] : io)
        block[key] = {
            {"observed_delta", value.delta},
            {"observed_seconds", value.seconds},
            {"per_second", static_cast<double>(value.delta) / value.seconds}};
    }
    json memory_mean = nullptr;
    if (valid) {
      boost::multiprecision::cpp_rational mean(memory_sum);
      mean /= valid;
      memory_mean = mean.convert_to<double>();
    }
    return {
        {"samples", samples},
        {"unavailable_samples", unavailable},
        {"observed_cpu_core_seconds", intervals ? json(cpu.value()) : json()},
        {"observed_user_cpu_core_seconds",
         intervals ? json(user.value()) : json()},
        {"observed_system_cpu_core_seconds",
         intervals ? json(system.value()) : json()},
        {"observed_cpu_percent_one_core_100",
         intervals ? json(cpu.value() / elapsed.value() * 100) : json()},
        {"peak_sampled_cpu_percent_one_core_100",
         cpu_peak ? json(*cpu_peak) : json()},
        {"counter_resets_excluded", resets},
        {"memory_mean_bytes", memory_mean},
        {"memory_sampled_max_bytes", memory_peak ? json(*memory_peak) : json()},
        {"native_memory_peak_bytes", native_peak ? json(*native_peak) : json()},
        {"block_io_by_device_counter", block},
        {"storage_peak_logical_bytes",
         logical_peak ? json(*logical_peak) : json()},
        {"storage_peak_allocated_bytes",
         allocated_peak ? json(*allocated_peak) : json()}};
  }
};
} // namespace
json resource_summary(const json &records) {
  require(records.is_array(), "expected resource sample array");
  std::map<std::string, Role> roles{
      {"primary", {}}, {"standby", {}}, {"controller", {}}};
  for (const auto &record : records) {
    const auto &role = record.at("role");
    if (!role.is_string())
      continue;
    const auto found = roles.find(role.get_ref<const std::string &>());
    if (found != roles.end())
      found->second.sample(record.at("sample"));
  }
  json result = json::object();
  for (const auto &[role, values] : roles)
    result[role] = values.summary();
  result["scope"] =
      "Native Docker cgroup counters including QEMU/guest work and charged "
      "file cache. Approximately1s plus sequential docker-exec overhead; "
      "actual sample timestamps retained. Reset/initial/final partial CPU/IO "
      "intervals excluded. Disk logical sparse capacity is different from "
      "allocated bytes. Per-device bytes/operation counters cannot be summed "
      "across stacked layers. Physical disk latency/queue depth unavailable. "
      "Network and per-phase raw samples retained. Functional co-tenancy is "
      "allowed; no capacity ranking.";
  return result;
}
} // namespace ducklab
