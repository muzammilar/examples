#include "report.hpp"
#include <algorithm>
#include <array>
#include <boost/multiprecision/cpp_int.hpp>
#include <cctype>
#include <charconv>
#include <cmath>
#include <cstdint>
#include <fstream>
#include <functional>
#include <limits>
#include <map>
#include <memory>
#include <optional>
#include <set>
#include <stdexcept>
#include <string>
#include <tuple>
#include <vector>
#include <zlib.h>
namespace orders {
namespace {
using nlohmann::json;
using Position = std::pair<std::int64_t, std::int64_t>;
void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
std::int64_t integer(const json &value) {
  require(value.is_number_integer(), "expected integer");
  if (value.is_number_unsigned())
    require(value.get<std::uint64_t>() <= static_cast<std::uint64_t>(INT64_MAX),
            "integer overflow");
  return value.get<std::int64_t>();
}
double number(const json &value) {
  require(value.is_number(), "expected number");
  const auto n = value.get<double>();
  require(std::isfinite(n), "nonfinite measurement");
  return n;
}
std::uint64_t cri_counter(const json &value) {
  if (value.is_string()) {
    const auto &text = value.get_ref<const std::string &>();
    std::uint64_t parsed{};
    const auto result =
        std::from_chars(text.data(), text.data() + text.size(), parsed);
    require(result.ec == std::errc{} && result.ptr == text.data() + text.size(),
            "invalid native CRI counter");
    return parsed;
  }
  require(value.is_number_unsigned() ||
              (value.is_number_integer() && value.get<std::int64_t>() >= 0),
          "invalid native CRI counter");
  return value.get<std::uint64_t>();
}
// Inflate gzip members explicitly: gzread's transparent/trailing-garbage mode
// would accept evidence that Python gzip rejects.
void events(const std::filesystem::path &path,
            const std::function<void(const json &)> &consume) {
  require(
      std::filesystem::is_regular_file(std::filesystem::symlink_status(path)),
      "journal is not a regular file");
  std::ifstream file(path, std::ios::binary);
  require(static_cast<bool>(file), "cannot open journal");
  if (file.peek() == std::char_traits<char>::eof()) {
    require(!file.bad(), "journal read failed");
    return; // gzip.open also permits an empty physical file.
  }
  z_stream stream{};
  require(inflateInit2(&stream, 31) == Z_OK, "cannot initialize gzip reader");
  struct End {
    z_stream &stream;
    ~End() { inflateEnd(&stream); }
  } end{stream};
  std::array<unsigned char, 65536> input{}, output{};
  std::string line;
  bool complete = false, member = false, input_done = false;
  for (;;) {
    if (!stream.avail_in && !input_done) {
      file.read(reinterpret_cast<char *>(input.data()), input.size());
      require(!file.bad(), "journal read failed");
      stream.avail_in = static_cast<uInt>(file.gcount());
      stream.next_in = input.data();
      if (!stream.avail_in)
        input_done = true;
    }
    if (input_done && !stream.avail_in && complete)
      break;
    if (complete) {
      // Python gzip accepts zero padding between/after complete members.
      while (stream.avail_in && *stream.next_in == 0) {
        ++stream.next_in;
        --stream.avail_in;
      }
      if (!stream.avail_in)
        continue;
      require(inflateReset2(&stream, 31) == Z_OK, "cannot reset gzip reader");
      complete = false;
    }
    stream.next_out = output.data();
    stream.avail_out = output.size();
    const auto status = inflate(&stream, Z_NO_FLUSH);
    require(status == Z_OK || status == Z_STREAM_END,
            "incomplete or corrupt gzip journal");
    for (std::size_t i = 0; i < output.size() - stream.avail_out; ++i) {
      if (output[i] == '\n') {
        require(line.find('\0') == line.npos, "NUL in journal record");
        consume(json::parse(line));
        line.clear();
      } else {
        require(line.size() < 1024 * 1024, "journal record exceeds 1 MiB");
        line += static_cast<char>(output[i]);
      }
    }
    if (status == Z_STREAM_END) {
      complete = true;
      member = true;
    }
  }
  require(member && complete, "incomplete or corrupt gzip journal");
  if (!line.empty()) {
    require(line.find('\0') == line.npos, "NUL in journal record");
    consume(json::parse(line));
  }
}
std::array<unsigned char, 32> digest(const json &value) {
  const auto text = value.get<std::string>();
  require(text.size() == 64, "invalid expected digest");
  std::array<unsigned char, 32> out{};
  const auto nibble = [](char c) {
    if (c >= '0' && c <= '9')
      return c - '0';
    if (c >= 'a' && c <= 'f')
      return c - 'a' + 10;
    if (c >= 'A' && c <= 'F')
      return c - 'A' + 10;
    throw std::runtime_error("invalid expected digest");
  };
  for (std::size_t i = 0; i < out.size(); ++i)
    out[i] = static_cast<unsigned char>(nibble(text[i * 2]) * 16 +
                                        nibble(text[i * 2 + 1]));
  return out;
}
struct Histogram {
  std::map<double, std::uint64_t> bins;
  std::uint64_t count = 0;
  double first = 0, last = 0, gap = 0;
  void add(double seconds, double timestamp) {
    require(std::isfinite(seconds) && seconds >= 0, "invalid measured latency");
    const auto bucket = std::ceil(seconds * 1000000);
    require(std::isfinite(bucket), "latency overflow");
    ++bins[bucket];
    if (!count)
      first = timestamp;
    else
      gap = std::max(gap, timestamp - last);
    ++count;
    last = timestamp;
  }
  json summary(double duration) const {
    const auto percentile = [&](double fraction) -> json {
      const auto threshold = std::ceil(count * fraction);
      std::uint64_t accumulated = 0;
      for (const auto &[bucket, n] : bins) {
        accumulated += n;
        if (accumulated >= threshold)
          return bucket / 1000;
      }
      return nullptr;
    };
    return {
        {"count", count},
        {"rate_per_second", duration ? json(count / duration) : json(nullptr)},
        {"p50_ms", percentile(.5)},
        {"p99_ms", percentile(.99)},
        {"longest_completion_gap_seconds", gap},
        {"latency_resolution_microseconds", 1}};
  }
};
struct Entry {
  std::array<unsigned char, 32> hash{};
  std::int64_t offset = -1;
  std::int8_t partition = -1;
  unsigned char state = 0;
  bool seen = false;
};
static_assert(sizeof(Entry) == 48);
} // namespace
std::string_view source_sha256() noexcept { return ORDER_REPORT_SOURCE_SHA256; }

json capture_intents(const std::filesystem::path &path) {
  json expected = json::object();
  events(path, [&](const json &row) {
    if (row.at("stage") != "intent")
      return;
    const auto identity = row.at("id").get<std::string>();
    digest(row.at("sha256"));
    require(!expected.contains(identity) ||
                expected.at(identity) == row.at("sha256"),
            "conflicting durable intents");
    expected[identity] = row.at("sha256");
  });
  return expected;
}

json summarize_cri(const std::filesystem::path &path) {
  std::set<std::string> nodes;
  std::map<std::string, std::size_t> index;
  std::vector<std::pair<std::string, json>> actors;
  std::map<std::string, std::uint64_t> unavailable;
  std::uint64_t samples = 0;
  json first_time, last_time;
  events(path, [&](const json &event) {
    const auto node = event.at("node").get<std::string>();
    const auto &time = event.at("time");
    number(time);
    if (samples++ == 0)
      first_time = time;
    last_time = time;
    const bool baseline = nodes.insert(node).second;

    const auto &stats = event.at("stats").at("stats");
    require(stats.is_array(), "CRI statistics must be an array");
    for (const auto &stat : stats) {
      const auto &attributes = stat.at("attributes");
      const auto id = attributes.at("id").get<std::string>();
      const auto usage = stat.value("cpu", json::object())
                             .value("usageCoreNanoSeconds", json::object())
                             .value("value", json());
      if (usage.is_null()) {
        ++unavailable[id];
        continue;
      }
      const auto cpu = cri_counter(usage);
      const auto [slot, inserted] = index.try_emplace(id, actors.size());
      if (inserted) {
        const auto labels = attributes.value("labels", json::object());
        actors.emplace_back(
            id, json{{"node", node},
                     {"namespace",
                      labels.value("io.kubernetes.pod.namespace", json())},
                     {"pod", labels.value("io.kubernetes.pod.name", json())},
                     {"container", attributes.at("metadata").at("name")},
                     {"initial_cpu_ns", baseline ? cpu : 0},
                     {"first_sample_time", time},
                     {"last_cpu_ns", cpu}});
      }
      auto &row = actors[slot->second].second;
      require(row.at("node") == node,
              "container ID appears on multiple kind nodes");
      require(cpu >= cri_counter(row.at("last_cpu_ns")),
              "native cumulative CPU decreased for same container ID");
      row["last_cpu_ns"] = cpu;
      const auto memory = stat.value("memory", json::object());
      for (const auto *field : {"rssBytes", "usageBytes", "workingSetBytes"}) {
        const auto key = "sampled_max_" + std::string(field);
        const auto sampled =
            memory.value(field, json::object()).value("value", json(0));
        row[key] = std::max(cri_counter(row.value(key, json(0))),
                            cri_counter(sampled));
      }
    }
  });

  json containers = json::object();
  double summed = 0, correction = 0;
  for (auto &[id, row] : actors) {
    const auto cpu = (cri_counter(row.at("last_cpu_ns")) -
                      cri_counter(row.at("initial_cpu_ns"))) /
                     1e9;
    row["observed_cpu_core_seconds"] = cpu;
    containers[id] = std::move(row);
    // Match Python's compensated sum in first-observation order.
    const auto next = summed + cpu;
    correction += summed >= cpu ? (summed - next) + cpu : (cpu - next) + summed;
    summed = next;
  }
  return {{"node_samples", samples},
          {"samples_without_cpu_by_container", unavailable},
          {"first_time", first_time},
          {"last_time", last_time},
          {"cadence_target_seconds", 5},
          {"containers", containers},
          {"observed_total_cpu_core_seconds",
           actors.empty() ? json(0) : json(summed + correction)},
          {"limitations",
           "CRI cumulative CPU across all cgroup threads; sampled "
           "RSS/charged/working-set maxima. CRI may return only filesystem "
           "stats for stopped containers; these are counted as unavailable CPU "
           "samples, never zero CPU. Short-lived work and CPU after the final "
           "sample can be missed; host controllers and Docker VM overhead are "
           "excluded. Startup-existing containers subtract their first "
           "observed CPU; later containers start from zero."}};
}

namespace {
using Count = std::uint64_t;
using boost::multiprecision::cpp_int;
using boost::multiprecision::cpp_rational;
constexpr std::array<const char *, 4> block_keys{
    "read_bytes", "write_bytes", "read_operations", "write_operations"};
struct Sum {
  double high = 0, low = 0;
  void add(double value) {
    const double next = high + value;
    low += high >= value ? (high - next) + value : (value - next) + high;
    high = next;
  }
  double value() const { return high + low; }
};
Count docker_counter(const json &value) {
  require(value.is_number_unsigned() ||
              (value.is_number_integer() && value.get<std::int64_t>() >= 0),
          "invalid native Docker counter");
  return value.get<Count>();
}
cpp_int exact_integer(const json &value) {
  require(value.is_number_integer(), "expected integral timestamp");
  return value.is_number_unsigned() ? cpp_int(value.get<Count>())
                                    : cpp_int(value.get<std::int64_t>());
}
double ratio(const cpp_int &numerator, const cpp_int &denominator) {
  cpp_rational value(numerator);
  value /= denominator;
  return value.convert_to<double>();
}
struct DockerEpoch {
  std::string role;
  Count initial_cpu = 0, last_cpu = 0, charged = 0, anonymous = 0;
  cpp_int memory_sum = 0, integer_seconds = 0;
  std::size_t memory_samples = 0;
  json previous_time = nullptr, limit = nullptr;
  std::optional<Count> previous_cpu;
  bool first = true, integral_intervals = true;
  Sum seconds, cpu_seconds;
  std::optional<double> peak;
  using Block = std::array<std::optional<Count>, 4>;
  Block initial_io{}, first_io{}, last_io{}, previous_io{};
  void sample(const json &event) {
    const auto &stats = event.at("stats");
    const auto cpu =
        docker_counter(stats.at("cpu_stats").at("cpu_usage").at("total_usage"));
    require(event.at("initial").is_boolean(), "invalid initial resource flag");
    const auto observed_role = event.at("role").get<std::string>();
    if (first) {
      role = observed_role;
      initial_cpu = event.at("initial").get<bool>() ? cpu : 0;
      limit = event.value("cpu_limit_cores", json());
    } else {
      require(observed_role == role,
              "resource role changed within same process incarnation");
    }
    require(cpu >= last_cpu,
            "CPU counter regressed within same process incarnation");
    const auto time = event.value("time", json());
    if (!time.is_null())
      number(time);
    if (!previous_time.is_null() && !time.is_null()) {
      double elapsed;
      if (previous_time.is_number_integer() && time.is_number_integer()) {
        const cpp_int delta =
            exact_integer(time) - exact_integer(previous_time);
        require(delta > 0, "resource timestamps did not advance");
        integer_seconds += delta;
        elapsed = delta.convert_to<double>();
      } else {
        integral_intervals = false;
        elapsed = number(time) - number(previous_time);
        require(elapsed > 0, "resource timestamps did not advance");
      }
      const auto used = static_cast<double>(cpu - *previous_cpu) / 1e9;
      seconds.add(elapsed);
      cpu_seconds.add(used);
      const auto utilization = used / elapsed * 100;
      peak = peak ? std::max(*peak, utilization) : utilization;
    }
    previous_time = time;
    previous_cpu = cpu;
    last_cpu = cpu;
    const auto memory = stats.value("memory_stats", json::object());
    const auto detail = memory.value("stats", json::object());
    charged = std::max(charged, docker_counter(memory.value("usage", json(0))));
    anonymous = std::max(anonymous, docker_counter(detail.value(
                                        "anon", detail.value("rss", json(0)))));
    if (memory.contains("usage")) {
      memory_sum += docker_counter(memory.at("usage"));
      ++memory_samples;
    }
    const auto block = stats.value("blkio_stats", json::object());
    Block counters{};
    std::size_t index = 0;
    for (const auto field :
         {"io_service_bytes_recursive", "io_serviced_recursive"}) {
      const auto entries = block.value(field, json());
      require(entries.is_null() || entries.is_array(),
              "invalid native block I/O list");
      for (const auto operation : {"read", "write"}) {
        for (const auto &entry : entries) {
          auto op = entry.at("op").get<std::string>();
          std::transform(op.begin(), op.end(), op.begin(), [](unsigned char c) {
            return static_cast<char>(std::tolower(c));
          });
          if (op != operation)
            continue;
          const auto value = docker_counter(entry.at("value"));
          if (!counters[index])
            counters[index] = 0;
          require(value <= UINT64_MAX - *counters[index],
                  "block I/O counter sum overflow");
          *counters[index] += value;
        }
        ++index;
      }
    }
    if (first) {
      first_io = counters;
      for (std::size_t key = 0; key < counters.size(); ++key)
        if (counters[key])
          initial_io[key] = event.at("initial").get<bool>()
                                ? counters[key]
                                : std::optional<Count>(0);
    } else {
      for (std::size_t key = 0; key < counters.size(); ++key)
        require(!counters[key] || !previous_io[key] ||
                    *counters[key] >= *previous_io[key],
                "block I/O counter regressed within same process incarnation");
    }
    for (std::size_t key = 0; key < counters.size(); ++key)
      if (counters[key])
        previous_io[key] = counters[key];
    last_io = counters;
    first = false;
  }
  json result() const {
    const auto elapsed = integral_intervals
                             ? integer_seconds.convert_to<double>()
                             : seconds.value();
    json block = json::object(), rates = json::object();
    for (std::size_t key = 0; key < block_keys.size(); ++key) {
      block[block_keys[key]] = nullptr;
      rates[block_keys[key]] = nullptr;
      if (last_io[key] && initial_io[key]) {
        require(*last_io[key] >= *initial_io[key],
                "block I/O counter regressed");
        block[block_keys[key]] = *last_io[key] - *initial_io[key];
      }
      if (last_io[key] && first_io[key] && elapsed) {
        require(*last_io[key] >= *first_io[key],
                "block I/O sampled rate became negative");
        const Count delta = *last_io[key] - *first_io[key];
        rates[block_keys[key]] = integral_intervals
                                     ? ratio(cpp_int(delta), integer_seconds)
                                     : static_cast<double>(delta) / elapsed;
      }
    }
    return {
        {"role", role},
        {"last_cpu", last_cpu},
        {"sampled_max_charged_bytes", charged},
        {"sampled_max_anonymous_bytes", anonymous},
        {"cpu_limit_cores", limit},
        {"cpu_core_seconds", static_cast<double>(last_cpu - initial_cpu) / 1e9},
        {"cpu_utilization_percent_one_core_100",
         {{"average",
           elapsed ? json(cpu_seconds.value() / elapsed * 100) : json()},
          {"sampled_peak", peak ? json(*peak) : json()}}},
        {"sampled_mean_charged_bytes",
         memory_samples ? json(ratio(memory_sum, cpp_int(memory_samples)))
                        : json()},
        {"block_io", block},
        {"block_io_rates_per_second", rates}};
  }
};
} // namespace
json summarize_docker(const std::filesystem::path &path) {
  std::map<std::string, std::size_t> indices;
  std::vector<std::pair<std::string, DockerEpoch>> epochs;
  std::size_t samples = 0;
  events(path, [&](const json &event) {
    const auto key = event.at("id").get<std::string>() + "/" +
                     event.at("start").get<std::string>();
    const auto [slot, inserted] = indices.try_emplace(key, epochs.size());
    if (inserted)
      epochs.emplace_back(key, DockerEpoch{});
    epochs[slot->second].second.sample(event);
    ++samples;
  });
  json containers = json::object();
  Sum total;
  for (const auto &[key, epoch] : epochs) {
    auto row = epoch.result();
    total.add(row.at("cpu_core_seconds").get<double>());
    containers[key] = std::move(row);
  }
  return {
      {"samples", samples},
      {"cadence_target_seconds", 5},
      {"containers", containers},
      {"cpu_core_seconds", epochs.empty() ? json(0) : json(total.value())},
      {"limits",
       "Cgroup CPU across all threads; one core = 100%. Memory mean is a "
       "sample mean; maxima are sampled charged/anonymous usage, not process "
       "peak RSS or simultaneous stack peak. Block I/O is runtime cgroup "
       "accounting, not logical engine I/O; empty counters are unavailable. "
       "I/O latency/queue depth unavailable. Stopped tails and short-lived "
       "work can be missed. Host controllers/Docker VM overhead excluded."}};
}

json reconcile(const std::filesystem::path &root, const json &plan,
               const json &phases, bool replication, bool wire_bytes) {
  const auto minimum = integer(plan.at("minimum_messages"));
  // The producers' documented maximum is two million minimum messages.
  require(minimum > 0 && minimum <= 2000000, "unsupported minimum_messages");
  const auto maximum = static_cast<std::size_t>(minimum) * 4;
  std::vector<Entry> entries(maximum);
  const auto run = plan.at("run_id").get<std::string>();
  const bool mirrored = replication && plan.at("mirrored").get<bool>();
  require(phases.is_array() && !phases.empty(), "missing phases");
  std::vector<double> boundaries;
  json faults = json::object();
  std::map<std::string, std::size_t> names;
  for (std::size_t i = 0; i < phases.size(); ++i) {
    boundaries.push_back(number(phases[i].at("time")));
    const auto phase = phases[i].at("phase").get<std::string>();
    ++names[phase];
    if (phase == "fault")
      faults[std::to_string(i)] = {{"marker", phases[i]},
                                   {"write_ack", nullptr},
                                   {"read_message_poll", nullptr}};
  }
  require(std::is_sorted(boundaries.begin(), boundaries.end()),
          "unordered phase markers");
  std::map<std::pair<std::size_t, std::string>, Histogram> measures;
  std::map<std::string, Histogram> overall;
  std::map<std::pair<std::int64_t, std::string>, Histogram> partitions;
  const auto measure = [&](const std::string &kind, const json &event,
                           double seconds) {
    const auto timestamp = number(event.at("time"));
    const auto found =
        std::upper_bound(boundaries.begin(), boundaries.end(), timestamp);
    const auto index =
        found == boundaries.begin()
            ? 0
            : static_cast<std::size_t>(found - boundaries.begin() - 1);
    measures[{index, kind}].add(seconds, timestamp);
    overall[kind].add(seconds, timestamp);
    if (event.contains("partition") && event["partition"].is_number_integer() &&
        integer(event["partition"]) >= 0)
      partitions[{integer(event["partition"]), kind}].add(seconds, timestamp);
    for (auto &fault : faults) {
      if ((kind == "write_ack" || kind == "read_message_poll") &&
          timestamp >= number(fault["marker"]["time"]) && fault[kind].is_null())
        fault[kind] = {{"completion_time", timestamp},
                       {"seconds_after_marker",
                        timestamp - number(fault["marker"]["time"])}};
    }
  };
  const auto entry = [&](const json &e) -> Entry & {
    const auto seq = integer(e.at("seq"));
    require(seq >= 0 && static_cast<std::uint64_t>(seq) < maximum &&
                e.at("id") == run + "-order-" + std::to_string(seq),
            "foreign or unbounded intended ID");
    return entries[static_cast<std::size_t>(seq)];
  };
  std::uint64_t intended = 0, acknowledged = 0, ambiguous = 0, rejected = 0,
                unknown = 0;
  events(root / "producer.jsonl.gz", [&](const json &e) {
    auto &item = entry(e);
    const auto hash = digest(e.at("sha256"));
    const auto stage = e.at("stage").get<std::string>();
    if (stage == "intent") {
      require(item.state == 0, "duplicate intent");
      item.state = 1;
      item.hash = hash;
      ++intended;
      return;
    }
    require(item.state == 1 && item.hash == hash,
            "orphan, duplicate or changed producer outcome");
    if (stage == "ack") {
      item.state = 2;
      const auto partition = integer(e.at("partition"));
      require(partition >= 0 && partition <= 127, "invalid ACK partition");
      item.partition = static_cast<std::int8_t>(partition);
      if (e.at("offset").is_null()) {
        require(e.value("offset_known", json()) == false &&
                    e.value("persistence_status", json()) == 2,
                "unknown ACK offset lacks native persisted status");
        ++unknown;
      } else {
        item.offset = integer(e["offset"]);
        require(item.offset >= 0, "invalid known ACK offset");
      }
      ++acknowledged;
    } else if (stage == "ambiguous") {
      item.state = 3;
      ++ambiguous;
    } else if (stage == "rejected") {
      item.state = 4;
      ++rejected;
    } else
      throw std::runtime_error("unknown producer outcome");
    measure("write_" + stage, e, number(e.at("seconds")));
  });
  for (std::size_t i = 0; i < intended; ++i)
    require(entries[i].state != 0, "gap in intended IDs");
  std::uint64_t duplicates = 0, nonack = 0, observed = 0, missing = 0,
                serialized_bytes = 0;
  std::map<std::int64_t, Position> last;
  events(root / "reader.jsonl.gz", [&](const json &e) {
    const auto stage = e.at("stage").get<std::string>();
    if (stage != "message") {
      require(stage != "wrong", "live reader detected corrupt data");
      if (stage == "poll_error" || stage == "watermark" ||
          stage == "watermark_error")
        measure("read_" + stage, e, number(e.at("seconds")));
      return;
    }
    if (wire_bytes) {
      // Preserve the witness flag policy, rather than deduplicating by ID:
      // the former Connect pass counted every message flagged nonduplicate.
      require(e.at("duplicate").is_boolean(), "invalid wire duplicate flag");
      if (!e.at("duplicate").get<bool>()) {
        const auto bytes = docker_counter(e.at("wire_bytes"));
        require(bytes <= UINT64_MAX - serialized_bytes,
                "wire byte accounting overflow");
        serialized_bytes += bytes;
      }
    }
    auto &item = entry(e);
    require(item.state != 0 && item.state != 4 &&
                item.hash == digest(e.at("sha256")),
            "unexpected or corrupt live message");
    const Position position{integer(e.at("partition")),
                            integer(e.at("offset"))};
    require(position.first >= 0 && position.first <= 127 &&
                position.second >= 0,
            "invalid reader position");
    if (item.state == 2)
      require(
          position.first == item.partition &&
              (mirrored || item.offset < 0 || position.second == item.offset),
          "live delivery differs from acknowledged position");
    if (item.seen) {
      require(position == Position{item.partition, item.offset},
              "duplicate logical message at a different offset");
      ++duplicates;
    } else {
      const auto prior = last.find(position.first);
      const auto seq = integer(e.at("seq"));
      if (prior != last.end())
        require(position.second > prior->second.first &&
                    seq > prior->second.second,
                "live per-partition ordering violation");
      last[position.first] = {position.second, seq};
      item.seen = true;
      item.partition = static_cast<std::int8_t>(position.first);
      item.offset = position.second;
      if (item.state == 2)
        ++observed;
      else
        ++nonack;
    }
    measure("read_message_poll", e, number(e.at("seconds")));
    measure("read_message_end_to_end", e,
            std::max(0.0,
                     number(e.at("time")) - number(e.at("created_ms")) / 1000));
  });
  for (const auto &item : entries) {
    if (item.state == 2 && !item.seen)
      ++missing;
    if (item.state == 1)
      ++ambiguous;
  }
  if (missing)
    throw std::runtime_error(
        std::to_string(missing) +
        " acknowledged messages missing from live witness");
  json summaries = json::object(), totals = json::object(),
       by_partition = json::object();
  for (const auto &[key, h] : measures) {
    const auto &[index, kind] = key;
    auto name = phases[index].at("phase").get<std::string>();
    if (names[name] > 1)
      name = std::to_string(index) + ":" + name;
    const auto end = index + 1 < boundaries.size() ? boundaries[index + 1]
                                                   : boundaries[index];
    summaries[name][kind] = h.summary(end - boundaries[index]);
  }
  for (const auto &[kind, h] : overall)
    totals[kind] = h.summary(h.last - h.first);
  for (const auto &[key, h] : partitions)
    by_partition[std::to_string(key.first) + ":" + key.second] =
        h.summary(h.last - h.first);
  json result = {
      {"intended", intended},
      {"acknowledged", acknowledged},
      {"acknowledged_without_native_offset", unknown},
      {"ambiguous", ambiguous},
      {"rejected", rejected},
      {"live_observed_acknowledged", observed},
      {"live_visible_nonack", nonack},
      {"duplicate_live_deliveries", duplicates},
      {"acknowledged_loss", missing},
      {"corruption", 0},
      {"phases", summaries},
      {"overall", totals},
      {"partition_observations", by_partition},
      {"first_success_after_fault", faults},
      {"completion_gap_boundary",
       "Longest interval between observed completions including phase "
       "boundaries; not proof of complete service outage. First success may "
       "have started before injection."},
      {"latency_boundaries",
       {{"write", "producer admission through delivery callback; includes "
                  "native retries"},
        {"read_message_poll",
         "one native consumer poll, which may serve prefetched data"},
        {"read_message_end_to_end",
         "producer wall-clock serialization to live reader observation"},
        {"read_watermark",
         "native ListOffsets RPC on partition 0; not a message body read"}}}};
  if (wire_bytes)
    result["wire_bytes"] = serialized_bytes;
  return result;
}
} // namespace orders
