#include "analysis.hpp"
#include <algorithm>
#include <cmath>
#include <ctime>
#include <iomanip>
#include <iostream>
#include <sstream>
#include <tuple>

namespace cedar::analytical {
namespace {
bool near(double a, double b) {
  return std::abs(a - b) <= 1e-12 * std::max(std::abs(a), std::abs(b));
}
double quartile(std::vector<double> values, int rank) {
  require(values.size() >= 2, "quartiles need repeated trials");
  std::sort(values.begin(), values.end());
  auto position = std::size_t(rank) * (values.size() - 1);
  auto index = position / 4;
  auto delta = position % 4;
  return (values[index] * double(4 - delta) +
          values[std::min(index + 1, values.size() - 1)] * double(delta)) /
         4;
}
fs::path owned_directory(const fs::path &base, const std::string &name) {
  require(!name.empty() && name != "." && name != ".." &&
              fs::path(name).filename() == fs::path(name),
          "invalid owned evidence identity");
  require(fs::is_directory(fs::symlink_status(base)) &&
              fs::canonical(base) == base,
          "evidence namespace is linked or outside lab");
  auto path = base / name;
  require(fs::is_directory(fs::symlink_status(path)) &&
              fs::canonical(path).parent_path() == base,
          "evidence directory is linked or outside lab");
  return path;
}
std::string date_utc() {
  std::time_t now = std::time(nullptr);
  std::tm value{};
  require(gmtime_r(&now, &value) != nullptr, "UTC timestamp unavailable");
  std::ostringstream out;
  out << std::put_time(&value, "%Y-%m-%dT%H:%M:%SZ");
  return out.str();
}
std::string number(double value, int precision) {
  std::ostringstream out;
  out << std::fixed << std::setprecision(precision) << value;
  return out.str();
}
} // namespace
Json cpu_query_coverage(const Json &query, double observed_seconds) {
  double measured_seconds = query.at("measured_seconds");
  require(std::isfinite(observed_seconds) && observed_seconds >= 0 &&
              std::isfinite(measured_seconds) && measured_seconds > 0,
          "Invalid CPU/query observation window");
  return {{"sampled_counter_interval_seconds", observed_seconds},
          {"query_measurement_seconds", measured_seconds},
          {"observed_to_measurement_time_ratio",
           observed_seconds / measured_seconds},
          {"queries_in_measurement", query.at("queries")},
          {"queries_matched_to_cpu_intervals", nullptr},
          {"ranking_qualified", false}};
}
Json workload_comparisons(const Json &summaries, bool historical_replay) {
  std::map<std::pair<std::string, bool>, Json> indexed;
  for (const auto &row : summaries) {
    auto key = std::make_pair(row.at("backend").get<std::string>(),
                              row.at("concurrent").get<bool>());
    require(indexed.emplace(key, row).second, "duplicate workload summary");
  }
  Json comparisons = Json::array(), impact = Json::array();
  for (bool concurrent : {false, true}) {
    auto a = indexed.at({backends[0], concurrent}),
         b = indexed.at({backends[1], concurrent});
    double ar = a.at("queries_per_second_median"),
           br = b.at("queries_per_second_median");
    require(ar > 0 && br > 0, "non-positive comparison rate");
    auto lower = [&](const std::string &key) {
      double av = a.at(key), bv = b.at(key);
      return near(av, bv) ? std::string("tie")
                          : (av < bv ? a : b).at("backend").get<std::string>();
    };
    comparisons.push_back(
        {{"concurrent", concurrent},
         {"higher_median_throughput_backend",
          near(ar, br) ? std::string("tie")
                       : (ar > br ? a : b).at("backend").get<std::string>()},
         {"median_throughput_ratio", std::max(ar, br) / std::min(ar, br)},
         {"lower_observed_db_cpu_per_query_backend",
          historical_replay
              ? Json(lower("median_observed_db_cpu_core_seconds_per_query"))
              : Json(nullptr)},
         {"lower_sampled_db_memory_backend",
          lower("median_sampled_db_mean_memory_bytes")},
         {"cpu_query_ranking_qualified", false},
         {"cpu_query_scope",
          "CPU sampling excludes partial/unusable intervals; query counts "
          "cover the full measurement. No matched CPU/query denominator. "
          "Legacy arithmetic is retained only for historical replay."},
         {"scope",
          "Descriptive medians for this fixed query/traffic condition; no "
          "significance test or universal engine ranking. CPU includes "
          "observer work and excludes unsampled partial intervals."}});
  }
  for (const auto &backend : backends)
    impact.push_back({{"backend", backend},
                      {"concurrent_query_rate_change_percent",
                       100 * (indexed.at({backend, true})
                                      .at("queries_per_second_median")
                                      .get<double>() /
                                  indexed.at({backend, false})
                                      .at("queries_per_second_median")
                                      .get<double>() -
                              1)}});
  return {{"workload_comparisons", comparisons},
          {"concurrency_impact", impact}};
}
namespace detail {
Json trial_summaries(const Json &cells, bool historical_replay) {
  Json result = Json::array();
  for (const auto &backend : backends)
    for (bool concurrent : {false, true}) {
      std::vector<double> rates, latency, cpu, memory;
      for (const auto &cell : cells)
        if (cell.at("backend") == backend &&
            cell.at("concurrent") == concurrent) {
          const auto &query = cell.at("query");
          const auto &resources = cell.at("measurement_resources").at(backend);
          rates.push_back(query.at("queries_per_second"));
          latency.push_back(query.at("p50_ms"));
          if (historical_replay)
            cpu.push_back(
                resources.at("observed_cpu_core_seconds").get<double>() /
                query.at("queries").get<double>());
          memory.push_back(
              resources.at("sampled_charged_memory_bytes_min_mean_max").at(1));
        }
      require(!rates.empty(), "missing backend/traffic trial summary");
      result.push_back(
          {{"backend", backend},
           {"concurrent", concurrent},
           {"queries_per_second_median", median(rates)},
           {"queries_per_second_min",
            *std::min_element(rates.begin(), rates.end())},
           {"queries_per_second_max",
            *std::max_element(rates.begin(), rates.end())},
           {"queries_per_second_iqr", quartile(rates, 3) - quartile(rates, 1)},
           {"median_trial_p50_ms", median(latency)},
           {"trial_p50_iqr_ms", quartile(latency, 3) - quartile(latency, 1)},
           {"median_observed_db_cpu_core_seconds_per_query",
            historical_replay ? Json(median(cpu)) : Json(nullptr)},
           {"median_sampled_db_mean_memory_bytes", median(memory)},
           {"scope",
            "Median of trial summaries; percentiles are not pooled. IQR uses "
            "inclusive linearly interpolated quartiles across trials."}});
    }
  return result;
}
} // namespace detail
Json curate_files(const fs::path &requested_root,
                  const fs::path &requested_folder, bool check_current_source) {
  auto root = fs::canonical(requested_root);
  auto space = root / "results/htap";
  require(fs::canonical(space) == space,
          "Analytical result namespace has symlinked parents");
  auto folder =
      fs::canonical(requested_folder.is_absolute() ? requested_folder
                                                   : root / requested_folder);
  require(folder.parent_path() == space,
          "Analytical cohort escapes owned result namespace");
  auto results = root / "results";
  auto raw = load(folder / "results.json");
  auto config = raw.at("config"), cells = raw.at("cells");
  int trials = config.at("trials"), warmup = config.at("warmup_s"),
      duration = config.at("duration_s");
  require(raw.at("complete") == true && cells.size() == std::size_t(trials * 4),
          "cohort is incomplete");
  require(trials >= 3 && duration >= 300 && warmup >= 60,
          "short qualification is not a sustained repeated benchmark");
  std::set<std::tuple<std::string, bool, int>> expected, actual;
  std::set<std::string> images, histories;
  std::map<std::string, std::set<std::string>> process_starts;
  for (const auto &backend : backends)
    for (bool concurrent : {false, true})
      for (int trial = 1; trial <= trials; ++trial)
        expected.emplace(backend, concurrent, trial);
  for (const auto &cell : cells) {
    require(cell.at("passed") == true, "failed benchmark cell");
    require(actual
                .emplace(cell.at("backend").get<std::string>(),
                         cell.at("concurrent").get<bool>(),
                         cell.at("trial").get<int>())
                .second,
            "duplicate benchmark cell");
    images.insert(cell.at("workload_image").get<std::string>());
    require(histories.insert(cell.at("history").get<std::string>()).second,
            "duplicate analytical history reused across cells");
  }
  require(actual == expected, "missing, duplicate or failed benchmark cell");
  require(images.size() == 1, "different workload images were used");
  require(config.at("source_sha256").is_object() &&
              !config.at("source_sha256").empty(),
          "missing tested source manifest");
  if (check_current_source) {
    auto current_sources = source_hashes(root);
    require(config.at("source_sha256") == current_sources,
            "tested source manifest is incomplete or differs from current "
            "runtime inputs");
    for (const auto &[name, digest] : config.at("source_sha256").items()) {
      fs::path relative = name;
      require(!relative.is_absolute() &&
                  std::find(relative.begin(), relative.end(), "..") ==
                      relative.end() &&
                  current_sources.contains(name) &&
                  current_sources.at(name) == digest &&
                  fs::is_regular_file(fs::symlink_status(root / relative)),
              "runtime source changed since the cohort: " + name);
    }
  }
  bool historical_epoch_missing = false;
  for (auto &cell : cells) {
    require(cell.at("verification").at("missing_required_acks") == 0,
            "acknowledged data missing");
    auto history = owned_directory(results / "histories",
                                   cell.at("history").get<std::string>());
    require(!fs::exists(history / "failure.json"),
            "failed history must remain failed");
    require(load(history / "analytics-result.json") == cell,
            "cohort cell differs from its original native history result");
    const auto &before_state =
        cell.at("native_before").at("container").at("State");
    const auto &after_state =
        cell.at("native_after").at("container").at("State");
    auto started = before_state.at("StartedAt").get<std::string>();
    require(!started.empty() && before_state.at("Running") == true &&
                after_state.at("Running") == true &&
                after_state.at("StartedAt") == started,
            "database process epoch changed or stopped inside analytical cell");
    require(process_starts[cell.at("backend").get<std::string>()]
                .insert(started)
                .second,
            "database process epoch reused across analytical cells");
    cell["native_before"] = native_values(cell.at("native_before"));
    cell["native_after"] = native_values(cell.at("native_after"));
    require(cell["native_after"].at("cpus") == 4 &&
                cell["native_after"].at("memory_limit_bytes") ==
                    6LL * 1024 * 1024 * 1024,
            "database resource budgets differ");
    if (fs::exists(history / "timing-audit-discrepancy.json"))
      cell["original_utc_audit_discrepancy"] =
          load(history / "timing-audit-discrepancy.json");
    auto records =
        journal(history / "analytics.log", false, analytics_capture_limit);
    for (const auto &row : records)
      if (row.value("kind", "") == "analytic-query")
        require(row.at("seed_rows") == config.at("seed_rows") &&
                    row.at("verified_groups") == config.at("query_groups"),
                "query used a different input size or group contract");
    cell["clock_audit"] =
        verify_query_evidence(records, cell.at("query"), warmup, duration);
    auto queries = detail::measurement_queries(records);
    std::vector<double> times;
    for (const auto &row : queries)
      times.push_back(row.at("query_fetch_ms"));
    int64_t start = queries.front().at("started_ns"),
            end = queries.back().at("ended_ns");
    auto resource_samples = journal(history / "analytics-resources.jsonl");
    for (const auto &sample : resource_samples) {
      auto identified = [](const Json &row, const std::string &key) {
        return row.contains(key) && row.at(key).is_string() &&
               !row.at(key).get<std::string>().empty();
      };
      if (sample.contains("stats") &&
          (!identified(sample, "epoch") || !identified(sample, "container")))
        historical_epoch_missing = true;
      if (sample.contains("disk") && sample.at("disk").contains("native_io") &&
          (!identified(sample.at("disk"), "epoch") ||
           !identified(sample, "container")))
        historical_epoch_missing = true;
    }
    require(!check_current_source || !historical_epoch_missing,
            "new qualification lacks native resource epochs; historical "
            "positive counters do not establish reset exclusion");
    auto observed_cpu_seconds = verify_resource_evidence(
        resource_samples, cell.at("measurement_resources"), start, end,
        cell.at("backend"), cell.at("concurrent"));
    cell["db_cpu_query_coverage"] =
        cpu_query_coverage(cell.at("query"), observed_cpu_seconds);
    require(times.size() == cell.at("query").at("queries").get<std::size_t>(),
            "query sample count differs from raw evidence");
    cell["query"]["p999_ms"] =
        times.size() >= 10000 ? Json(percentile(times, .999)) : Json(nullptr);
    cell["query"]["p999_scope"] =
        "Reported only with >=10,000 samples (at least ten observations in the "
        "top 0.1%); otherwise unavailable.";
    if (cell.at("concurrent") == true) {
      std::set<std::string> roles;
      for (const auto &[role, outcomes] : cell.at("live_workload").items()) {
        (void)outcomes;
        roles.insert(role);
      }
      require(roles == std::set<std::string>{"writer", "reader"},
              "concurrent cell lacks both independent live roles");
      for (auto &[role, outcomes] : cell["live_workload"].items()) {
        auto events = journal(history / (role + ".jsonl"));
        auto verified = phase_summary(events, start, end);
        int attempts = 0;
        for (const auto &outcome : verified)
          attempts += outcome.at("count").get<int>();
        require(
            verified.at("mismatch").at("count") == 0 &&
                verified.at("ok").at("count").get<int>() >= 5 &&
                verified.at("ok").at("count").get<double>() /
                        std::max(attempts, 1) >=
                    .95,
            "live workload did not sustain the healthy-cell success contract");
        for (const auto &[kind, metrics] : verified.items()) {
          (void)metrics;
          require(outcomes.contains(kind),
                  "live operation outcome missing from summary");
        }
        for (auto &[kind, metrics] : outcomes.items()) {
          require(verified.contains(kind), "unknown live operation outcome");
          for (const auto &[key, value] : verified.at(kind).items())
            require(metrics.contains(key) && metrics.at(key) == value,
                    "live operation summary differs from raw history");
          std::vector<double> values;
          for (const auto &event : events)
            if (event.at("kind") == kind &&
                start <= event.at("started_ns").get<int64_t>() &&
                event.at("started_ns").get<int64_t>() < end)
              values.push_back(event.at("elapsed_ns").get<double>() / 1e6);
          metrics["mean_ms"] =
              values.empty() ? Json(nullptr) : Json(detail::mean(values));
          metrics["p95_ms"] =
              values.empty() ? Json(nullptr) : Json(percentile(values, .95));
          metrics["p999_ms"] = values.size() >= 10000
                                   ? Json(percentile(values, .999))
                                   : Json(nullptr);
        }
      }
    }
  }
  Json published = {
      {"date_utc", date_utc()},
      {"config", config},
      {"cells", cells},
      {"summaries", detail::trial_summaries(cells, !check_current_source)},
      {"environment", load(folder / "environment.json")},
      {"source_result_directory",
       folder.lexically_relative(root).generic_string()},
      {"source_verification",
       {{"current_source_checked", check_current_source},
        {"scope", check_current_source
                      ? "Current source files match the cohort's recorded "
                        "hashes; no historical identity inferred"
                      : "Offline numeric replay only; historical source hashes "
                        "preserved but current source/runtime provenance is "
                        "NOT verified"}}},
      {"cache_validation",
       "The configured warm profile means repeated queries after the timed "
       "warmup, not measured engine/OS hit ratios or proven page residency. No "
       "OS cache manipulation or cold-cache proof."},
      {"latency_precision",
       "Raw per-query monotonic durations converted from nanoseconds to "
       "float64 milliseconds; no histogram buckets. Nanosecond units do not "
       "establish clock accuracy. p50 is the sample median; p95/p99/p99.9 use "
       "nearest rank."},
      {"resource_scope",
       "Database measurement-window sampled CPU/memory/block/network counters; "
       "reset/partial intervals excluded. Native peaks cover database process "
       "lifetime including warmup and verification, not only the measurement. "
       "Native compression, whole-store allocation and CSV gzip are separate "
       "layers. Container counters do not include all Docker VM/host work."},
      {"controller_costs", Json::array()},
      {"process_layout_audit", nullptr}};
  published["passed"] = check_current_source && !historical_epoch_missing;
  published["historical_read_only_replay"] = !check_current_source;
  published["resource_ranking_qualified"] =
      check_current_source && !historical_epoch_missing;
  published["resource_epoch_validation"] = {
      {"native_epochs_available", !historical_epoch_missing},
      {"scope",
       historical_epoch_missing
           ? "Historical samples lack native process/container epochs. "
             "Original numbers remain historical diagnostics; decreases-only "
             "arithmetic cannot establish restart/reset exclusion, CPU cost, "
             "I/O cost or resource winners."
           : "Native epoch identities are present; reducer excludes epoch "
             "changes and unavailable intervals."}};
  if (fs::exists(results / "process-layout-audit.json")) {
    auto audit = load(results / "process-layout-audit.json");
    if (audit.value("generation", Json(nullptr)) == config.at("generation"))
      published["process_layout_audit"] = audit;
  }
  auto costdir = results / "controller-costs";
  if (fs::exists(costdir))
    for (const auto &entry : fs::directory_iterator(costdir)) {
      auto name = entry.path().filename().string();
      if (!name.starts_with("htap-") || !name.ends_with(".json"))
        continue;
      auto cost = load(entry.path());
      if (cost.value("started_ns", int64_t(0)) <=
              config.at("created_ns").get<int64_t>() &&
          config.at("created_ns").get<int64_t>() <=
              cost.value("ended_ns", int64_t(0)))
        published["controller_costs"].push_back(cost);
    }
  require(published["controller_costs"].size() == 1,
          "cohort requires its own completed controller resource receipt");
  auto generation = owned_directory(results / "generations",
                                    config.at("generation").get<std::string>());
  Json before = Json::object(), after = Json::object(), seeds = Json::object();
  auto before_load = load(generation / "before-load.json"),
       after_load = load(generation / "after-load.json");
  for (const auto &[backend, value] : before_load.items())
    before[backend] = native_values(value);
  for (const auto &[backend, value] : after_load.items())
    after[backend] = native_values(value);
  for (const auto &backend : backends)
    seeds[backend] = load(generation / (backend + "-seed.json"));
  published["setup"] = {
      {"resource_summary", load(generation / "setup-resource-summary.json")},
      {"native_before_load", before},
      {"native_after_load", after},
      {"seed_processes", seeds},
      {"scope", "One shared initial fixture per backend, not seed work "
                "repeated or added to each query cell. Import CPU/wall, native "
                "memory/compression/storage and sampled I/O remain separate "
                "from query costs."}};
  auto comparisons =
      workload_comparisons(published.at("summaries"), !check_current_source);
  published["workload_comparisons"] = comparisons.at("workload_comparisons");
  published["concurrency_impact"] = comparisons.at("concurrency_impact");
  return published;
}
void publish(Lab &lab, const fs::path &folder) {
  auto published = curate_files(lab.root, folder, true);
  published["publisher"] = "C++ analytical-contention reporter";
  published["publisher_source_sha256"] = source_hashes(lab.root);
  published["publisher_identity_scope"] =
      "Current checked source inputs; never an inferred identity for "
      "historical cells";
  save(lab.root /
           "projects/analytical-contention/reports/CPP_HTAP_RESULTS.json",
       published);
  std::vector<Args> rows, trial_rows;
  for (const auto &s : published.at("summaries"))
    rows.push_back({s.at("backend").get<std::string>(),
                    s.at("concurrent").get<bool>()
                        ? "live appends + point reads"
                        : "alone",
                    number(s.at("queries_per_second_median"), 2) + " (" +
                        number(s.at("queries_per_second_min"), 2) + " … " +
                        number(s.at("queries_per_second_max"), 2) + ")",
                    number(s.at("queries_per_second_iqr"), 2),
                    number(s.at("median_trial_p50_ms"), 3)});
  for (const auto &c : published.at("cells")) {
    const auto &resources =
        c.at("measurement_resources").at(c.at("backend").get<std::string>());
    const auto &memory =
        resources.at("sampled_charged_memory_bytes_min_mean_max");
    trial_rows.push_back(
        {c.at("backend"), std::to_string(c.at("trial").get<int>()),
         c.at("concurrent") == true ? "true" : "false",
         std::to_string(c.at("query").at("queries").get<int>()),
         number(c.at("query").at("p50_ms"), 3) + " / " +
             number(c.at("query").at("p99_ms"), 3),
         number(resources.at("observed_cpu_core_seconds"), 2),
         number(memory.at(1).get<double>() / 1048576, 1) + " / " +
             number(memory.at(2).get<double>() / 1048576, 1),
         number(
             c.at("native_after").at("database_allocated_bytes").get<double>() /
                 1048576,
             1)});
  }
  auto path = lab.root / "projects/analytical-contention/docs/CPP_HTAP.md";
  std::string text =
      "# C++ analytical qualification\n\n"
      "Historical results remain in [HTAP.md](HTAP.md); this publication "
      "does not replace them.\n\n## Sustained repeated results\n\n" +
      published.at("date_utc").get<std::string>() + ": " +
      std::to_string(published.at("cells").size()) +
      " qualified cells. Fixed input after stated warmup, append-only traffic, "
      "no general HTAP or cold-cache winner.\n\n" +
      table({"Backend", "Traffic", "Measured queries/s median (min … max)",
             "Rate IQR", "Median trial p50 ms"},
            rows) +
      "\n\n" +
      table({"Backend", "Trial", "Concurrent", "Samples", "p50 / p99 ms",
             "Observed DB CPU core-s", "Sampled DB memory mean/max MiB",
             "DB allocated MiB"},
            trial_rows) +
      "\n\nAll trial metrics, independent read/write histories, resource "
      "scopes, compression/storage and acknowledged data checks remain in "
      "[CPP_HTAP_RESULTS.json](../reports/CPP_HTAP_RESULTS.json). Descriptive "
      "medians "
      "do not establish significance or a universal winner. Native memory "
      "peaks cover the full database process lifetime; unavailable device "
      "metrics are not zero. CPU/query has no qualified ranking because CPU "
      "deltas and query counts cover different intervals.\n";
  replace(path, text);
  std::cout << "Published " << published.at("cells").size() << " HTAP cells"
            << std::endl;
}
} // namespace cedar::analytical
