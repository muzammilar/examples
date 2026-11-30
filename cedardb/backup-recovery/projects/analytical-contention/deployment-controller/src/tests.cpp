#include "analysis.hpp"
#include <cmath>
#include <functional>
#include <iostream>
namespace cedar::analytical {
namespace {
void rejects(const std::function<void()> &action, const std::string &fragment) {
  std::string message;
  try {
    action();
  } catch (const std::exception &error) {
    message = error.what();
  }
  require(!message.empty() && message.find(fragment) != std::string::npos,
          "Expected rejection '" + fragment + "', observed: " + message);
}
Json records() {
  return Json::array(
      {{{"kind", "phase-start"}, {"phase", "warmup"}, {"started_ns", 0}},
       {{"kind", "phase-end"}, {"phase", "warmup"}, {"ended_ns", 1000000000}},
       {{"kind", "analytic-query"},
        {"phase", "warmup"},
        {"passed", true},
        {"query_fetch_ms", 9999},
        {"validation_ms", 0}},
       {{"kind", "phase-start"},
        {"phase", "measurement"},
        {"started_ns", 1000000000}},
       {{"kind", "analytic-query"},
        {"phase", "measurement"},
        {"passed", true},
        {"query_fetch_ms", 10},
        {"validation_ms", .01}},
       {{"kind", "analytic-query"},
        {"phase", "measurement"},
        {"passed", true},
        {"query_fetch_ms", 20},
        {"validation_ms", .01}},
       {{"kind", "analytic-query"},
        {"phase", "measurement"},
        {"passed", true},
        {"query_fetch_ms", 30},
        {"validation_ms", .01}},
       {{"kind", "phase-end"},
        {"phase", "measurement"},
        {"ended_ns", 3000000000LL}}});
}
void original_fields(const Json &old, const Json &current,
                     const std::string &path) {
  if (old.is_object()) {
    require(current.is_object(), "Historical report type changed at " + path);
    for (const auto &[key, value] : old.items()) {
      require(current.contains(key),
              "Historical report field lost: " + path + "/" + key);
      original_fields(value, current.at(key), path + "/" + key);
    }
    return;
  }
  if (old.is_array()) {
    require(current.is_array() && old.size() == current.size(),
            "Historical array changed at " + path);
    for (std::size_t i = 0; i < old.size(); ++i)
      original_fields(old[i], current[i], path + "/" + std::to_string(i));
    return;
  }
  require(old == current, "Historical value changed: " + path + " old=" +
                              old.dump() + " current=" + current.dump());
}
} // namespace
void detail::test_statistics(const fs::path &) {
  auto input = records(), summary = query_summary(input);
  require(summary.at("queries") == 3 && summary.at("p50_ms") == 20 &&
              summary.at("p99_ms") == 30 &&
              summary.at("queries_per_second") == 1.5,
          "Warmup/rate statistical boundary changed");
  require(detail::host_rss_bytes(4096, "Darwin") == 4096 &&
              detail::host_rss_bytes(4096, "Linux") == 4096 * 1024,
          "Host RSS unit conversion changed");
  verify_query_evidence(input, summary, 1, 2);
  auto inflated = summary;
  inflated["queries_per_second"] = 999;
  rejects([&] { verify_query_evidence(input, inflated, 1, 2); },
          "raw evidence");
  rejects([&] { verify_query_evidence(input, summary, 1, 3); },
          "measurement window");
  rejects([&] { verify_query_evidence(input, summary, 2, 2); },
          "warmup window");
  auto wrong = input;
  wrong[4]["passed"] = false;
  rejects([&] { query_summary(wrong); }, "failed");
  rejects([&] { query_summary(Json::array()); }, "missing");
  wrong = input;
  wrong[2]["passed"] = false;
  rejects([&] { verify_query_evidence(wrong, summary, 1, 2); },
          "failed raw query");
  for (const auto &field : Args{"query_fetch_ms", "validation_ms"}) {
    auto invalid = input;
    invalid[4][field] = -1;
    rejects([&] { query_summary(invalid); }, "invalid query");
  }
  auto timed = input;
  for (std::size_t i = 4; i <= 6; ++i) {
    timed[i]["started_ns"] = 1000000000LL + int64_t(i - 4) * 500000000;
    timed[i]["ended_ns"] = 1200000000LL + int64_t(i - 4) * 500000000;
  }
  query_summary(timed);
  auto disordered = timed;
  disordered[5]["started_ns"] = 1100000000LL;
  rejects([&] { query_summary(disordered); }, "ordering");
  disordered = timed;
  disordered[4]["ended_ns"] = 900000000LL;
  rejects([&] { query_summary(disordered); }, "ordering");
  disordered = timed;
  std::swap(disordered[3], disordered[4]);
  rejects([&] { query_summary(disordered); }, "ordering");
  auto direct = input;
  direct.back()["ended_ns"] = 500000000;
  direct.back()["elapsed_ns"] = 2000000000;
  auto monotonic = query_summary(direct);
  require(monotonic.at("queries_per_second") == 1.5 &&
              monotonic.at("phase_timing_clock") == "monotonic",
          "Monotonic timing used wall-clock adjustment");
  direct.back()["elapsed_ns"] = 0;
  rejects([&] { query_summary(direct); }, "positive");
  auto legacy = input;
  legacy[0]["duration_s"] = 1;
  legacy[3]["duration_s"] = 2;
  legacy.back()["ended_ns"] = 2997000000LL;
  auto short_summary = query_summary(legacy);
  rejects([&] { verify_query_evidence(legacy, short_summary, 1, 2); },
          "measurement window");
  legacy.push_back(
      {{"kind", "process-resources"}, {"main_wall_seconds", 3.01}});
  auto audit = verify_query_evidence(legacy, short_summary, 1, 2);
  require(std::abs(audit.at("measurement_utc_shortfall_ms").get<double>() - 3) <
              1e-10,
          "Legacy bounded clock audit changed");
  legacy.back()["main_wall_seconds"] = 2.99;
  rejects([&] { verify_query_evidence(legacy, short_summary, 1, 2); },
          "measurement window");
  legacy.back()["main_wall_seconds"] = 3.01;
  legacy[7]["ended_ns"] = 2977000000LL;
  rejects([&] { verify_query_evidence(legacy, query_summary(legacy), 1, 2); },
          "measurement window");
  direct = input;
  direct[1]["elapsed_ns"] = 1000000000;
  direct.back()["elapsed_ns"] = 1999999999;
  rejects([&] { verify_query_evidence(direct, query_summary(direct), 1, 2); },
          "measurement window");
  direct.back()["elapsed_ns"] = 2000000000;
  require(verify_query_evidence(direct, query_summary(direct), 1, 2)
                  .at("phase_clock") == "monotonic",
          "Direct timing audit missing");
  direct.push_back(direct[1]);
  rejects([&] { verify_query_evidence(direct, query_summary(direct), 1, 2); },
          "duplicate");
  Json summaries = Json::array();
  for (bool live : {false, true}) {
    summaries.push_back({{"backend", "cedar"},
                         {"concurrent", live},
                         {"queries_per_second_median", live ? 80 : 100},
                         {"median_observed_db_cpu_core_seconds_per_query", 2},
                         {"median_sampled_db_mean_memory_bytes", 300}});
    summaries.push_back({{"backend", "postgres"},
                         {"concurrent", live},
                         {"queries_per_second_median", 50},
                         {"median_observed_db_cpu_core_seconds_per_query", 1},
                         {"median_sampled_db_mean_memory_bytes", 200}});
  }
  auto comparison = workload_comparisons(summaries);
  require(
      comparison["workload_comparisons"][0]
                ["higher_median_throughput_backend"] == "cedar" &&
          comparison["workload_comparisons"][0]["median_throughput_ratio"] ==
              2 &&
          comparison["workload_comparisons"][0]
                    ["lower_observed_db_cpu_per_query_backend"].is_null() &&
          comparison["workload_comparisons"][0]
                    ["cpu_query_ranking_qualified"] == false &&
          comparison["workload_comparisons"][0]
                    ["lower_sampled_db_memory_backend"] == "postgres",
      "Throughput/resource advantages were conflated");
  auto historical = workload_comparisons(summaries, true);
  require(historical["workload_comparisons"][0]
                    ["lower_observed_db_cpu_per_query_backend"] == "postgres" &&
              historical["workload_comparisons"][0]
                        ["cpu_query_ranking_qualified"] == false,
          "Historical CPU/query arithmetic must remain diagnostic");
  require(std::abs(comparison["concurrency_impact"][0]
                             ["concurrent_query_rate_change_percent"]
                                 .get<double>() +
                   20) < 1e-10,
          "Concurrency impact changed");
  summaries[1]["queries_per_second_median"] = 100;
  require(workload_comparisons(summaries)["workload_comparisons"][0]
                                         ["higher_median_throughput_backend"] ==
              "tie",
          "Comparison tie lost");
  Json samples = Json::array();
  for (const auto &role : Args{"cedar", "analytics"})
    for (int i : {1, 2})
      samples.push_back(
          {{"role", role},
           {"started_ns", int64_t(i) * 1000000000},
           {"ended_ns", int64_t(i) * 1000000000 + 100},
           {"stats",
            {{"cpu_stats",
              {{"cpu_usage", {{"total_usage", int64_t(i) * 1000000000}}}}},
             {"memory_stats", {{"usage", 1024}}}}}});
  auto resources = summarize_records(samples);
  auto coverage = cpu_query_coverage(
      summary,
      verify_resource_evidence(samples, resources, 0, 3000000000LL, "cedar", false));
  require(coverage.at("sampled_counter_interval_seconds") == 1 &&
              coverage.at("query_measurement_seconds") == 2 &&
              coverage.at("observed_to_measurement_time_ratio") == .5 &&
              coverage.at("queries_in_measurement") == 3 &&
              coverage.at("queries_matched_to_cpu_intervals").is_null() &&
              coverage.at("ranking_qualified") == false,
          "Partial CPU observation cannot rank all measured queries");
  rejects(
      [&] {
        verify_resource_evidence(samples, resources, 0, 3000000000LL, "cedar",
                                 true);
      },
      "required workload role");
  resources["cedar"]["observed_cpu_core_seconds"] =
      resources["cedar"]["observed_cpu_core_seconds"].get<double>() * 2;
  rejects(
      [&] {
        verify_resource_evidence(samples, resources, 0, 3000000000LL, "cedar",
                                 false);
      },
      "raw measurement samples");
}
void offline_tests(const fs::path &root) {
  detail::test_statistics(root);
  // Cohort gates run before reading native/history inputs; fixture failure
  // remains visible.
  auto project = root / "projects/analytical-contention";
  auto build = project / ".build";
  require(!fs::is_symlink(fs::symlink_status(build)),
          "Offline build parent cannot be a symlink");
  fs::create_directories(build);
  require(fs::canonical(build) == fs::canonical(project) / ".build",
          "Offline build parent escaped owned project");
  auto work = fs::canonical(build) / ("tests-" + unique());
  require(fs::create_directory(work), "Offline fixture collision");
  auto folder = work / "results/htap/cohort";
  fs::create_directories(folder);
  Json config = {{"trials", 3},
                 {"warmup_s", 60},
                 {"duration_s", 300},
                 {"source_sha256", {{"fixture", "preserved unknown"}}}},
       cells = Json::array();
  for (int trial = 1; trial <= 3; ++trial)
    for (bool live : {false, true})
      for (const auto &backend : backends)
        cells.push_back({{"backend", backend},
                         {"concurrent", live},
                         {"trial", trial},
                         {"passed", true},
                         {"workload_image", "same"},
                         {"verification", {{"missing_required_acks", 0}}},
                         {"history", "case-" + std::to_string(cells.size())}});
  save(folder / "results.json",
       {{"complete", false}, {"config", config}, {"cells", cells}});
  rejects([&] { curate_files(work, folder, false); }, "incomplete");
  save(folder / "results.json",
       {{"complete", true}, {"config", config}, {"cells", cells}});
  auto duplicate = cells;
  duplicate[1] = duplicate[0];
  save(folder / "results.json",
       {{"complete", true}, {"config", config}, {"cells", duplicate}});
  rejects([&] { curate_files(work, folder, false); }, "duplicate");
  auto mixed = cells;
  mixed[0]["workload_image"] = "other";
  save(folder / "results.json",
       {{"complete", true}, {"config", config}, {"cells", mixed}});
  rejects([&] { curate_files(work, folder, false); },
          "different workload images");
  fs::create_directories(work / "results/histories/case-0");
  save(work / "results/histories/case-0/failure.json",
       {{"passed", false}, {"error", "preserved failure"}});
  save(folder / "results.json",
       {{"complete", true}, {"config", config}, {"cells", cells}});
  rejects([&] { curate_files(work, folder, false); }, "failed history");
  fs::remove(work / "results/histories/case-0/failure.json");
  auto escaped = cells;
  escaped[0]["history"] = "../foreign";
  save(folder / "results.json",
       {{"complete", true}, {"config", config}, {"cells", escaped}});
  rejects([&] { curate_files(work, folder, false); },
          "invalid owned evidence identity");
  auto epoch_cell = cells[0];
  epoch_cell["native_before"]["container"]["State"] = {
      {"Running", true}, {"StartedAt", "original-epoch"}};
  epoch_cell["native_after"]["container"]["State"] = {
      {"Running", true}, {"StartedAt", "replacement-epoch"}};
  auto restarted = cells;
  restarted[0] = epoch_cell;
  save(folder / "results.json",
       {{"complete", true}, {"config", config}, {"cells", restarted}});
  save(work / "results/histories/case-0/analytics-result.json", epoch_cell);
  rejects([&] { curate_files(work, folder, false); },
          "database process epoch changed");
  epoch_cell["native_after"]["container"]["State"]["StartedAt"] =
      "different-raw-cell";
  save(work / "results/histories/case-0/analytics-result.json", epoch_cell);
  rejects([&] { curate_files(work, folder, false); },
          "differs from its original native history");
  fs::remove_all(work);
  // Full raw replay is optional in a clean checkout, never inferred from
  // tracked summaries.
  auto published =
      project / ".build/migration-oracle/reports/HTAP_RESULTS.json";
  if (!fs::exists(published))
    published = project / "reports/HTAP_RESULTS.json";
  auto old = load(published);
  auto raw_folder = root / old.at("source_result_directory").get<std::string>();
  if (!fs::exists(raw_folder / "results.json")) {
    std::cout << "Analytical historical raw parity unavailable in clean "
                 "checkout; historical deployment/benchmark not rerun\n";
    return;
  }
  auto replay = curate_files(root, raw_folder, false);
  for (const auto &key :
       Args{"config", "cells", "summaries", "process_layout_audit",
            "environment", "source_result_directory", "cache_validation",
            "latency_precision", "resource_scope", "controller_costs",
            "workload_comparisons", "concurrency_impact", "setup"})
    original_fields(old.at(key), replay.at(key), "/" + key);
  require(replay.at("source_verification").at("current_source_checked") ==
              false,
          "Offline replay fabricated historical provenance");
  std::cout << "Analytical raw replay: all historical metric/status/identity "
               "fields preserved across "
            << old.at("cells").size()
            << " cells; source provenance remains historical/unverified\n";
}
} // namespace cedar::analytical
