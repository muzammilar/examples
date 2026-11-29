#include "analysis.hpp"
#include <algorithm>
#include <boost/multiprecision/cpp_int.hpp>
#include <cmath>
#include <iostream>
#include <numeric>
#include <optional>
#include <sys/resource.h>
#include <sys/utsname.h>

namespace cedar::analytical {
namespace detail {
int64_t host_rss_bytes(int64_t value, const std::string &system) {
  return value * (system == "Darwin" ? 1 : 1024);
}
double mean(const std::vector<double> &values) {
  require(!values.empty(), "missing statistical samples");
  // Match statistics.mean's exact binary-float sum, rather than order-dependent
  // repeated double addition. Historical exact summary gates depend on this.
  boost::multiprecision::cpp_rational total = 0;
  for (double value : values) {
    require(std::isfinite(value), "non-finite statistical sample");
    total += boost::multiprecision::cpp_rational(value);
  }
  return (total / values.size()).convert_to<double>();
}
Json measurement_queries(const Json &records) {
  Json queries = Json::array();
  for (const auto &row : records)
    if (row.value("kind", "") == "analytic-query" &&
        row.at("phase") == "measurement")
      queries.push_back(row);
  return queries;
}
} // namespace detail
static bool timestamp_evidence(const Json &records) {
  struct Phase {
    bool active = false, seen = false;
    int64_t start = 0;
    std::optional<int64_t> previous_end;
  };
  std::map<std::string, Phase> phases;
  bool available = true;
  for (const auto &row : records) {
    auto kind = row.value("kind", "");
    if (kind != "phase-start" && kind != "phase-end" &&
        kind != "analytic-query")
      continue;
    auto phase = row.at("phase").get<std::string>();
    auto &state = phases[phase];
    if (kind == "phase-start") {
      require(!state.seen, "duplicate phase start");
      for (const auto &[name, other] : phases) {
        (void)name;
        require(!other.active, "overlapping phase ordering");
      }
      state.seen = true;
      state.active = true;
      state.start = row.at("started_ns").get<int64_t>();
    } else if (kind == "phase-end") {
      require(state.active, "duplicate or out-of-order phase end");
      state.active = false;
      if (state.previous_end)
        require(row.at("ended_ns").get<int64_t>() >= *state.previous_end,
                "query interval extends beyond phase end");
    } else {
      double fetch = row.at("query_fetch_ms"),
             validation = row.at("validation_ms");
      require(std::isfinite(fetch) && fetch > 0 && std::isfinite(validation) &&
                  validation >= 0,
              "invalid query/validation duration");
      if (!row.contains("started_ns") && !row.contains("ended_ns")) {
        available = false;
        continue;
      }
      require(row.contains("started_ns") && row.contains("ended_ns"),
              "partial query timestamp evidence");
      int64_t start = row.at("started_ns"), end = row.at("ended_ns");
      require(state.active && start >= state.start && end >= start &&
                  (!state.previous_end || start >= *state.previous_end),
              "query timestamp/phase ordering is invalid");
      state.previous_end = end;
    }
  }
  return available;
}
Json query_summary(const Json &records) {
  timestamp_evidence(records);
  auto queries = detail::measurement_queries(records);
  require(!queries.empty(), "missing or failed analytical output verification");
  std::vector<double> elapsed, validation;
  for (const auto &row : queries) {
    require(row.at("passed") == true,
            "missing or failed analytical output verification");
    elapsed.push_back(row.at("query_fetch_ms").get<double>());
    validation.push_back(row.at("validation_ms").get<double>());
  }
  Json start, end;
  for (const auto &row : records)
    if (row.value("phase", "") == "measurement") {
      if (row.value("kind", "") == "phase-start") {
        require(start.is_null(), "duplicate measurement phase start");
        start = row;
      }
      if (row.value("kind", "") == "phase-end") {
        require(end.is_null(), "duplicate measurement phase end");
        end = row;
      }
    }
  require(!start.is_null() && !end.is_null(),
          "missing measurement phase bounds");
  double seconds = double(end.contains("elapsed_ns")
                              ? end.at("elapsed_ns").get<int64_t>()
                              : end.at("ended_ns").get<int64_t>() -
                                    start.at("started_ns").get<int64_t>()) /
                   1e9;
  require(seconds > 0 && std::isfinite(seconds),
          "measurement duration must be positive");
  Json result = {{"queries", queries.size()},
                 {"measured_seconds", seconds},
                 {"queries_per_second", double(queries.size()) / seconds},
                 {"mean_ms", detail::mean(elapsed)},
                 {"p50_ms", median(elapsed)},
                 {"p95_ms", percentile(elapsed, .95)},
                 {"p99_ms", percentile(elapsed, .99)},
                 {"validation_mean_ms", detail::mean(validation)},
                 {"timed_scope",
                  "SQL request through complete fetching/decoding; group "
                  "validation reported separately. Measurement includes "
                  "the final query completing after the deadline."}};
  if (end.contains("elapsed_ns"))
    result["phase_timing_clock"] = "monotonic";
  return result;
}
Json verify_query_evidence(const Json &records, const Json &recorded,
                           int warmup, int duration) {
  for (const auto &row : records)
    if (row.value("kind", "") == "analytic-query")
      require(row.at("passed") == true, "failed raw query, including warmup");
  auto recomputed = query_summary(records);
  bool intervals = timestamp_evidence(records);
  for (const auto &[key, value] : recomputed.items())
    require(recorded.contains(key) && recorded.at(key) == value,
            "query summary differs from raw evidence: " + key);
  Json direct = Json::object(), declared = Json::object();
  std::vector<double> mains;
  std::vector<int64_t> starts, ends;
  for (const auto &row : records) {
    auto kind = row.value("kind", "");
    if (kind == "phase-end" && row.contains("elapsed_ns")) {
      auto phase = row.at("phase").get<std::string>();
      require(!direct.contains(phase), "duplicate monotonic phase evidence");
      direct[phase] = row.at("elapsed_ns");
    }
    if (kind == "phase-start") {
      auto phase = row.at("phase").get<std::string>();
      require(!declared.contains(phase), "duplicate phase declaration");
      declared[phase] = row.value("duration_s", Json(nullptr));
      if (phase == "warmup")
        starts.push_back(row.at("started_ns").get<int64_t>());
    }
    if (kind == "phase-end" && row.at("phase") == "warmup")
      ends.push_back(row.at("ended_ns").get<int64_t>());
    if (kind == "process-resources" && row.contains("main_wall_seconds"))
      mains.push_back(row.at("main_wall_seconds").get<double>());
  }
  if (!direct.empty()) {
    require(direct.size() == 2 && direct.contains("warmup") &&
                direct.contains("measurement"),
            "incomplete monotonic phase evidence");
    require(direct.at("warmup").get<int64_t>() >= int64_t(warmup) * 1000000000,
            "warmup window is shorter than declared");
    require(direct.at("measurement").get<int64_t>() >=
                int64_t(duration) * 1000000000,
            "measurement window is shorter than declared");
    return {
        {"phase_clock", "monotonic"},
        {"query_timestamp_evidence",
         intervals ? "ordered UTC query/phase intervals"
                   : "unavailable for rows without timestamps; no interval "
                     "ordering inferred"},
        {"warmup_seconds", direct.at("warmup").get<double>() / 1e9},
        {"measurement_seconds", direct.at("measurement").get<double>() / 1e9},
        {"scope", "Direct native monotonic elapsed controls duration gates and "
                  "query-rate denominators. UTC timestamps are retained for "
                  "resource/history correlation; no legacy shortfall tolerance "
                  "applies."}};
  }
  bool support =
      declared == Json({{"warmup", warmup}, {"measurement", duration}}) &&
      mains.size() == 1 && mains[0] >= warmup + duration;
  double shortfall = std::max(
      0.0, double(duration) - recomputed.at("measured_seconds").get<double>());
  require(shortfall == 0 || (support && shortfall <= .010),
          "measurement window is shorter than declared");
  require(starts.size() == 1 && ends.size() == 1,
          "warmup window is missing or shorter than declared");
  double warmup_shortfall =
      std::max(0.0, double(warmup) - double(ends[0] - starts[0]) / 1e9);
  require(warmup_shortfall == 0 || (support && warmup_shortfall <= .010),
          "warmup window is missing or shorter than declared");
  return {{"query_timestamp_evidence",
           intervals ? "ordered UTC query/phase intervals"
                     : "unavailable for rows without timestamps; no interval "
                       "ordering inferred"},
          {"measurement_utc_shortfall_ms", shortfall * 1000},
          {"warmup_utc_shortfall_ms", warmup_shortfall * 1000},
          {"monotonic_main_seconds",
           mains.empty() ? Json(nullptr) : Json(mains[0])},
          {"utc_discrepancy_budget_ms", 10},
          {"scope",
           "Runtime phase deadlines and per-query latencies use Go monotonic "
           "time. UTC markers determine the logged rate/resource window. Up to "
           "10ms UTC shortfall requires declared phase lengths, completed "
           "phases, the verified monotonic-loop source/image and main duration "
           ">= warmup+measurement; larger discrepancies fail. Exact per-phase "
           "monotonic elapsed was not logged in this cohort."}};
}
void verify_resource_evidence(const Json &samples, const Json &recorded,
                              int64_t start, int64_t end,
                              const std::string &backend, bool concurrent) {
  Json measured = Json::array();
  for (const auto &row : samples)
    if (start <= row.at("started_ns").get<int64_t>() &&
        row.at("ended_ns").get<int64_t>() <= end)
      measured.push_back(row);
  auto recomputed = summarize_records(measured);
  require(recomputed == recorded,
          "resource summary differs from raw measurement samples");
  std::set<std::string> expected{backend, "analytics"}, actual;
  if (concurrent) {
    expected.insert("writer");
    expected.insert("reader");
  }
  for (const auto &[role, metrics] : recomputed.items()) {
    actual.insert(role);
    require(
        !metrics.at("observed_cpu_core_seconds").is_null() &&
            !metrics.at("sampled_charged_memory_bytes_min_mean_max").is_null(),
        "resource evidence lacks CPU/memory observations: " + role);
  }
  require(actual == expected,
          "resource evidence omits a required workload role");
}
namespace {
Json cell(Lab &lab, const std::string &backend, bool concurrent, int trial,
          int warmup, int duration) {
  LiveCase active(lab, backend, concurrent ? "htap-live" : "htap-alone");
  std::unique_ptr<Recorder> recorder;
  std::string analytics;
  try {
    auto original = lab.container(backend);
    require(original.at("HostConfig").at("NanoCpus") == 4000000000LL &&
                original.at("HostConfig").at("Memory") ==
                    6LL * 1024 * 1024 * 1024,
            "database budget differs from the matched comparison");
    lab.compose({"stop", backend});
    auto stopped = lab.container(backend);
    save(active.root / "fresh-process-stopped.json", stopped);
    require(stopped.at("State").at("Running") == false &&
                stopped.at("State").at("ExitCode") == 0,
            "fresh-process trial requires a clean database stop");
    lab.compose({"up", "--detach", "--wait", backend});
    require(lab.container(backend).at("State").at("StartedAt") !=
                original.at("State").at("StartedAt"),
            "database process did not restart for this trial");
    auto before = lab.native_snapshot(backend);
    if (concurrent) {
      active.start();
      active.progress();
    }
    std::vector<std::pair<std::string, std::string>> targets{
        {backend, lab.container(backend).at("Id").get<std::string>()}};
    for (const auto &pair : active.actors)
      targets.push_back(pair);
    recorder = std::make_unique<Recorder>(
        lab, active.root / "analytics-resources.jsonl", targets);
    analytics = lab.start_actor(
        lab.project + "-analytics-" + active.identity.substr(0, 12),
        {"analytics"},
        {{"CEDAR_LAB_DB_HOST", backend},
         {"CEDAR_LAB_ENGINE", backend},
         {"ANALYTICS_WARMUP_S", std::to_string(warmup)},
         {"ANALYTICS_DURATION_S", std::to_string(duration)}},
        active.root);
    recorder->target("analytics", analytics);
    auto deadline = std::chrono::steady_clock::now() +
                    std::chrono::seconds(warmup + duration + 90);
    while (lab.inspect(analytics).at("State").at("Running") == true) {
      if (concurrent)
        active.assert_running();
      require(std::chrono::steady_clock::now() < deadline,
              "analytical client exceeded bounded cell duration");
      auto logs = lab.run({"docker", "logs", analytics}, {}, 30);
      auto newline = logs.find_last_of('\n');
      auto tail =
          newline == std::string::npos ? logs : logs.substr(newline + 1);
      auto complete_logs =
          Json::accept(tail)
              ? logs + "\n"
              : (newline == std::string::npos ? std::string{}
                                              : logs.substr(0, newline + 1));
      if (!complete_logs.empty())
        for (const auto &row : json_lines(complete_logs))
          if (row.value("kind", "") == "phase-start")
            recorder->phase(row.at("phase").get<std::string>());
      std::this_thread::sleep_for(std::chrono::seconds(1));
    }
    auto records = lab.wait_actor(analytics, active.root, 15);
    analytics.clear();
    auto item = load(active.root / "analytics-inspect.json");
    require(item.at("HostConfig").at("NanoCpus") == 1000000000 &&
                item.at("HostConfig").at("Memory") == 512 * 1024 * 1024,
            "analytical workload budget differs");
    if (concurrent)
      active.assert_running();
    active.close();
    recorder->phase("final-verification");
    auto verification = lab.reconcile(backend);
    auto after = lab.native_snapshot(backend);
    recorder->close();
    auto queries = detail::measurement_queries(records);
    auto summary = query_summary(records);
    verify_query_evidence(records, summary, warmup, duration);
    int64_t start = queries.front().at("started_ns"),
            end = queries.back().at("ended_ns");
    Json phase = Json::object();
    for (const auto &[role, id] : active.actors) {
      (void)id;
      phase[role] =
          phase_summary(journal(active.root / (role + ".jsonl")), start, end);
      int attempted = 0;
      for (const auto &outcome : phase[role])
        attempted += outcome.at("count").get<int>();
      require(
          phase[role].at("ok").at("count").get<int>() >= 5 &&
              double(phase[role].at("ok").at("count").get<int>()) /
                      std::max(attempted, 1) >=
                  .95,
          "live workload did not sustain the healthy-cell success contract");
    }
    verification.erase("observed_live_ids");
    verification.erase("export_process");
    auto samples = journal(active.root / "analytics-resources.jsonl");
    Json measured = Json::array(), process_resources = Json::array();
    for (const auto &row : samples)
      if (start <= row.at("started_ns").get<int64_t>() &&
          row.at("ended_ns").get<int64_t>() <= end)
        measured.push_back(row);
    for (const auto &row : records)
      if (row.value("kind", "") == "process-resources")
        process_resources.push_back(row);
    Json result = {{"passed", true},
                   {"backend", backend},
                   {"concurrent", concurrent},
                   {"trial", trial},
                   {"history", active.identity},
                   {"query", summary},
                   {"live_workload", phase},
                   {"verification", verification},
                   {"native_before", before},
                   {"native_after", after},
                   {"process_resources", process_resources},
                   {"measurement_resources", summarize_records(measured)},
                   {"all_resources", summarize_records(samples)},
                   {"workload_image", item.at("Image")},
                   {"warmup_s", warmup},
                   {"duration_s", duration}};
    save(active.root / "analytics-result.json", result);
    return result;
  } catch (const std::exception &error) {
    Json failure = {{"passed", false},
                    {"error", error.what()},
                    {"stage", "htap"},
                    {"cleanup_errors", Json::array()}};
    if (!analytics.empty())
      try {
        lab.stop_actor(analytics, active.root, "analytics");
      } catch (const std::exception &cleanup) {
        failure["cleanup_errors"].push_back(cleanup.what());
      }
    try {
      active.close();
    } catch (const std::exception &cleanup) {
      failure["cleanup_errors"].push_back(cleanup.what());
    }
    if (recorder)
      try {
        recorder->close();
      } catch (const std::exception &cleanup) {
        failure["cleanup_errors"].push_back(cleanup.what());
      }
    save(active.root / "failure.json", failure);
    throw;
  }
}
class ControllerCost {
  fs::path results_;
  int64_t start_ = now_ns();
  std::chrono::steady_clock::time_point began_ =
      std::chrono::steady_clock::now();
  rusage self_{}, children_{};

public:
  explicit ControllerCost(fs::path results) : results_(std::move(results)) {
    require(getrusage(RUSAGE_SELF, &self_) == 0 &&
                getrusage(RUSAGE_CHILDREN, &children_) == 0,
            "initial controller rusage unavailable");
  }
  void finish() {
    rusage current{}, children{};
    require(getrusage(RUSAGE_SELF, &current) == 0 &&
                getrusage(RUSAGE_CHILDREN, &children) == 0,
            "controller rusage unavailable");
    auto cpu = [](const rusage &value) {
      return value.ru_utime.tv_sec + value.ru_utime.tv_usec / 1e6 +
             value.ru_stime.tv_sec + value.ru_stime.tv_usec / 1e6;
    };
#ifdef __APPLE__
    const char *system = "Darwin";
#else
    const char *system = "Linux";
#endif
    save(results_ / "controller-costs" / ("htap-" + unique() + ".json"),
         {{"started_ns", start_},
          {"ended_ns", now_ns()},
          {"wall_seconds", std::chrono::duration<double>(
                               std::chrono::steady_clock::now() - began_)
                               .count()},
          {"controller_cpu_core_seconds", cpu(current) - cpu(self_)},
          {"controller_peak_rss_bytes",
           detail::host_rss_bytes(current.ru_maxrss, system)},
          {"child_cpu_core_seconds", cpu(children) - cpu(children_)},
          {"child_peak_rss_bytes",
           detail::host_rss_bytes(children.ru_maxrss, system)},
          {"host_system", system},
          {"scope", "Host controller and Docker CLI children only; ru_maxrss "
                    "is bytes on Darwin and KiB on Linux. Engines/Go clients "
                    "use separate Linux counters. Child peak is the largest "
                    "child, not a simultaneous aggregate."}});
  }
};
} // namespace
void benchmark(Lab &lab) {
  ControllerCost costs(lab.results);
  try {
    int trials = bounded_setting("TRIALS", 3, 1, 10),
        warmup = bounded_setting("ANALYTICS_WARMUP_S", 60, 0, 3600),
        duration = bounded_setting("ANALYTICS_DURATION_S", 300, 1, 3600);
    lab.guard_ready();
    lab.inventory();
    auto state = load(lab.results / "lab.json");
    auto batch = lab.results / "htap" / unique();
    Json config = {
        {"created_ns", now_ns()},
        {"trials", trials},
        {"warmup_s", warmup},
        {"duration_s", duration},
        {"rate", bounded_setting("RATE", 50, 1, 1000)},
        {"generation", state.at("generation")},
        {"seed_rows", state.at("rows")},
        {"query_groups", 100},
        {"cache_state",
         "repeated queries after warmup; engine/OS hit ratios and page "
         "residency are not instrumented; no cold-cache claim"},
        {"scope", "Fixed seed analytical subset under append-only traffic; not "
                  "arbitrary UPDATE/DELETE HTAP or saturated writer "
                  "throughput. Live tails accumulate and are excluded by id "
                  "predicate; their complete bodies remain verified."},
        {"source_sha256", source_hashes(lab.root)}};
    save(batch / "config.json", config);
    fs::path header;
    fs::file_time_type latest{};
    for (const auto &entry : fs::directory_iterator(lab.results)) {
      auto name = entry.path().filename().string();
      if (name.starts_with("environment-") && name.ends_with(".json") &&
          (header.empty() || entry.last_write_time() > latest)) {
        header = entry.path();
        latest = entry.last_write_time();
      }
    }
    require(!header.empty(), "missing environment header");
    save(batch / "environment.json", load(header));
    Json results = Json::array();
    for (int trial = 0; trial < trials; ++trial) {
      auto engines = backends;
      if (trial % 2)
        std::reverse(engines.begin(), engines.end());
      for (bool concurrent : trial % 2 ? std::vector<bool>{true, false}
                                       : std::vector<bool>{false, true})
        for (const auto &backend : engines) {
          std::cout << "trial=" << trial + 1 << " backend=" << backend
                    << " live=" << concurrent << std::endl;
          results.push_back(
              cell(lab, backend, concurrent, trial + 1, warmup, duration));
          save(batch / "results.json",
               {{"config", config},
                {"cells", results},
                {"complete", results.size() == std::size_t(trials * 4)}});
        }
    }
    std::cout << "HTAP result directory: " << batch << std::endl;
  } catch (...) {
    auto original = std::current_exception();
    try {
      costs.finish();
    } catch (const std::exception &error) {
      std::cerr << "Controller cost capture failed: " << error.what()
                << std::endl;
    }
    std::rethrow_exception(original);
  }
  costs.finish();
}
} // namespace cedar::analytical
