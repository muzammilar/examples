#include "resources.hpp"
#include "evidence.hpp"
#include <algorithm>
#include <cctype>
#include <chrono>
#include <compare>
#include <map>
#include <optional>
#include <regex>
#include <set>
#include <vector>
namespace recovery_report {
std::string_view resource_source_sha256() { return REPORT_SOURCE_SHA256; }
namespace {
using nlohmann::json;
using namespace detail;
// Docker supplies RFC3339 timestamps. Match Python's explicit truncation to
// six fractional digits before converting to the epoch double used by deltas.
struct Time {
  std::int64_t seconds;
  std::uint32_t nanos;
  auto operator<=>(const Time &) const = default;
};
Time parse_time(const json &value) {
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
  auto fraction = parts[7].str().substr(0, 9);
  fraction.append(9 - fraction.size(), '0');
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
  return {seconds, static_cast<std::uint32_t>(std::stoul(fraction))};
}
double timestamp(const json &value) {
  const auto parsed = parse_time(value);
  return static_cast<double>(parsed.seconds * 1000000 + parsed.nanos / 1000) /
         1000000;
}
class Hash {
  using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
  Context context{EVP_MD_CTX_new(), EVP_MD_CTX_free};

public:
  Hash() {
    require(context &&
                EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) == 1,
            "resource SHA initialization failed");
  }
  void update(std::string_view bytes) {
    require(EVP_DigestUpdate(context.get(), bytes.data(), bytes.size()) == 1,
            "resource SHA update failed");
  }
  std::string finish() {
    std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
    unsigned length = 0;
    require(EVP_DigestFinal_ex(context.get(), bytes.data(), &length) == 1,
            "resource SHA finalization failed");
    std::ostringstream out;
    out << std::hex << std::setfill('0');
    for (unsigned i = 0; i < length; ++i)
      out << std::setw(2) << unsigned(bytes[i]);
    return out.str();
  }
};
bool hex64(const json &value) {
  if (!value.is_string())
    return false;
  const auto &text = value.get_ref<const std::string &>();
  return text.size() == 64 &&
         text.find_first_not_of("0123456789abcdef") == text.npos;
}
struct NativeWindow {
  fs::path receipt;
  std::string receipt_sha;
};
std::optional<NativeWindow> native_window(const fs::path &root,
                                          const fs::path &file,
                                          const json &environment,
                                          const std::string &stream_sha) {
  const auto filename = file.filename().string();
  std::smatch match;
  const bool named = std::regex_match(
      filename, match, std::regex(R"(resources-([0-9]+)\.jsonl)"));
  const auto receipt = named ? file.parent_path() / ("resource-observation-" +
                                                     match[1].str() + ".json")
                             : fs::path();
  if (!environment.contains("observer")) {
    const auto argv = environment.value("command", json::array());
    const bool native_command =
        argv.is_array() && !argv.empty() && argv.front() == "make" &&
        std::find(argv.begin(), argv.end(), "--file") != argv.end() &&
        std::find(argv.begin(), argv.end(),
                  "COMPOSE_PROJECT_NAME=ceph-filesystem-ha") != argv.end();
    require(!native_command,
            "native observer command lacks native receipt metadata");
    if (named)
      require(fs::symlink_status(receipt).type() == fs::file_type::not_found,
              "observer completion lacks native environment");
    return std::nullopt;
  }
  const auto &observer = environment.at("observer");
  const auto &id = environment.at("run_id");
  require(named && id.is_number_unsigned() &&
              std::to_string(id.get<std::uint64_t>()) == match[1].str(),
          "invalid native resource filename/run ID");
  require(observer.at("root") == fs::canonical(root).string() &&
              observer.at("project") == "ceph-filesystem-ha" &&
              observer.at("epoch_keys") == true &&
              hex64(observer.at("source_sha256")) &&
              hex64(observer.at("binary_sha256")),
          "foreign native observer scope");
  const auto endpoint = observer.at("docker_endpoint").get<std::string>();
  require(endpoint.starts_with("unix:///") && endpoint.size() > 8 &&
              std::none_of(endpoint.begin(), endpoint.end(),
                           [](unsigned char c) { return std::iscntrl(c); }),
          "native resource capture requires a Unix endpoint without control "
          "characters");
  const auto expected = detail::digest(receipt, root);
  std::ifstream input(detail::owned(receipt, root / "results"),
                      std::ios::binary);
  std::string bytes;
  std::array<char, 65536> block{};
  while (input.read(block.data(), block.size()) || input.gcount()) {
    require(bytes.size() + input.gcount() <= 1024 * 1024,
            "oversized observer receipt");
    bytes.append(block.data(), input.gcount());
  }
  require(input.eof() && !input.bad() && bytes.find('\0') == bytes.npos,
          "invalid observer receipt");
  Hash hash;
  hash.update(bytes);
  require(hash.finish() == expected, "observer receipt changed before parsing");
  const auto value = json::parse(bytes);
  require(value.at("observer") == observer && value.at("run_id") == id &&
              value.at("complete") == true &&
              value.at("controller_exit_code").is_number_integer() &&
              value.at("controller_exit_code") == 0 &&
              value.at("interrupted_by").is_null() &&
              value.at("collector_error").is_null() &&
              value.at("stream_sha256") == stream_sha,
          "incomplete or mismatched native resource capture");
  return NativeWindow{receipt, expected};
}
json native_identity(const json &actor) {
  if (!actor.contains("counters") && hex64(actor.at("id")))
    return json::array({actor.at("id"), nullptr});
  const auto &text = actor.at("id").get_ref<const std::string &>();
  require(text.find('\0') == text.npos, "invalid native actor epoch");
  const auto epoch = json::parse(text);
  require(epoch.is_array() && epoch.size() == 2 && hex64(epoch[0]) &&
              epoch[1].is_string(),
          "invalid native actor epoch");
  return epoch;
}
std::string native_actor(const json &actor, const json &epoch) {
  const auto &configuration = actor.at("configuration");
  require(configuration.at("container_id") == epoch[0] &&
              configuration.at("started_at") == epoch[1] &&
              epoch[1] != "0001-01-01T00:00:00Z" &&
              parse_time(actor.at("counters").at("read")) >=
                  parse_time(epoch[1]),
          "native counter precedes or differs from its process epoch");
  return epoch.dump();
}
struct Actor {
  json value, last;
  std::uint64_t memory = 0, samples = 0;
  double first = 0, stamp = 0;
};
json counters(const json &c, bool native) {
  json values{{"cpu_core_s", count(c.value("cpu_stats", json::object())
                                       .value("cpu_usage", json::object())
                                       .value("total_usage", json(0))) /
                                 1e9},
              {"network_rx_bytes", 0},
              {"network_tx_bytes", 0}};
  const auto networks = c.value("networks", json());
  if (native && networks.is_null()) {
    values.erase("network_rx_bytes");
    values.erase("network_tx_bytes");
  }
  for (const auto *direction : {"rx", "tx"}) {
    if (native && networks.is_null())
      continue;
    std::uint64_t total = 0;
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
  std::optional<NativeWindow> native;
  Hash parsed_hash;
  bool complete_lf = false;
  std::uint64_t gaps = 0;
  std::uint64_t peak = 0;
  std::uint64_t discarded = 0;
  for (std::string line; detail::read_line(input, line, &complete_lf);) {
    require(line.find('\0') == line.npos, "raw NUL in resource frame");
    const auto row = json::parse(line);
    if (row.at("type") == "environment")
      native = native_window(root, file, row, initial_sha);
    if (native) {
      require(complete_lf, "incomplete native resource frame");
      parsed_hash.update(line);
      parsed_hash.update("\n");
    }
    if (row.at("type") == "environment") {
      detail::require(environment.is_null(), "duplicate resource environment");
      environment = row;
      continue;
    }
    detail::require(!environment.is_null() && row.at("type") == "resources",
                    "expected resource samples after the environment");
    std::uint64_t aggregate = 0;
    std::set<std::string> sample_ids;
    for (const auto &actor : row.at("actors")) {
      json epoch;
      if (native) {
        epoch = native_identity(actor);
        require(sample_ids.insert(epoch[0].get<std::string>()).second,
                "duplicate native container in one sample");
      }
      if (!actor.contains("counters")) {
        if (native)
          ++gaps;
        continue;
      }
      auto id = actor.at("id").get<std::string>();
      const auto &c = actor.at("counters");
      if (c.at("read") == "0001-01-01T00:00:00Z") {
        ++discarded;
        continue;
      }
      if (native) {
        id = native_actor(actor, epoch);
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
      const auto values = counters(c, native.has_value());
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
  if (native) {
    require(parsed_hash.finish() == initial_sha &&
                detail::digest(native->receipt, root) == native->receipt_sha,
            "native resource evidence changed during reduction");
    report["observer_completion_sha256"] = native->receipt_sha;
    report["observer_completion_evidence"] =
        native->receipt.lexically_relative(fs::canonical(root))
            .generic_string();
    report["collector_gap_actor_samples"] = gaps;
    report["counter_epoch_scope"] =
        "Native actors use Docker ID plus complete StartedAt; cross-restart "
        "deltas are excluded. Missing native network counters are unavailable "
        "and omitted.";
  }
  if (discarded)
    report["rejected_stale_samples"] = discarded;
  return report;
}
} // namespace recovery_report
