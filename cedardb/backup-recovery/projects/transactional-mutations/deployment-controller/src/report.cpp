#include "mutable.hpp"
#include <algorithm>
#include <cmath>
#include <iostream>
#include <tuple>
namespace cedar::mutable_workload {
fs::path historical_source(const fs::path &root, const std::string &name) {
  static const std::map<std::string, std::string> aliases = {
      {"control.py", "scripts/control.py"},
      {"resources.py", "scripts/resources.py"},
      {"report.py", "scripts/report.py"},
      {"contract.json", "config/contract.json"},
      {"mutable-contract.json", "config/mutable-contract.json"},
      {"mutable_lab.py",
       "projects/transactional-mutations/scripts/mutable_lab.py"},
      {"mutable_oracle.py",
       "projects/transactional-mutations/scripts/mutable_oracle.py"},
      {"mutable_benchmark.py",
       "projects/transactional-mutations/scripts/mutable_benchmark.py"},
      {"mutable_benchmark_report.py",
       "projects/transactional-mutations/scripts/mutable_benchmark_report.py"},
      {"htap.py", "projects/analytical-contention/scripts/htap.py"},
      {"htap_report.py",
       "projects/analytical-contention/scripts/htap_report.py"}};
  fs::path relative = name;
  require(!relative.is_absolute(), "Absolute runtime source path");
  for (const auto &part : relative)
    require(part != "..", "Runtime source path escapes lab");
  if (!fs::exists(root / relative) && aliases.contains(name))
    relative = aliases.at(name);
  auto path = fs::canonical(root / relative);
  auto base = fs::canonical(root);
  auto suffix = path.lexically_relative(base);
  require(!suffix.empty() && *suffix.begin() != ".." &&
              fs::is_regular_file(path),
          "Runtime source escapes lab or is not regular");
  return path;
}
void verify_sources(const fs::path &root, const Json &manifest) {
  require(manifest.is_object() && !manifest.empty(),
          "Missing tested runtime source manifest");
  for (const auto &[name, digest] : manifest.items())
    require(file_hash(historical_source(root, name)) ==
                digest.get<std::string>(),
            "Runtime source differs from tested source: " + name);
}
void cohort_gate(const Json &raw) {
  const auto &config = raw.at("config"), &cells = raw.at("cells");
  require(raw.value("complete", false) && raw.value("finalized", false) &&
              !config.at("diagnostic_only").get<bool>() &&
              config.at("rows").get<int64_t>() >= 1000000 &&
              config.at("trials").get<int>() >= 3 &&
              config.at("warmup_s").get<int>() >= 60 &&
              config.at("duration_s").get<int>() >= 300,
          "Require finalized million-row, three-trial sustained cohort");
  std::set<std::tuple<std::string, bool, int>> expected, actual;
  for (const auto &backend : backends)
    for (bool concurrent : {false, true})
      for (int trial = 1; trial <= config.at("trials").get<int>(); ++trial)
        expected.emplace(backend, concurrent, trial);
  for (const auto &cell : cells) {
    actual.emplace(cell.at("backend"), cell.at("concurrent"), cell.at("trial"));
    require(cell.at("passed") == true &&
                cell.at("workload_image") == config.at("workload_image"),
            "Failed cell or changed application image");
  }
  require(cells.size() == expected.size() && actual == expected,
          "Missing or duplicate matrix cells");
}
void verify_fresh_processes(const Json &cells, int trials) {
  for (const auto &backend : backends) {
    std::set<std::string> starts;
    size_t count = 0;
    for (const auto &cell : cells)
      if (cell.at("backend") == backend) {
        ++count;
        starts.insert(cell.at("database_started_at"));
      }
    require(count == size_t(trials * 2) && starts.size() == count,
            "Database process generation was reused across cells");
  }
}
Json compact_environment(const Json &value) {
  Json result = Json::object();
  for (const auto &key : Args{"created_ns", "disk_class", "kubernetes",
                              "topology", "source_revision"})
    result[key] = value.at(key);
  result["host"] = {{"system", value.at("host").at(0)},
                    {"kernel", value.at("host").at(2)},
                    {"architecture", value.at("host").at(4)}};
  for (const auto &key : Args{"ServerVersion", "KernelVersion", "Architecture",
                              "NCPU", "MemTotal", "Driver", "CgroupVersion"})
    result["docker"][key] = value.at("docker_info").at(key);
  for (const auto &[backend, records] : value.at("versions").items()) {
    result["versions"][backend] = Json::array();
    for (const auto &row : records)
      if (row.is_array())
        result["versions"][backend].push_back(row);
  }
  for (const auto &[backend, info] : value.at("images_and_limits").items()) {
    const auto &h = info.at("HostConfig"), &c = info.at("Config");
    Json selected = {{"image_id", info.at("Image")},
                     {"image_reference", c.at("Image")},
                     {"cpus", h.at("NanoCpus").get<double>() / 1e9},
                     {"memory_limit_bytes", h.at("Memory")},
                     {"memory_swap_limit_bytes", h.at("MemorySwap")},
                     {"command", c.at("Cmd")},
                     {"entrypoint", c.at("Entrypoint")},
                     {"tuning_environment", Json::object()},
                     {"storage", Json::array()}};
    for (const auto &row : c.at("Env")) {
      auto text = row.get<std::string>();
      auto split = text.find('=');
      auto key = text.substr(0, split);
      if (split != std::string::npos &&
          (key == "PARALLEL" || key == "BUFFERSIZE" || key == "WORKMEMSIZE"))
        selected["tuning_environment"][key] = text.substr(split + 1);
    }
    for (const auto &mount : info.at("Mounts"))
      selected["storage"].push_back({{"type", mount.at("Type")},
                                     {"destination", mount.at("Destination")},
                                     {"read_write", mount.at("RW")}});
    result["databases"][backend] = selected;
  }
  result["scope"] =
      "Selected environment/version/limit fields. The cohort config contains "
      "actual hardware, mutable contract and runtime source hashes; full "
      "inspection dumps remain in the ignored environment artifact. Source "
      "revision here is the initial capture revision, not a substitute for the "
      "cohort's tested file hashes.";
  return result;
}
Json operation_timings(const Json &events) {
  std::set<std::string> operations;
  for (const auto &event : events)
    if (event.at("kind") != "intent")
      operations.insert(event.at("operation"));
  Json output = Json::object();
  for (const auto &operation : operations)
    for (const auto &kind : Args{"ok", "fail", "ambiguous", "mismatch"}) {
      std::map<std::string, std::vector<double>> stages;
      for (const auto &event : events)
        if (event.at("kind") == kind && event.at("operation") == operation) {
          stages["request"].push_back(event.at("elapsed_ns").get<double>());
          const auto stages_ns = event.value("stage_ns", Json::object());
          for (const auto &[stage, value] : stages_ns.items())
            stages[stage].push_back(value.get<double>());
        }
      output[operation][kind] = Json::object();
      for (auto &[stage, values] : stages) {
        double total = 0;
        for (double value : values)
          total += value;
        output[operation][kind][stage] = {
            {"count", values.size()},
            {"mean_ms", total / values.size() / 1e6},
            {"p50_ms", median(values) / 1e6},
            {"p95_ms", percentile(values, 0.95) / 1e6},
            {"p99_ms", percentile(values, 0.99) / 1e6},
            {"p999_ms", values.size() >= 10000
                            ? Json(percentile(values, 0.999) / 1e6)
                            : Json(nullptr)}};
      }
    }
  return output;
}
namespace {
fs::path owned_case(Lab &lab, const std::string &identity) {
  require(identity.size() == 32 && identity.find_first_not_of(
                                       "0123456789abcdef") == std::string::npos,
          "Invalid mutable case identity");
  auto path = fs::canonical(lab.results / "mutable" / identity),
       base = fs::canonical(lab.results / "mutable");
  require(path.parent_path() == base, "Mutable case escapes example");
  return path;
}
void matching_proof(const Json &observed, Json recorded) {
  recorded.erase("compression");
  require(observed == recorded, "Full body/receipt/history proof differs");
}
void clean_actor(const Json &info, const Json &config) {
  const auto &h = info.at("HostConfig");
  require(info.at("State").at("Running") == false &&
              info.at("State").at("ExitCode") == 0 &&
              info.at("Image") == config.at("workload_image") &&
              h.at("NanoCpus") == 1000000000LL &&
              h.at("Memory") == 512 * 1024 * 1024 &&
              h.at("MemorySwap") == 512 * 1024 * 1024,
          "Application exit/image/budget differs");
}
Json process_record(const Json &records) {
  Json selected = Json::array();
  for (const auto &r : records)
    if (r.value("kind", "") == "process-resources")
      selected.push_back(r);
  require(selected.size() == 1,
          "Missing unique native application resource counters");
  return selected[0];
}
} // namespace
bool resource_epochs(const Json &samples) {
  for (const auto &sample : samples) {
    if (sample.contains("stats") &&
        (!sample.contains("epoch") || !sample.at("epoch").is_string() ||
         sample.at("epoch").get<std::string>().empty() ||
         !sample.contains("container") || !sample.at("container").is_string() ||
         sample.at("container").get<std::string>().empty()))
      return false;
    if (sample.contains("disk") && sample.at("disk").is_object() &&
        sample.at("disk").contains("native_io") &&
        (!sample.at("disk").contains("epoch") ||
         !sample.at("disk").at("epoch").is_string() ||
         sample.at("disk").at("epoch").get<std::string>().empty()))
      return false;
  }
  return true;
}
Json verify_cell(Lab &lab, const Json &cell, const Json &config,
                 bool require_epochs) {
  auto root = owned_case(lab, cell.at("identity"));
  require(!fs::exists(root / "failure.json") &&
              !fs::exists(root / "invalidated.json"),
          "Failed evidence cannot qualify");
  require(
      load(root / "benchmark-result.json") == cell &&
          load(root / "cleanup.json").at("schema_dropped_after_verification") ==
              true,
      "Cell result/cleanup differs from cohort");
  auto source = load(root / "config.json");
  for (const auto &key : Args{"rows", "pairs", "warmup_s", "duration_s"})
    require(source.at(key) == config.at(key), "Case fixture/window differs");
  require(source.at("generation") == config.at("base_generation"),
          "Case fixture generation differs");
  for (const auto &[name, digest] : source.at("source_sha256").items())
    require(config.at("source_sha256").contains(name) &&
                config.at("source_sha256").at(name) == digest,
            "Case source differs from cohort");
  bool concurrent = cell.at("concurrent");
  matching_proof(
      replay(root, config.at("rows"), config.at("pairs"), concurrent),
      cell.at("verification"));
  auto records = journal(root / "analytics.log", false, analytics_capture_limit);
  auto clock = analytical::verify_query_evidence(records, cell.at("query"),
                                                 config.at("warmup_s"),
                                                 config.at("duration_s"));
  int64_t start = 0, end = 0;
  for (const auto &r : records) {
    if (r.value("kind", "") == "analytic-query")
      require(r.at("seed_rows") == config.at("rows") &&
                  r.at("verified_groups") == 100,
              "Query input/oracle differs");
    if (r.value("kind", "") == "phase-start" &&
        r.value("phase", "") == "measurement")
      start = r.at("started_ns");
    if (r.value("kind", "") == "phase-end" &&
        r.value("phase", "") == "measurement")
      end = r.at("ended_ns");
  }
  require(end > start, "Missing measurement phase");
  auto samples = journal(root / "analytics-resources.jsonl");
  bool epochs = resource_epochs(samples);
  require(!require_epochs || epochs,
          "New resource qualification lacks native epochs; historical "
          "arithmetic is diagnostic only");
  std::map<std::string, double> cpu_observed_seconds;
  auto measured = summarize_records(measured_samples(samples, start, end),
                                    &cpu_observed_seconds);
  require(measured == cell.at("measurement_resources"),
          "Resource summary differs from raw samples");
  std::set<std::string> expected{cell.at("backend"), "analytics"}, actual;
  if (concurrent)
    expected.insert({"writer", "reader"});
  for (const auto &[role, metrics] : measured.items()) {
    actual.insert(role);
    require(
        !metrics.at("observed_cpu_core_seconds").is_null() &&
            !metrics.at("sampled_charged_memory_bytes_min_mean_max").is_null(),
        "CPU/memory coverage incomplete");
  }
  require(actual == expected, "Resource roles differ");
  for (const auto &suffix : Args{"read_bytes", "write_bytes", "read_operations",
                                 "write_operations"}) {
    bool found = false;
    for (const auto &[name, value] :
         measured.at(cell.at("backend").get<std::string>())
             .at("io_and_network")
             .items())
      if (name.starts_with("native_block_") && name.ends_with(suffix) &&
          value.at("observed_seconds").get<double>() > 0)
        found = true;
    require(found, "Native disk-byte/IOPS coverage incomplete");
  }
  auto controls = load(root / "negative-controls.json");
  Json selected = Json::array();
  for (const auto &r : controls)
    if (r.value("kind", "") == "mutable-negative-controls")
      selected.push_back(r);
  require(selected.size() == 1 && selected[0].at("passed") == true,
          "Native transactional controls missing");
  Json actors = Json::object();
  for (const auto &role : expected)
    if (role != cell.at("backend").get<std::string>()) {
      clean_actor(load(root / (role == "analytics" ? "analytics-final.json"
                                                   : role + "-stopped.json")),
                  config);
      auto native = process_record(
          role == "analytics" ? records : journal(root / (role + ".log")));
      actors[role]["process_resources"] = native;
      auto io = parse_native_io(native.at("io.stat"));
      double lifetime = native.at("main_wall_seconds");
      require(lifetime > 0, "Invalid actor main lifetime");
      Json devices = Json::object();
      for (const auto &[device, values] : io.items()) {
        Json rates = Json::object();
        for (const auto &[key, value] : values.items())
          rates[key] = value.get<double>() / lifetime;
        devices[device] = {{"cumulative", values},
                           {"per_main_wall_second", rates}};
      }
      actors[role]["lifetime_native_io"] = {
          {"devices", devices},
          {"scope",
           "Final native cgroup counters divided by main monotonic duration, "
           "including warmup/recovery/connection close. This is a lifetime "
           "observation, not measurement-phase IO. Empty devices mean no "
           "counters exposed, not proven zero traffic. Disk IO latency/queue "
           "depth unavailable. Witness bind-mount IO can be accounted outside "
           "the actor cgroup."}};
      if (role != "analytics") {
        auto events = journal(root / (role + ".jsonl"));
        Json completed = Json::array(), window = Json::array();
        for (const auto &e : events)
          if (e.value("ended_ns", int64_t{}) <= end) {
            completed.push_back(e);
            if (e.at("kind") != "intent" &&
                start <= e.at("started_ns").get<int64_t>() &&
                e.at("started_ns").get<int64_t>() < end)
              window.push_back(e);
          }
        auto live = live_summary(completed, start, end,
                                 cell.at("query").at("measured_seconds"));
        int64_t total = 0;
        for (const auto &metric : live)
          total += metric.at("count").get<int64_t>();
        auto ok = live.at("ok").at("count").get<int64_t>();
        require(live == cell.at("live_workload").at(role) && ok >= 5 &&
                    double(ok) / std::max<int64_t>(total, 1) >= 0.95,
                "Live success-rate evidence differs or fails");
        actors[role]["measurement_operations"] = operation_timings(window);
        if (role == "writer")
          for (const auto &op : Args{"paired-update", "delete-reinsert"})
            require(
                actors[role]["measurement_operations"].contains(op) &&
                    !actors[role]["measurement_operations"][op]["ok"].empty(),
                "Declared mutation type never succeeded");
      }
    }
  Json normalized = cell;
  auto started =
      cell.at("native_before").at("container").at("State").at("StartedAt");
  for (const auto &name :
       Args{"native_before", "native_initialized", "native_after"}) {
    const auto &native = cell.at(name);
    require(native.at("container").at("State").at("StartedAt") == started,
            "Database process generation changed inside cell");
    normalized[name] = native_values(native);
    normalized[name].erase("pid1_status");
    require(normalized[name].at("cpus") == 4 &&
                normalized[name].at("memory_limit_bytes") ==
                    6LL * 1024 * 1024 * 1024 &&
                native.at("container").at("HostConfig").at("MemorySwap") ==
                    6LL * 1024 * 1024 * 1024 &&
                normalized[name].at("image_id") ==
                    config.at("database_images")
                        .at(cell.at("backend").get<std::string>()),
            "Database image/budget differs");
  }
  auto stopped = load(root / "completed-backend-stopped.json");
  require(stopped.at("State").at("Running") == false &&
              stopped.at("State").at("ExitCode") == 0 &&
              stopped.at("State").at("StartedAt") == started,
          "Database did not stop cleanly after verification");
  normalized["actors"] = actors;
  normalized["resource_epoch_validation"] = {
      {"native_epochs_available", epochs},
      {"scope",
       epochs ? "Native epoch identities present; reducer excludes "
                "changed/unavailable intervals"
              : "Historical epoch identity unavailable. Original arithmetic "
                "retained for numeric replay only; it cannot establish reset "
                "exclusion or CPU/I/O/resource winners."}};
  normalized["database_started_at"] = started;
  normalized["db_cpu_query_coverage"] = analytical::cpu_query_coverage(
      cell.at("query"), cpu_observed_seconds.at(cell.at("backend")));
  normalized["clock_audit"] = clock;
  normalized["controller"] = load(root / "controller.json");
  normalized["raw_result_sha256"] = file_hash(root / "benchmark-result.json");
  normalized["planner_observations"] = Json::array();
  std::vector<fs::path> planner_paths;
  for (const auto &entry : fs::directory_iterator(root)) {
    auto name = entry.path().filename().string();
    if (name.starts_with("postgres-statistics-") && name.ends_with(".json"))
      planner_paths.push_back(entry.path());
  }
  std::sort(planner_paths.begin(), planner_paths.end());
  for (const auto &path : planner_paths)
    normalized["planner_observations"].push_back(
        {{"source_file", path.lexically_relative(lab.root).generic_string()},
         {"sha256", file_hash(path)},
         {"observation", load(path)}});
  std::vector<double> times;
  for (const auto &r : records)
    if (r.value("kind", "") == "analytic-query" &&
        r.value("phase", "") == "measurement")
      times.push_back(r.at("query_fetch_ms"));
  normalized["query_p999_ms"] =
      times.size() >= 10000 ? Json(percentile(times, 0.999)) : Json(nullptr);
  require(normalized.at("controller").at("cleanup_errors").empty() &&
              normalized.at("controller").at("scenario_passed") == true,
          "Controller scenario/cleanup failed");
  return normalized;
}
Json functional_prerequisites(Lab &lab, const Json &config,
                              bool require_complete_source) {
  std::map<std::pair<std::string, bool>, Json> selected;
  std::vector<std::pair<std::string, bool>> order;
  std::vector<fs::path> paths;
  if (fs::exists(lab.results / "mutable"))
    for (const auto &entry : fs::directory_iterator(lab.results / "mutable"))
      if (fs::exists(entry.path() / "config.json"))
        paths.push_back(entry.path() / "config.json");
  std::sort(paths.begin(), paths.end(), [](const auto &a, const auto &b) {
    return fs::last_write_time(a) < fs::last_write_time(b);
  });
  for (const auto &path : paths) {
    auto current = load(path);
    if (current.at("generation") != config.at("base_generation") ||
        current.contains("concurrent") ||
        current.at("rows") != config.at("rows"))
      continue;
    bool matching = true;
    for (const auto &[name, digest] : current.at("source_sha256").items())
      if (!config.at("source_sha256").contains(name) ||
          config.at("source_sha256").at(name) != digest)
        matching = false;
    if (!matching)
      continue;
    require(!require_complete_source ||
                current.at("source_sha256") == config.at("source_sha256"),
            "Current functional prerequisite source manifest is incomplete");
    auto root = path.parent_path();
    require(!fs::exists(root / "failure.json") &&
                !fs::exists(root / "invalidated.json"),
            "Current-generation functional prerequisite failed");
    require(fs::exists(root / "result.json"),
            "Current-generation functional prerequisite incomplete");
    auto result = load(root / "result.json");
    require(result.at("passed") == true,
            "Current-generation functional prerequisite failed");
    require(
        load(root / "cleanup.json").at("schema_dropped_after_verification") ==
            true,
        "Functional cleanup missing");
    matching_proof(replay(root, current.at("rows"), current.at("pairs"), true),
                   result.at("proof"));
    for (const auto &role : Args{"writer", "reader"}) {
      auto actor = load(root / (role + "-stopped.json"));
      require(actor.at("State").at("Running") == false &&
                  actor.at("State").at("ExitCode") == 0 &&
                  actor.at("Image") == config.at("workload_image"),
              "Functional application exit/image differs");
    }
    bool crash = result.at("crash");
    if (crash) {
      auto dead = load(root / "killed.json");
      require(dead.at("State").at("Running") == false &&
                  dead.at("State").at("ExitCode") == 137,
              "Functional SIGKILL not proven");
    }
    auto native = native_values(result.at("native_after"));
    native.erase("pid1_status");
    const auto key = std::pair{current.at("backend").get<std::string>(), crash};
    if (!selected.contains(key))
      order.push_back(key);
    selected[key] = {{"identity", current.at("identity")},
                     {"backend", current.at("backend")},
                     {"crash", crash},
                     {"proof", result.at("proof")},
                     {"phases", result.at("phases")},
                     {"resources", result.at("resources")},
                     {"native_after", native},
                     {"raw_result_sha256", file_hash(root / "result.json")}};
  }
  require(selected.size() == 4, "Require healthy and SIGKILL million-row "
                                "prerequisites on tested source/image");
  Json result = Json::array();
  for (const auto &key : order)
    result.push_back(selected.at(key));
  return result;
}
Json curate_files(const fs::path &root, const fs::path &selected_folder,
                  bool check_current_source) {
  Lab lab(root, false);
  auto folder = fs::canonical(selected_folder),
       base = fs::canonical(lab.results / "mutable-benchmark");
  require(folder.parent_path() == base, "Select example-owned cohort");
  auto raw = load(folder / "results.json");
  cohort_gate(raw);
  auto config = raw.at("config");
  if (check_current_source) {
    require(config.at("source_sha256") == source_hashes(lab.root),
            "Current cohort source manifest is incomplete or changed");
    verify_sources(lab.root, config.at("source_sha256"));
  }
  Json cells = Json::array();
  for (const auto &cell : raw.at("cells"))
    cells.push_back(verify_cell(lab, cell, config, check_current_source));
  verify_fresh_processes(cells, config.at("trials"));
  auto prerequisites =
      functional_prerequisites(lab, config, check_current_source);
  Json summaries = Json::array();
  for (const auto &backend : backends)
    for (bool concurrent : {false, true}) {
      std::vector<double> rates, p50, p99, cpu, memory;
      for (const auto &cell : cells)
        if (cell.at("backend") == backend &&
            cell.at("concurrent") == concurrent) {
          rates.push_back(cell.at("query").at("queries_per_second"));
          p50.push_back(cell.at("query").at("p50_ms"));
          p99.push_back(cell.at("query").at("p99_ms"));
          if (!check_current_source)
            cpu.push_back(cell.at("measurement_resources")
                              .at(backend)
                              .at("observed_cpu_core_seconds")
                              .get<double>() /
                          cell.at("query").at("queries").get<double>());
          memory.push_back(cell.at("measurement_resources")
                               .at(backend)
                               .at("sampled_charged_memory_bytes_min_mean_max")
                               .at(1));
        }
      std::sort(rates.begin(), rates.end());
      auto quartile = [&](double q) {
        auto position = (rates.size() - 1) * q;
        auto index = size_t(position);
        auto high = std::min(index + 1, rates.size() - 1);
        return rates[index] + (rates[high] - rates[index]) * (position - index);
      };
      summaries.push_back(
          {{"backend", backend},
           {"concurrent", concurrent},
           {"queries_per_second_median", median(rates)},
           {"queries_per_second_min", rates.front()},
           {"queries_per_second_max", rates.back()},
           {"queries_per_second_iqr", quartile(.75) - quartile(.25)},
           {"median_trial_p50_ms", median(p50)},
           {"median_trial_p99_ms", median(p99)},
           {"median_observed_db_cpu_core_seconds_per_query",
            check_current_source ? Json(nullptr) : Json(median(cpu))},
           {"median_sampled_db_mean_memory_bytes", median(memory)}});
    }
  auto comparisons =
      analytical::workload_comparisons(summaries, !check_current_source);
  Json report = {
      {"passed", check_current_source},
      {"historical_read_only_replay", !check_current_source},
      {"published_at_ns", now_ns()},
      {"replay_tooling_source_sha256", source_hashes(lab.root)},
      {"source_directory",
       folder.lexically_relative(lab.root).generic_string()},
      {"config", config},
      {"environment", compact_environment(load(folder / "environment.json"))},
      {"raw_environment_sha256", file_hash(folder / "environment.json")},
      {"cells", cells},
      {"functional_prerequisites", prerequisites},
      {"summaries", summaries},
      {"workload_comparisons", comparisons.at("workload_comparisons")},
      {"concurrency_impact", comparisons.at("concurrency_impact")},
      {"statistics_preparation",
       "No explicit ANALYZE is issued; native automatic statistics remain "
       "enabled. Retained catalog/EXPLAIN probes retain their own "
       "source/timing and resource evidence. No optimal-engine-preparation "
       "claim."},
      {"scope",
       "Single-node warm-query ticker-paced one-writer/one-reader HTAP. Fresh "
       "database process and schema, retained base volumes and OS caches. "
       "Median independent trial summaries, not pooled percentiles; sampled "
       "CPU excludes unsampled edges and native block I/O is per-device "
       "VM/cgroup accounting, not physical disk latency. No saturation, "
       "serializability, independent-host durability or universal ranking."}};
  bool epochs = true;
  for (const auto &cell : cells)
    epochs = epochs && cell.at("resource_epoch_validation")
                           .at("native_epochs_available")
                           .get<bool>();
  report["resource_epoch_validation"] = {
      {"native_epochs_available", epochs},
      {"resource_ranking_qualified", check_current_source && epochs},
      {"scope", epochs ? "Native resource epochs are present"
                       : "Historical decreases-only arithmetic preserved, not "
                         "qualified CPU/I/O/resource winners"}};
  return report;
}
void publish(Lab &lab, const fs::path &selected_folder) {
  auto report = curate_files(lab.root, selected_folder, true);
  const auto &summaries = report.at("summaries");
  save(lab.root / "projects/transactional-mutations/reports/"
                  "CPP_MUTABLE_BENCHMARK_RESULTS.json",
       report);
  Args headings{"Backend",
                "Live mutations/readers",
                "Queries/s median (min / max)",
                "Trial p50 / p99 median ms",
                "DB sampled mean memory bytes"};
  std::vector<Args> rows;
  for (const auto &s : summaries)
    rows.push_back(
        {s.at("backend"), s.at("concurrent").dump(),
         s.at("queries_per_second_median").dump() + " (" +
             s.at("queries_per_second_min").dump() + " / " +
             s.at("queries_per_second_max").dump() + ")",
         s.at("median_trial_p50_ms").dump() + " / " +
             s.at("median_trial_p99_ms").dump(),
         s.at("median_sampled_db_mean_memory_bytes").dump()});
  replace(
      lab.root /
          "projects/transactional-mutations/docs/CPP_MUTABLE_BENCHMARK.md",
      "# Sustained mutable-order analytical comparison\n\n" +
          report.at("scope").get<std::string>() + "\n\n" +
          table(headings, rows) +
          "\nFull per-cell body/receipt/history, operation timings, resource "
          "coverage, native I/O, storage and compression evidence is in "
          "[CPP_MUTABLE_BENCHMARK_RESULTS.json](../reports/"
          "CPP_MUTABLE_BENCHMARK_RESULTS.json). Configured limits are not "
          "utilization; CSV gzip is not native compression. CPU/query has "
          "no qualified ranking because CPU deltas and query counts cover "
          "different intervals.\n");
}
void verify_archives(Lab &lab) {
  if (!fs::exists(lab.results / "lab.json"))
    return;
  auto base = load(lab.results / "lab.json");
  auto generation = base.at("generation");
  if (!fs::exists(lab.results / "mutable"))
    return;
  Json checked = Json::array();
  for (const auto &entry : fs::directory_iterator(lab.results / "mutable"))
    if (fs::exists(entry.path() / "config.json")) {
      auto config = load(entry.path() / "config.json");
      if (config.at("generation") != generation)
        continue;
      auto archive = entry.path() / "pre-teardown-archive.json";
      require(
          fs::exists(entry.path() / "cleanup.json") || fs::exists(archive),
          "Mutable state needs a verified archive before storage deletion: " +
              entry.path().filename().string());
      auto proof =
          replay_exports(entry.path(), config.at("rows"), config.at("pairs"),
                         false, fs::exists(archive) ? "pre-teardown-" : "");
      if (fs::exists(archive))
        require(proof == load(archive).at("proof"),
                "Mutable archive proof changed");
      checked.push_back(
          {{"identity", entry.path().filename().string()},
           {"proof", proof},
           {"scope",
            "Final data/receipt/writer-witness preservation only; historical "
            "reader formats and failed verdicts are not requalified"},
           {"failed_verdict_preserved",
            fs::exists(entry.path() / "failure.json") ||
                fs::exists(entry.path() / "invalidated.json")}});
    }
  save(lab.results / "generations" / generation.get<std::string>() /
           "mutable-teardown-audit.json",
       {{"cases", checked}});
}
Json functional_group_metadata(const Json &cases, const Json &diagnostic,
                               const Json &current_sources,
                               const std::string &workload_image) {
  require(cases.is_array() && cases.size() == 4,
          "Functional report requires four cases");
  require(current_sources.is_object() && !current_sources.empty() &&
              diagnostic.at("source_sha256") == current_sources,
          "Diagnostic source manifest is incomplete or differs from current "
          "source");
  require(!workload_image.empty() &&
              diagnostic.at("workload_image") == Json(workload_image),
          "Functional and diagnostic workload images differ");
  std::set<std::string> generations;
  std::set<int64_t> rows;
  for (const auto &cell : cases) {
    const auto &config = cell.at("config");
    require(config.at("rows").is_number_integer(),
            "Functional seed row count must be an integer");
    require(config.at("source_sha256") == current_sources,
            "Functional source manifest is incomplete or differs from current "
            "source");
    generations.insert(config.at("generation").get<std::string>());
    rows.insert(config.at("rows").get<int64_t>());
    const auto &observed_image =
        cell.at("native_after").at("image_id").get_ref<const std::string &>();
    const auto &declared_image = diagnostic.at("database_images")
                                     .at(cell.at("backend").get<std::string>())
                                     .get_ref<const std::string &>();
    require(!observed_image.empty() && observed_image == declared_image,
            "Functional and diagnostic database images differ");
  }
  require(generations.size() == 1 && !generations.begin()->empty(),
          "Functional cases require one declared fixture generation");
  require(rows.size() == 1 && *rows.begin() > 0 &&
              diagnostic.at("rows").is_number_integer() &&
              diagnostic.at("rows") == *rows.begin(),
          "Functional and diagnostic seed row counts differ");
  auto generation = diagnostic.at("base_generation").get<std::string>();
  require(!generation.empty(), "Diagnostic fixture generation is missing");
  return {{"functional_generation", *generations.begin()},
          {"diagnostic_generation", generation},
          {"same_fixture_generation", generation == *generations.begin()},
          {"seed_rows_per_backend", *rows.begin()},
          {"workload_image", workload_image},
          {"scope",
           "Separate functional/recovery and benchmark-harness diagnostic "
           "groups on matched source, seed size and image identities. Pair "
           "windows and traffic remain per-case settings. Generation agreement "
           "does not establish identical whole-base contents or uninterrupted "
           "fixture continuity. This is not comparative performance or a "
           "same-generation sustained-benchmark prerequisite qualification."}};
}
Json functional_report(Lab &lab, const std::vector<fs::path> &paths,
                       const fs::path &diagnostic,
                       const std::vector<fs::path> &failed) {
  Json cases = Json::array();
  std::set<std::pair<std::string, bool>> coverage;
  std::set<std::string> images;
  const auto current_sources = source_hashes(lab.root);
  auto owned = fs::canonical(lab.results / "mutable");
  for (const auto &path : paths) {
    require(fs::is_directory(fs::symlink_status(path)),
            "Functional case must be a real directory");
    auto root = fs::canonical(path);
    require(root.parent_path() == owned, "Select example-owned mutable case");
    auto config = load(root / "config.json"),
         result = load(root / "result.json");
    require(result.at("passed") == true && !fs::exists(root / "failure.json") &&
                !fs::exists(root / "invalidated.json"),
            "Case failed or was invalidated");
    require(
        load(root / "cleanup.json").at("schema_dropped_after_verification") ==
            true,
        "Case cleanup incomplete");
    require(config.at("source_sha256") == current_sources,
            "Current functional source manifest is incomplete or changed");
    verify_sources(lab.root, config.at("source_sha256"));
    matching_proof(replay(root, config.at("rows"), config.at("pairs"), true),
                   result.at("proof"));
    auto key = std::pair{config.at("backend").get<std::string>(),
                         result.at("crash").get<bool>()};
    require(coverage.insert(key).second, "Duplicate qualification cell");
    Json actors = Json::object();
    for (const auto &role : Args{"writer", "reader"}) {
      auto info = load(root / (role + "-stopped.json"));
      require(info.at("State").at("Running") == false &&
                  info.at("State").at("ExitCode") == 0,
              "Actor did not exit cleanly");
      const auto &h = info.at("HostConfig");
      require(h.at("NanoCpus") == 1000000000LL &&
                  h.at("Memory") == 512 * 1024 * 1024 &&
                  h.at("MemorySwap") == 512 * 1024 * 1024,
              "Actor budget differs");
      images.insert(info.at("Image"));
      auto records = journal(root / (role + ".log"));
      auto native = process_record(records);
      auto events = journal(root / (role + ".jsonl"));
      std::set<std::string> operations;
      for (const auto &event : events)
        if (event.at("kind") != "intent")
          operations.insert(event.value("operation", ""));
      Json summaries = Json::object();
      for (const auto &operation : operations) {
        Json selected = Json::array();
        int64_t start = INT64_MAX, end = 0;
        for (const auto &event : events)
          if (event.at("kind") != "intent" &&
              event.value("operation", "") == operation) {
            selected.push_back(event);
            start = std::min(start, event.at("started_ns").get<int64_t>());
            end = std::max(end, event.at("ended_ns").get<int64_t>());
          }
        summaries[operation] = phase_summary(selected, start, end);
      }
      actors[role] = {{"native_process", native}, {"operations", summaries}};
    }
    for (const auto &operation : Args{"paired-update", "delete-reinsert"})
      require(actors.at("writer").at("operations").contains(operation) &&
                  actors.at("writer")
                          .at("operations")
                          .at(operation)
                          .at("ok")
                          .at("count")
                          .get<int64_t>() > 0,
              "Declared mutation operation never succeeded");
    if (key.second) {
      auto dead = load(root / "killed.json");
      require(dead.at("State").at("Running") == false &&
                  dead.at("State").at("ExitCode") == 137,
              "Missing native crash proof");
    }
    Json controls = Json::array();
    for (const auto &record : load(root / "negative-controls.json"))
      if (record.value("kind", "") == "mutable-negative-controls")
        controls.push_back(record);
    require(controls.size() == 1 && controls[0].at("passed") == true,
            "Native read-only/rollback controls missing");
    cases.push_back({{"source_directory",
                      root.lexically_relative(lab.root).generic_string()},
                     {"config", config},
                     {"backend", key.first},
                     {"crash", key.second},
                     {"proof", result.at("proof")},
                     {"phases", result.at("phases")},
                     {"resources", result.at("resources")},
                     {"actors", actors},
                     {"native_after", native_values(result.at("native_after"))},
                     {"native_controls", controls[0]},
                     {"raw_result_sha256", file_hash(root / "result.json")}});
  }
  std::set<std::pair<std::string, bool>> expected;
  for (const auto &backend : backends)
    for (bool crash : {false, true})
      expected.emplace(backend, crash);
  require(coverage == expected && images.size() == 1,
          "Require healthy and crash case per backend on one workload image");
  require(fs::is_directory(fs::symlink_status(diagnostic)),
          "Diagnostic cohort must be a real directory");
  auto cohort = fs::canonical(diagnostic);
  require(cohort.parent_path() ==
              fs::canonical(lab.results / "mutable-benchmark"),
          "Select owned diagnostic cohort");
  auto raw = load(cohort / "results.json");
  require(raw.value("finalized", false) && raw.at("complete") == true &&
              raw.at("config").at("diagnostic_only") == true,
          "Checkpoint accepts completed short diagnostic only, not comparative "
          "benchmark claims");
  auto groups = functional_group_metadata(cases, raw.at("config"),
                                          current_sources, *images.begin());
  std::set<std::pair<std::string, bool>> cells;
  Json diagnostic_cells = Json::array();
  for (const auto &cell : raw.at("cells")) {
    require(cell.at("passed") == true, "Diagnostic cell failed");
    require(cells.emplace(cell.at("backend"), cell.at("concurrent")).second,
            "Duplicate diagnostic matrix cell");
    const auto source =
        load(owned_case(lab, cell.at("identity")) / "config.json");
    require(source.at("source_sha256") == current_sources,
            "Diagnostic cell source manifest is incomplete or changed");
    diagnostic_cells.push_back(verify_cell(lab, cell, raw.at("config"), true));
  }
  require(cells == expected && raw.at("cells").size() == 4,
          "Diagnostic matrix incomplete");
  verify_sources(lab.root, raw.at("config").at("source_sha256"));
  Json failures = Json::object();
  for (const auto &path : failed) {
    require(fs::is_directory(fs::symlink_status(path)),
            "Preserved failure must be a real directory");
    auto root = fs::canonical(path);
    require(root.parent_path() == owned,
            "Select owned failed/invalidated mutable case");
    Json record;
    if (fs::exists(root / "failure.json")) {
      record = {{"status", "FAILED"}, {"result", load(root / "failure.json")}};
      if (fs::exists(root / "diagnosis.json"))
        record["diagnosis"] = load(root / "diagnosis.json");
    } else {
      require(fs::exists(root / "invalidated.json"),
              "Historical failure lacks failed/invalidated receipt");
      record = {{"status", "INVALIDATED"},
                {"result", load(root / "invalidated.json")}};
    }
    failures[root.lexically_relative(lab.root).generic_string()] = record;
  }
  return {{"scope", "Functional/recovery qualification and short four-cell "
                    "benchmark-harness diagnostic, not sustained million-row "
                    "or comparative performance qualification"},
          {"workload_image", *images.begin()},
          {"fixture_relationship", groups},
          {"cases", cases},
          {"diagnostic_cohort",
           {{"source_directory",
             cohort.lexically_relative(lab.root).generic_string()},
            {"config", raw.at("config")},
            {"cells", diagnostic_cells},
            {"raw_result_sha256", file_hash(cohort / "results.json")}}},
          {"sustained_million_row_comparison",
           "PENDING: 3 trials per backend/traffic condition, 60s warmup and "
           ">=300s measurement"},
          {"preserved_failures", failures},
          {"limits",
           Args{"single Docker VM, no HA/power-loss/independent-disk proof",
                "one writer, no multi-writer conflict qualification",
                "whole-store bytes include immutable base and retained "
                "prototype-failure schema",
                "resource counter reset intervals excluded; CPU is not "
                "complete across crash",
                "PID 1 RSS is not whole-database memory; use cgroups",
                "native cold-data compression and CSV gzip are separate",
                "block I/O is VM/kernel accounting; physical latency/queue "
                "depth unavailable",
                "snapshot reads combine recent and historical resident rows, "
                "not isolated hot/warm/cold benchmarks"}},
          {"publisher_source_sha256", current_sources}};
}
} // namespace cedar::mutable_workload
