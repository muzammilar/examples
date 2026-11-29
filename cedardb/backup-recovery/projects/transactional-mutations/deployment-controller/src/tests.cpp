#include "mutable.hpp"
#include <algorithm>
#include <fstream>
#include <sstream>
namespace cedar::mutable_workload {
namespace {
void rejects(const std::function<void()> &fn, const std::string &label) {
  bool rejected = false;
  try {
    fn();
  } catch (const std::exception &) {
    rejected = true;
  }
  require(rejected, "Expected mutable rejection: " + label);
}
std::string csv_row(const Json &value) {
  return value.at("id").dump() + "," + value.at("customer").dump() + "," +
         value.at("amount").dump() + "," +
         value.at("payload").get<std::string>() + "," +
         value.at("revision").dump() + "\n";
}
void create_fixture(const fs::path &root) {
  directory(root);
  std::string writes;
  for (int64_t sequence : {1, 2}) {
    writes += Json({{"kind", "intent"},
                    {"seq", sequence},
                    {"operation", operation(sequence)},
                    {"rows", Json::array({row_body(0, sequence),
                                          row_body(100, sequence, true)})}})
                  .dump() +
              "\n";
    writes += Json({{"kind", "ok"},
                    {"seq", sequence},
                    {"ended_ns", sequence * 1000000}})
                  .dump() +
              "\n";
  }
  replace(root / "writer.jsonl", writes);
  replace(root / "reader.jsonl", Json({{"kind", "ok"},
                                       {"request", 1},
                                       {"seq", 2},
                                       {"started_ns", 30000000}})
                                         .dump() +
                                     "\n");
  replace(root / "receipts.csv", "seq,operation,left_id,right_id\n1,paired-"
                                 "update,0,100\n2,delete-reinsert,0,100\n");
  std::string rows = "id,customer,amount,payload,revision\n";
  for (int64_t id = 0; id < 200; ++id)
    rows += csv_row(row_body(id, id == 0 || id == 100 ? 2 : 0, id == 100));
  replace(root / "rows.csv", rows);
}
void functional_report_controls() {
  const Args valid{"--cases", "one",  "two",
                   "three",   "four", "--diagnostic-cohort",
                   "cohort"};
  auto parsed = parse_functional_report_arguments(valid);
  require(parsed.cases ==
                  std::vector<fs::path>{"one", "two", "three", "four"} &&
              parsed.diagnostic == "cohort" && parsed.failures.empty() &&
              !parsed.help,
          "Standalone functional report flags preserve four selected cases");
  auto reordered = parse_functional_report_arguments(
      {"--failures", "failed-one", "failed-two", "--diagnostic-cohort=cohort",
       "--cases", "one", "two", "three", "four"});
  require(reordered.cases == parsed.cases &&
              reordered.diagnostic == parsed.diagnostic &&
              reordered.failures ==
                  std::vector<fs::path>{"failed-one", "failed-two"},
          "Report option order and optional failure paths");
  auto empty_failures = valid;
  empty_failures.push_back("--failures");
  require(parse_functional_report_arguments(empty_failures).failures.empty(),
          "Explicit --failures may contain zero cases");
  require(parse_functional_report_arguments({"--help"}).help &&
              parse_functional_report_arguments({"-h"}).help,
          "Standalone report help needs no evidence paths");
  for (const auto &args : std::vector<Args>{
           {},
           {"--cases", "one", "two", "three"},
           {"--cases", "one", "two", "three", "four", "extra",
            "--diagnostic-cohort", "cohort"},
           {"--diagnostic-cohort", "cohort"},
           {"--cases", "one", "two", "three", "four", "--diagnostic-cohort="},
           {"--cases", "one", "two", "three", "four", "--unknown", "value"}})
    rejects([&] { parse_functional_report_arguments(args); },
            "missing/extra/unknown report arguments");
  for (const auto &extra :
       std::vector<Args>{{"--cases", "one", "two", "three", "four"},
                         {"--diagnostic-cohort", "again"},
                         {"--failures", "--failures"}}) {
    auto duplicate = valid;
    duplicate.insert(duplicate.end(), extra.begin(), extra.end());
    rejects([&] { parse_functional_report_arguments(duplicate); },
            "duplicate report option");
  }
  const Json sources = {{"deployment-controller/src/test.cpp", "pinned"}};
  Json cells = Json::array();
  for (const auto &backend : backends)
    for (bool crash : {false, true})
      cells.push_back({{"backend", backend},
                       {"crash", crash},
                       {"config",
                        {{"rows", 10000},
                         {"generation", "functional"},
                         {"source_sha256", sources}}},
                       {"native_after", {{"image_id", "sha256:" + backend}}}});
  Json diagnostic = {
      {"rows", 10000},
      {"base_generation", "functional"},
      {"source_sha256", sources},
      {"workload_image", "sha256:workload"},
      {"database_images",
       {{"cedar", "sha256:cedar"}, {"postgres", "sha256:postgres"}}}};
  auto relationship =
      functional_group_metadata(cells, diagnostic, sources, "sha256:workload");
  require(relationship.at("same_fixture_generation") == true &&
              relationship.at("seed_rows_per_backend") == 10000,
          "Matched functional/diagnostic fixture metadata");
  diagnostic["base_generation"] = "fresh-diagnostic";
  relationship =
      functional_group_metadata(cells, diagnostic, sources, "sha256:workload");
  require(relationship.at("same_fixture_generation") == false &&
              relationship.at("functional_generation") == "functional" &&
              relationship.at("diagnostic_generation") == "fresh-diagnostic",
          "Separate diagnostic generation is explicit rather than silently "
          "combined");
  for (const auto &field : Args{"rows", "source_sha256", "workload_image",
                                "database_images", "base_generation"}) {
    auto wrong = diagnostic;
    if (field == "rows")
      wrong[field] = 20000;
    else if (field == "source_sha256")
      wrong[field] = Json::object();
    else if (field == "database_images")
      wrong[field]["cedar"] = "sha256:different";
    else if (field == "base_generation")
      wrong[field] = "";
    else
      wrong[field] = "sha256:different";
    rejects(
        [&] {
          functional_group_metadata(cells, wrong, sources, "sha256:workload");
        },
        "diagnostic group disagreement " + field);
  }
  for (const auto &field : Args{"rows", "generation", "source_sha256"}) {
    auto wrong = cells;
    if (field == "rows")
      wrong[0]["config"][field] = 20000;
    else if (field == "generation")
      wrong[0]["config"][field] = "other-functional";
    else
      wrong[0]["config"][field] = Json::object();
    rejects(
        [&] {
          functional_group_metadata(wrong, diagnostic, sources,
                                    "sha256:workload");
        },
        "functional group disagreement " + field);
  }
}
} // namespace
void offline_tests(const fs::path &lab_root) {
  functional_report_controls();
  auto temporary = lab_root / ".build/mutable-controller-tests" / unique();
  directory(temporary);
  const auto known_left = row_body(0, 2), known_right = row_body(100, 2, true);
  require(known_left.at("amount") == 3 && known_right.at("amount") == 1697 &&
              known_left.at("payload").get<std::string>().substr(192) ==
                  "10b3b18f3423618acb6693c7984f6ff6443a92580424b35655fcb26a88f8"
                  "dc98" &&
              known_right.at("payload").get<std::string>().substr(192) ==
                  "0100589b9f6fdb08238e400820a0526caf452df289a7d3048735c0a39456"
                  "ee7a",
          "Independent mutation-body known vectors");
  auto root = temporary / "mutable";
  create_fixture(root);
  auto valid = replay(root, 200, 1, true);
  require(valid.at("acknowledged_transactions") == 2 &&
              valid.at("committed_transactions") == 2 &&
              valid.at("read_history").at("successful_snapshots") == 1,
          "Independent mutable fixture replay");
  auto rows = read(root / "rows.csv"), receipts = read(root / "receipts.csv"),
       writes = read(root / "writer.jsonl"),
       reads = read(root / "reader.jsonl");
  replace(root / "receipts.csv",
          "seq,operation,left_id,right_id\n2,delete-reinsert,0,100\n");
  rejects([&] { replay(root, 200, 1, true); }, "missing ACK receipt");
  replace(root / "receipts.csv", receipts);
  auto corrupt = rows;
  auto at = corrupt.find(",1697,");
  require(at != std::string::npos, "Wrong-body fixture target");
  corrupt.replace(at, 6, ",1698,");
  replace(root / "rows.csv", corrupt);
  rejects([&] { replay(root, 200, 1, true); }, "wrong full body");
  replace(root / "rows.csv", rows);
  auto history = journal(root / "writer.jsonl");
  history[3]["kind"] = "ambiguous";
  std::string changed;
  for (const auto &e : history)
    changed += e.dump() + "\n";
  replace(root / "writer.jsonl", changed);
  auto ambiguous = replay(root, 200, 1, true);
  require(ambiguous.at("acknowledged_transactions") == 1 &&
              ambiguous.at("applied_unacknowledged_intents") == 1,
          "Submitted ambiguity became ACK or was discarded");
  history[3]["kind"] = "fail";
  changed.clear();
  for (const auto &e : history)
    changed += e.dump() + "\n";
  replace(root / "writer.jsonl", changed);
  rejects([&] { replay(root, 200, 1, true); },
          "known failed transaction cannot commit");
  replace(root / "writer.jsonl", writes);
  for (const auto &name : Args{"writer.jsonl", "reader.jsonl"}) {
    auto data = read(root / name);
    fs::remove(root / name);
    rejects([&] { replay(root, 200, 1, true); }, "missing expected " + name);
    replace(root / name, data);
  }
  replace(root / "reader.jsonl", "");
  rejects([&] { replay(root, 200, 1, true); }, "no successful reader history");
  replace(root / "reader.jsonl", reads);
  auto reader = journal(root / "reader.jsonl");
  reader[0]["seq"] = 1;
  replace(root / "reader.jsonl", reader[0].dump() + "\n");
  rejects([&] { replay(root, 200, 1, true); }, "prior ACK lower bound");
  reader[0]["seq"] = 2;
  reader[0]["request"] = 2;
  replace(root / "reader.jsonl", reader[0].dump() + "\n");
  rejects([&] { replay(root, 200, 1, true); }, "reader request sequence");
  replace(root / "reader.jsonl", reads);
  rejects([&] { replay(root, 200, 100, false); }, "reserved historical pair");
  replace(root / "rows.csv", rows + "\"unterminated");
  rejects([&] { replay(root, 200, 1, false); },
          "malformed/extra quoted CSV row");
  replace(root / "rows.csv", rows);
  replace(root / "rows.csv",
          std::string("id,customer,amount,payload,revision,extra\n") +
              rows.substr(rows.find('\n') + 1));
  rejects([&] { replay(root, 200, 1, false); }, "unexpected CSV columns");
  replace(root / "rows.csv", rows);
  fs::rename(root / "rows.csv", root / "pre-teardown-rows.csv");
  fs::rename(root / "receipts.csv", root / "pre-teardown-receipts.csv");
  auto archived = replay_exports(root, 200, 1, false, "pre-teardown-");
  auto expected = valid;
  expected["read_history"] = nullptr;
  require(archived == expected,
          "Historical archived export replay changed proof schema/hashes");
  Json sample = {{"started_ns", 10},
                 {"ended_ns", 20},
                 {"disk", {{"native_io_captured_ns", 31}}}};
  require(measured_samples(Json::array({sample}), 0, 30).empty(),
          "Out-of-window native IO accepted");
  Json legacy_samples = Json::array({Json({{"stats", Json::object()}})});
  require(!resource_epochs(legacy_samples),
          "Legacy samples invented native epochs");
  legacy_samples[0]["epoch"] = "process-start";
  legacy_samples[0]["container"] = "immutable-id";
  require(resource_epochs(legacy_samples), "Native stats epoch rejected");
  legacy_samples[0]["disk"] = {{"native_io", Json::object()}};
  require(!resource_epochs(legacy_samples),
          "Native disk counters borrowed an unrelated stats epoch");
  legacy_samples[0]["disk"]["epoch"] = "process-start";
  require(resource_epochs(legacy_samples), "Native disk epoch rejected");
  Json event = {{"kind", "ok"},
                {"started_ns", 0},
                {"ended_ns", 100},
                {"elapsed_ns", 100}};
  require(live_summary(Json::array({event}), 0, 1001000000, 1)
                  .at("ok")
                  .at("rate") == 1,
          "Live rate monotonic denominator");
  rejects([&] { live_summary(Json::array({event}), 0, 1100000000, 1); },
          "UTC/monotonic discrepancy");
  Json config = {{"rows", 1000000},          {"trials", 3},
                 {"warmup_s", 60},           {"duration_s", 300},
                 {"diagnostic_only", false}, {"workload_image", "pinned"}},
       cells = Json::array();
  for (const auto &backend : backends)
    for (bool concurrent : {false, true})
      for (int trial = 1; trial <= 3; ++trial)
        cells.push_back({{"backend", backend},
                         {"concurrent", concurrent},
                         {"trial", trial},
                         {"passed", true},
                         {"workload_image", "pinned"}});
  Json cohort = {{"config", config},
                 {"cells", cells},
                 {"complete", true},
                 {"finalized", true}};
  cohort_gate(cohort);
  cohort["config"]["duration_s"] = 10;
  rejects([&] { cohort_gate(cohort); }, "short cohort");
  cohort["config"] = config;
  cohort["cells"][11] = cohort["cells"][0];
  rejects([&] { cohort_gate(cohort); }, "duplicate matrix cell");
  Json starts = Json::array();
  for (const auto &backend : backends)
    for (int trial = 0; trial < 6; ++trial)
      starts.push_back(
          {{"backend", backend},
           {"database_started_at", "start-" + std::to_string(trial)}});
  verify_fresh_processes(starts, 3);
  starts[11]["database_started_at"] = starts[10]["database_started_at"];
  rejects([&] { verify_fresh_processes(starts, 3); },
          "reused database process");
  auto old_root = temporary / "historical-layout";
  directory(old_root / "config");
  replace(old_root / "config/mutable-contract.json", "old contract bytes");
  Json manifest = {{"mutable-contract.json", sha256("old contract bytes")}};
  auto original = manifest;
  require(historical_source(old_root, "mutable-contract.json") ==
              fs::canonical(old_root / "config/mutable-contract.json"),
          "Historical path resolution");
  verify_sources(old_root, manifest);
  require(manifest == original,
          "Historical manifest keys/hashes were rewritten");
  replace(old_root / "config/mutable-contract.json", "new contract bytes");
  rejects([&] { verify_sources(old_root, manifest); },
          "new bytes cannot become old source evidence");
  Json timings = Json::array(
      {Json({{"kind", "ok"},
             {"operation", "paired-update"},
             {"elapsed_ns", 1000000},
             {"stage_ns", {{"begin", 250000}, {"commit", 500000}}}}),
       Json({{"kind", "ok"},
             {"operation", "paired-update"},
             {"elapsed_ns", 2000000},
             {"stage_ns", {{"begin", 750000}}}})});
  auto operation_stats =
      operation_timings(timings).at("paired-update").at("ok");
  require(operation_stats.at("request").at("mean_ms") == 1.5 &&
              operation_stats.at("begin").at("mean_ms") == 0.5 &&
              operation_stats.at("commit").at("count") == 1,
          "Per-operation stage timing lifetime/coverage");
  auto audit_root = temporary / "mutable-audit";
  directory(audit_root);
  Lab audit(audit_root, false);
  auto interrupted = audit.results / "mutable/interrupted";
  directory(interrupted);
  save(audit.results / "lab.json", {{"generation", "active"}});
  save(interrupted / "config.json", {{"generation", "active"},
                                     {"rows", 1000000},
                                     {"source_sha256", Json::object()}});
  Json prerequisite = {{"base_generation", "active"},
                       {"rows", 1000000},
                       {"source_sha256", Json::object()}};
  save(interrupted / "failure.json", {{"passed", false}});
  rejects([&] { functional_prerequisites(audit, prerequisite); },
          "failed functional prerequisite");
  fs::remove(interrupted / "failure.json");
  rejects([&] { functional_prerequisites(audit, prerequisite); },
          "incomplete functional prerequisite");
  rejects([&] { verify_archives(audit); },
          "mutable state without verified archive");
  Json environment = {
      {"created_ns", 1},
      {"disk_class", "fixture"},
      {"kubernetes", "none"},
      {"topology", "local"},
      {"source_revision", "original"},
      {"host",
       Json::array({"Darwin", "private-hostname", "kernel", "build", "arm64"})},
      {"docker_info",
       {{"ServerVersion", "runtime"},
        {"KernelVersion", "kernel"},
        {"Architecture", "arm64"},
        {"NCPU", 8},
        {"MemTotal", 16000},
        {"Driver", "overlay"},
        {"CgroupVersion", "2"}}},
      {"versions",
       {{"postgres", Json::array({Json::array({"version"}),
                                  Json({{"kind", "process-resources"}})})}}},
      {"images_and_limits",
       {{"cedar",
         {{"Image", "sha256:pinned"},
          {"HostConfig",
           {{"NanoCpus", 4000000000LL},
            {"Memory", 6LL * 1024 * 1024 * 1024},
            {"MemorySwap", 6LL * 1024 * 1024 * 1024}}},
          {"Config",
           {{"Image", "reference"},
            {"Cmd", Json::array()},
            {"Entrypoint", Json::array()},
            {"Env",
             Json::array({"CEDAR_PASSWORD=secret-token", "PARALLEL=4"})}}},
          {"Mounts", Json::array()}}}}}};
  auto compact = compact_environment(environment);
  require(compact.at("databases").at("cedar").at("cpus") == 4 &&
              compact.at("databases").at("cedar").at("tuning_environment") ==
                  Json({{"PARALLEL", "4"}}),
          "Environment limits/tuning changed");
  require(compact.dump().find("secret-token") == std::string::npos &&
              compact.dump().find("private-hostname") == std::string::npos,
          "Environment summary exposed secrets/hostname");
}
} // namespace cedar::mutable_workload
