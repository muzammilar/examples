#include "report.hpp"
#include <algorithm>
#include <array>
#include <boost/multiprecision/cpp_int.hpp>
#include <cstdint>
#include <map>
#include <nlohmann/json.hpp>
#include <optional>
#include <stdexcept>
#include <string>
#include <vector>
namespace recovery {
std::string_view resource_source_sha256() noexcept {
  return RECOVERY_REPORT_SOURCE_SHA256;
}
namespace {
using nlohmann::json;
using Count = std::uint64_t;
constexpr std::array<const char *, 3> cpu_keys{"usage_usec", "user_usec",
                                               "system_usec"};
constexpr std::array<const char *, 4> io_keys{"rbytes", "wbytes", "rios",
                                              "wios"};
constexpr std::array<const char *, 3> memory_keys{"anon", "file", "kernel"};
constexpr auto scope =
    "Native cgroup CPU across all threads including probes; sampled charged "
    "memory and per-generation lifetime peak. Intervals use native "
    "/proc/uptime with centisecond resolution; full probe brackets retain "
    "uncertainty. Approximate du allocated bytes, not open-deleted or unique "
    "physical storage. Workload /results binds share one witness directory: do "
    "not sum them. Device I/O is Docker-VM accounting, not physical SSD "
    "latency/queue depth; do not sum stacked devices. Missing devices/counters "
    "are unavailable, not zero. CPU and byte/IOPS deltas exclude restart "
    "bridges and unobserved initial/final edges. Raw samples retain network "
    "counters and timing uncertainty.";
void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
Count counter(const json &value) {
  if (value.is_number_unsigned())
    return value.get<Count>();
  require(value.is_number_integer() && value.get<std::int64_t>() >= 0,
          "Expected nonnegative integral native resource counter");
  return static_cast<Count>(value.get<std::int64_t>());
}
void add(Count &total, Count amount) {
  require(amount <= UINT64_MAX - total, "Resource counter total overflow");
  total += amount;
}
json range(const std::vector<Count> &values) {
  if (values.empty())
    return nullptr;
  boost::multiprecision::cpp_int total = 0;
  for (const auto value : values)
    total += value;
  const boost::multiprecision::cpp_int count = values.size();
  json mean;
  // Python statistics.mean retains integral means and rounds an exact rational
  // once for non-integral means. Integer accumulation must not round large
  // gauges.
  if (total % count == 0)
    mean = (total / count).convert_to<Count>();
  else {
    boost::multiprecision::cpp_rational fraction(total);
    fraction /= count;
    mean = fraction.convert_to<double>();
  }
  const auto [minimum, maximum] =
      std::minmax_element(values.begin(), values.end());
  return json::array({*minimum, mean, *maximum});
}
struct Sample {
  std::string id;
  Count uptime, pid, memory, peak;
  std::array<Count, 3> cpu;
  std::map<std::string, std::array<Count, 4>> io;
  std::optional<Count> disk;
  std::optional<std::map<std::string, Count>> memory_stat;
  explicit Sample(const json &row)
      : id(row.at("container_id").get<std::string>()) {
    const auto &c = row.at("counters");
    uptime = counter(c.at("native_uptime_start_ns"));
    pid = counter(c.at("pid1_start_ticks"));
    memory = counter(c.at("charged_memory_bytes"));
    peak = counter(c.at("lifetime_peak_memory_bytes"));
    for (std::size_t i = 0; i < cpu_keys.size(); ++i)
      cpu[i] = counter(c.at("cpu").at(cpu_keys[i]));
    require(c.at("io").is_object(), "Expected native per-device I/O object");
    for (const auto &[device, value] : c.at("io").items()) {
      require(value.is_object() && value.size() == io_keys.size(),
              "Incomplete native per-device I/O counters");
      std::array<Count, 4> counters{};
      for (std::size_t i = 0; i < io_keys.size(); ++i)
        counters[i] = counter(value.at(io_keys[i]));
      io.emplace(device, counters);
    }
    if (!c.at("allocated_disk_bytes").is_null())
      disk = counter(c.at("allocated_disk_bytes"));
    if (c.contains("memory_stat")) {
      const auto &stats = c.at("memory_stat");
      require(stats.is_object(), "Expected native memory.stat object");
      memory_stat.emplace();
      for (const auto key : memory_keys)
        if (stats.contains(key))
          memory_stat->emplace(key, counter(stats.at(key)));
    }
  }
};
struct Device {
  double elapsed = 0;
  std::array<Count, 4> counters{};
};
struct Role {
  std::size_t unavailable = 0;
  std::vector<Sample> samples;
  json summary() const {
    double elapsed = 0;
    std::array<double, 3> cpu{};
    Count gaps = 0;
    std::map<std::string, Device> devices;
    for (std::size_t i = 1; i < samples.size(); ++i) {
      const auto &left = samples[i - 1], &right = samples[i];
      if (left.id != right.id || left.pid != right.pid ||
          right.uptime <= left.uptime) {
        ++gaps;
        continue;
      }
      std::array<Count, 3> delta{};
      bool reset = false;
      for (std::size_t key = 0; key < cpu_keys.size(); ++key) {
        if (right.cpu[key] < left.cpu[key]) {
          reset = true;
          break;
        }
        delta[key] = right.cpu[key] - left.cpu[key];
      }
      if (reset) {
        ++gaps;
        continue;
      }
      const double seconds =
          static_cast<double>(right.uptime - left.uptime) / 1e9;
      elapsed += seconds;
      for (std::size_t key = 0; key < cpu_keys.size(); ++key)
        cpu[key] += static_cast<double>(delta[key]) / 1e6;
      for (const auto &[device, before] : left.io) {
        const auto found = right.io.find(device);
        if (found == right.io.end())
          continue;
        std::array<Count, 4> difference{};
        bool device_reset = false;
        for (std::size_t key = 0; key < io_keys.size(); ++key) {
          if (found->second[key] < before[key]) {
            device_reset = true;
            break;
          }
          difference[key] = found->second[key] - before[key];
        }
        if (device_reset) {
          ++gaps;
          continue;
        }
        auto &total = devices[device];
        total.elapsed += seconds;
        for (std::size_t key = 0; key < io_keys.size(); ++key)
          add(total.counters[key], difference[key]);
      }
    }
    json native_io = nullptr;
    if (!devices.empty()) {
      native_io = json::object();
      for (const auto &[device, total] : devices) {
        json value{{"observed_seconds", total.elapsed}};
        for (std::size_t key = 0; key < io_keys.size(); ++key) {
          value[io_keys[key]] = total.counters[key];
          value[std::string(io_keys[key]) + "_per_second"] =
              static_cast<double>(total.counters[key]) / total.elapsed;
        }
        native_io[device] = value;
      }
    }
    std::vector<Count> memory, disks;
    std::optional<Count> peak;
    std::map<std::string, std::vector<Count>> memory_stat;
    std::size_t memory_samples = 0;
    for (const auto &sample : samples) {
      memory.push_back(sample.memory);
      peak = peak ? std::max(*peak, sample.peak) : sample.peak;
      if (sample.disk)
        disks.push_back(*sample.disk);
      if (sample.memory_stat) {
        ++memory_samples;
        for (const auto &[key, value] : *sample.memory_stat)
          memory_stat[key].push_back(value);
      }
    }
    json disk_range = nullptr;
    if (!disks.empty())
      disk_range = json::array({disks.front(),
                                *std::max_element(disks.begin(), disks.end()),
                                disks.back()});
    json result{
        {"samples", samples.size()},
        {"unavailable_samples", unavailable},
        {"observed_seconds", elapsed},
        {"cpu_core_seconds",
         elapsed ? json{{"total", cpu[0]}, {"user", cpu[1]}, {"system", cpu[2]}}
                 : json(nullptr)},
        {"cpu_percent_one_core_100",
         elapsed ? json(cpu[0] / elapsed * 100) : json(nullptr)},
        {"charged_memory_bytes_min_mean_max", range(memory)},
        {"lifetime_peak_memory_bytes", peak ? json(*peak) : json(nullptr)},
        {"allocated_disk_bytes_first_peak_last", disk_range},
        {"native_block_io", native_io},
        {"identity_or_counter_gaps", gaps},
        {"scope", scope}};
    if (memory_samples) {
      json ranges = json::object();
      for (const auto key : memory_keys)
        ranges[key] = range(memory_stat[key]);
      result["memory_stat_bytes_min_mean_max"] = ranges;
      result["memory_stat_samples"] = memory_samples;
      result["memory_stat_scope"] =
          "Sampled native cgroup byte gauges, not Go heap or process RSS. File "
          "includes charged file cache; kernel includes its subcategories. "
          "Counters are read nonatomically; do not infer an exact partition of "
          "memory.current.";
    }
    return result;
  }
};
} // namespace
nlohmann::json summarize_resources(const nlohmann::json &records) {
  require(records.is_array(), "Expected native resource record array");
  std::map<std::string, Role> roles;
  for (const auto &record : records) {
    const auto name = record.at("role").get<std::string>();
    auto &role = roles[name];
    require(record.at("available").is_boolean(),
            "Expected boolean resource availability");
    if (record.at("available").get<bool>())
      role.samples.emplace_back(record);
    else
      ++role.unavailable;
  }
  json result = json::object();
  for (const auto &[name, role] : roles)
    result[name] = role.summary();
  return result;
}
} // namespace recovery
