#include "mutable.hpp"
#include <algorithm>
#include <cmath>
#include <iostream>
#include <sys/resource.h>
namespace cedar::mutable_workload {
Json measured_samples(const Json &samples, int64_t start, int64_t end) {
  Json selected = Json::array();
  for (const auto &sample : samples) {
    auto io = sample.contains("disk") && sample["disk"].is_object()
                  ? sample["disk"].value("native_io_captured_ns",
                                         sample.at("ended_ns").get<int64_t>())
                  : sample.at("ended_ns").get<int64_t>();
    if (start <= sample.at("started_ns").get<int64_t>() &&
        sample.at("ended_ns").get<int64_t>() <= end && start <= io && io <= end)
      selected.push_back(sample);
  }
  return selected;
}
Json live_summary(const Json &events, int64_t start, int64_t end,
                  double seconds) {
  require(seconds > 0 && std::abs(double(end - start) / 1e9 - seconds) <= 0.01,
          "Live-window UTC and monotonic clocks differ by more than 10ms");
  auto summary = phase_summary(events, start, end);
  for (auto &metrics : summary)
    metrics["rate"] = metrics.at("count").get<double>() / seconds;
  return summary;
}
namespace {
void verify_fixture(const Json &base, int64_t rows) {
  require(base.at("phase") == "ready" && base.at("rows") == rows,
          "ROWS differs from ready retained fixture; recreate explicitly");
}
void stop_database(Lab &lab, const std::string &backend, const fs::path &root,
                   const std::string &label) {
  auto info = lab.container(backend);
  if (info.at("State").at("Running") == true) {
    lab.compose({"stop", backend});
    info = lab.container(backend);
    save(root / (label + "-stopped.json"), info);
    require(info.at("State").at("Running") == false &&
                info.at("State").at("ExitCode") == 0,
            "Fresh-process cell requires a clean database stop");
  }
}
void budget(const Json &info, int64_t cpus, int64_t memory) {
  const auto &h = info.at("HostConfig");
  require(h.at("NanoCpus") == cpus * 1000000000LL && h.at("Memory") == memory &&
              h.at("MemorySwap") == memory,
          "Mutable resource budget differs");
}
double cpu(const rusage &usage) {
  return usage.ru_utime.tv_sec + usage.ru_utime.tv_usec / 1e6 +
         usage.ru_stime.tv_sec + usage.ru_stime.tv_usec / 1e6;
}
int64_t rss(const rusage &usage) {
#ifdef __APPLE__
  return usage.ru_maxrss;
#else
  return usage.ru_maxrss * 1024;
#endif
}
void cohort_identity(Lab &lab, const Json &config) {
  auto base = load(lab.results / "lab.json");
  verify_fixture(base, config.at("rows"));
  require(base.at("generation") == config.at("base_generation"),
          "Base fixture generation changed during cohort");
  verify_sources(lab.root, config.at("source_sha256"));
  auto owner = load(lab.results / "ownership.json");
  auto images = Json::parse(
      lab.run({"docker", "image", "inspect", owner.at("workload_image")}));
  require(owner.at("workload_image") == config.at("workload_image") &&
              images.at(0).at("Id") == config.at("workload_image"),
          "Workload image changed during cohort");
  for (const auto &[backend, image] : config.at("database_images").items())
    require(lab.container(backend).at("Image") == image,
            "Database image changed during cohort");
}
} // namespace
Json benchmark_cell(Lab &lab, const std::string &backend, bool concurrent,
                    int trial, int warmup, int duration, int64_t pairs) {
  MutableCase current(lab, backend, pairs);
  current.config.update({{"concurrent", concurrent},
                         {"trial", trial},
                         {"warmup_s", warmup},
                         {"duration_s", duration}});
  save(current.root / "config.json", current.config);
  auto began = std::chrono::steady_clock::now();
  rusage before_cpu{}, before_children{};
  getrusage(RUSAGE_SELF, &before_cpu);
  getrusage(RUSAGE_CHILDREN, &before_children);
  std::string analytical_id;
  Json result;
  bool scenario_passed = false;
  Json cleanup_errors = Json::array();
  std::exception_ptr primary;
  try {
    stop_database(lab, backend == "cedar" ? "postgres" : "cedar", current.root,
                  "inactive-backend");
    stop_database(lab, backend, current.root, "fresh-backend");
    lab.compose({"up", "--detach", "--wait", "--no-deps", backend});
    auto database = lab.container(backend);
    budget(database, 4, 6LL * 1024 * 1024 * 1024);
    auto before = lab.native_snapshot(backend);
    Recorder recorder(lab, current.root / "analytics-resources.jsonl",
                      {{backend, database.at("Id")}});
    current.seed();
    auto initialized = current.snapshot();
    if (concurrent) {
      current.start();
      for (const auto &[role, id] : current.actors)
        recorder.target(role, id);
      current.progress();
    }
    auto env = current.env;
    env["ANALYTICS_WARMUP_S"] = std::to_string(warmup);
    env["ANALYTICS_DURATION_S"] = std::to_string(duration);
    analytical_id = lab.start_actor(lab.project + "-mutable-analytics-" +
                                        current.identity.substr(0, 12),
                                    {"mutable-analytics"}, env, current.root);
    recorder.target("analytics", analytical_id);
    recorder.phase("analytics");
    lab.wait_actor(analytical_id, current.root, warmup + duration + 90,
                   "analytics");
    auto info = load(current.root / "analytics-inspect.json");
    analytical_id.clear();
    save(current.root / "analytics-final.json", info);
    save(current.root / "analytics-stopped.json", info);
    budget(info, 1, 512LL * 1024 * 1024);
    if (concurrent)
      current.assert_running();
    current.close();
    recorder.phase("full-verification");
    auto proof = current.verify(concurrent);
    auto after = current.snapshot();
    recorder.close();
    auto records = journal(current.root / "analytics.log");
    auto queries = analytical::query_summary(records);
    analytical::verify_query_evidence(records, queries, warmup, duration);
    Json starts = Json::object(), ends = Json::object();
    for (const auto &record : records) {
      if (record.value("kind", "") == "phase-start")
        starts[record.at("phase").get<std::string>()] = record.at("started_ns");
      if (record.value("kind", "") == "phase-end")
        ends[record.at("phase").get<std::string>()] = record;
    }
    require(ends.at("warmup").at("elapsed_ns").get<int64_t>() >=
                    int64_t(warmup) * 1000000000 &&
                ends.at("measurement").at("elapsed_ns").get<int64_t>() >=
                    int64_t(duration) * 1000000000,
            "Native monotonic window shorter than requested");
    auto start = starts.at("measurement").get<int64_t>(),
         end = ends.at("measurement").at("ended_ns").get<int64_t>();
    Json live = Json::object();
    for (const auto &[role, id] : current.actors) {
      (void)id;
      Json selected = Json::array();
      for (const auto &event : current.events(role))
        if (event.value("ended_ns", int64_t{}) <= end)
          selected.push_back(event);
      auto summary =
          live_summary(selected, start, end, queries.at("measured_seconds"));
      int64_t total = 0;
      for (const auto &metric : summary)
        total += metric.at("count").get<int64_t>();
      auto ok = summary.at("ok").at("count").get<int64_t>();
      require(ok >= 5 && double(ok) / std::max<int64_t>(total, 1) >= 0.95,
              "Live mutable client did not sustain success contract");
      live[role] = summary;
    }
    auto samples = journal(current.root / "analytics-resources.jsonl");
    require(resource_epochs(samples),
            "Measured resource samples lack captured native process epochs");
    auto measured = summarize_records(measured_samples(samples, start, end));
    std::set<std::string> expected{backend, "analytics"};
    if (concurrent)
      expected.insert({"writer", "reader"});
    std::set<std::string> observed;
    for (const auto &[role, metrics] : measured.items()) {
      observed.insert(role);
      require(!metrics.at("observed_cpu_core_seconds").is_null() &&
                  !metrics.at("sampled_charged_memory_bytes_min_mean_max")
                       .is_null(),
              "Required measured CPU/memory missing");
    }
    require(observed == expected, "Measured resource roles differ");
    for (const auto &suffix : Args{"read_bytes", "write_bytes",
                                   "read_operations", "write_operations"}) {
      bool present = false;
      for (const auto &[name, metric] :
           measured.at(backend).at("io_and_network").items())
        if (name.starts_with("native_block_") && name.ends_with(suffix) &&
            metric.at("observed_seconds").get<double>() > 0)
          present = true;
      require(present, "Measurement lacks native disk-byte/IOPS intervals");
    }
    Json resources = Json::array();
    for (const auto &record : records)
      if (record.value("kind", "") == "process-resources")
        resources.push_back(record);
    result = {
        {"passed", false},
        {"scenario_passed", true},
        {"backend", backend},
        {"concurrent", concurrent},
        {"trial", trial},
        {"identity", current.identity},
        {"query", queries},
        {"live_workload", live},
        {"verification", proof},
        {"native_before", before},
        {"native_initialized", initialized},
        {"native_after", after},
        {"process_resources", resources},
        {"measurement_resources", measured},
        {"all_resources", summarize_records(samples)},
        {"workload_image", info.at("Image")},
        {"warmup_s", warmup},
        {"duration_s", duration},
        {"live_rate_clock", "Counts selected by UTC phase markers; rates use "
                            "the analytical application's direct monotonic "
                            "measurement interval, within a 10ms UTC guard"},
        {"scope",
         "Fixed aggregate invariants over actually updated/replaced rows; "
         "fresh database process/schema and warm queries, retained immutable "
         "base volumes, no OS-cold or saturation claim"}};
    save(current.root / "benchmark-result.json", result);
    current.drop_verified();
    stop_database(lab, backend, current.root, "completed-backend");
    scenario_passed = true;
  } catch (const std::exception &error) {
    primary = std::current_exception();
    try {
      save(current.root / "failure.json", {{"passed", false},
                                           {"error", error.what()},
                                           {"stage", "mutable-benchmark"}});
    } catch (const std::exception &publication) {
      cleanup_errors.push_back(std::string("failure receipt: ") +
                               publication.what());
    }
  }
  try {
    current.close();
  } catch (const std::exception &error) {
    cleanup_errors.push_back(error.what());
  }
  if (!analytical_id.empty())
    try {
      lab.stop_actor(analytical_id, current.root, "analytics");
    } catch (const std::exception &error) {
      cleanup_errors.push_back(error.what());
    }
  rusage after_cpu{}, after_children{};
  getrusage(RUSAGE_SELF, &after_cpu);
  getrusage(RUSAGE_CHILDREN, &after_children);
  save(current.root / "controller.json",
       {{"wall_s",
         std::chrono::duration<double>(std::chrono::steady_clock::now() - began)
             .count()},
        {"cpu_core_s", cpu(after_cpu) - cpu(before_cpu)},
        {"children_cpu_core_s", cpu(after_children) - cpu(before_children)},
        {"peak_rss_bytes", rss(after_cpu)},
        {"children_peak_rss_bytes", rss(after_children)},
        {"scope",
         "Host controller/CLI costs, excluding engines and Go containers; "
         "peaks are process lifetime, not independent per-cell peaks"},
        {"scenario_passed", scenario_passed},
        {"cleanup_errors", cleanup_errors}});
  if (primary)
    std::rethrow_exception(primary);
  require(cleanup_errors.empty(),
          "Mutable benchmark cleanup failed: " + cleanup_errors.dump());
  result["passed"] = true;
  save(current.root / "benchmark-result.json", result);
  return result;
}
void benchmark(Lab &lab, bool diagnostic) {
  auto trials = diagnostic ? 1 : bounded_setting("TRIALS", 3, 1, 10),
       warmup =
           diagnostic ? 2 : bounded_setting("ANALYTICS_WARMUP_S", 60, 0, 3600),
       duration = diagnostic
                      ? 10
                      : bounded_setting("ANALYTICS_DURATION_S", 300, 1, 3600);
  auto base = load(lab.results / "lab.json");
  verify_fixture(base, std::stoll(setting("ROWS", "1000000")));
  lab.guard_ready();
  auto rows = base.at("rows").get<int64_t>();
  auto maximum = rows / 200 * 100 - 1;
  auto pairs = bounded_setting(
      "MUTABLE_PAIRS", int(std::min<int64_t>(10000, maximum)), 1, int(maximum));
  Json input = Json::object();
  for (const auto &backend : backends)
    input[backend] = lab.reconcile(backend);
  require(input.at("cedar").at("seed_rows") ==
                  input.at("postgres").at("seed_rows") &&
              input.at("cedar").at("csv_sha256") ==
                  input.at("postgres").at("csv_sha256") &&
              input.at("cedar").at("csv_bytes") ==
                  input.at("postgres").at("csv_bytes"),
          "Immutable base fixtures differ between backends");
  auto batch = lab.results / "mutable-benchmark" / unique();
  directory(batch);
  auto owner = load(lab.results / "ownership.json");
  auto images = Json::parse(
      lab.run({"docker", "image", "inspect", owner.at("workload_image")}));
  Json database_images = Json::object();
  for (const auto &backend : backends)
    database_images[backend] = lab.container(backend).at("Image");
  Json config = {
      {"created_ns", now_ns()},
      {"trials", trials},
      {"warmup_s", warmup},
      {"duration_s", duration},
      {"rows", rows},
      {"input_fixture", input},
      {"pairs", pairs},
      {"rate", bounded_setting("RATE", 50, 1, 1000)},
      {"diagnostic_only", trials < 3 || warmup < 60 || duration < 300},
      {"base_generation", base.at("generation")},
      {"workload_image", images.at(0).at("Id")},
      {"database_images", database_images},
      {"source_sha256", source_hashes(lab.root)},
      {"backend_contract", load(lab.root / "config/mutable-contract.json")}};
#ifdef __APPLE__
  config["host_hardware"] =
      lab.run({"/usr/sbin/sysctl", "machdep.cpu.brand_string", "hw.memsize",
               "hw.physicalcpu", "hw.logicalcpu"});
#else
  config["host_hardware"] = {{"cpuinfo", read("/proc/cpuinfo")}};
#endif
  save(batch / "config.json", config);
  fs::path latest;
  fs::file_time_type stamp{};
  for (const auto &entry : fs::directory_iterator(lab.results)) {
    auto name = entry.path().filename().string();
    if (name.starts_with("environment-") && name.ends_with(".json") &&
        (latest.empty() || entry.last_write_time() > stamp)) {
      latest = entry.path();
      stamp = entry.last_write_time();
    }
  }
  require(!latest.empty(), "Missing environment capture");
  save(batch / "environment.json", load(latest));
  Json cells = Json::array();
  for (int trial = 1; trial <= trials; ++trial) {
    Args engines = backends;
    if (trial % 2 == 0)
      std::reverse(engines.begin(), engines.end());
    for (bool concurrent : trial % 2 ? std::vector<bool>{false, true}
                                     : std::vector<bool>{true, false})
      for (const auto &backend : engines) {
        cohort_identity(lab, config);
        cells.push_back(benchmark_cell(lab, backend, concurrent, trial, warmup,
                                       duration, pairs));
        cohort_identity(lab, config);
        require(cells.back().at("workload_image") ==
                    config.at("workload_image"),
                "Executed analytical image differs from cohort");
        save(batch / "results.json",
             {{"config", config},
              {"cells", cells},
              {"complete", cells.size() == size_t(trials * 4)},
              {"finalized", false}});
      }
  }
  lab.compose({"up", "--detach", "--wait", "cedar", "postgres"});
  save(batch / "results.json", {{"config", config},
                                {"cells", cells},
                                {"complete", true},
                                {"finalized", true}});
  std::cout << "Mutable cohort completed: " << batch << '\n';
}
} // namespace cedar::mutable_workload
