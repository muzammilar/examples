#include "mutable.hpp"
#include <algorithm>
#include <iostream>
#include <thread>
namespace cedar::mutable_workload {
namespace {
Env merged(Env first, const Env &second) {
  for (const auto &[k, v] : second)
    first[k] = v;
  return first;
}
void actor_budget(const Json &info) {
  const auto &h = info.at("HostConfig");
  require(h.at("NanoCpus") == 1000000000LL &&
              h.at("Memory") == 512 * 1024 * 1024 &&
              h.at("MemorySwap") == 512 * 1024 * 1024,
          "Mutable actor resource budget differs");
}
int64_t successes(const Json &events) {
  return std::count_if(events.begin(), events.end(),
                       [](const Json &e) { return e.at("kind") == "ok"; });
}
} // namespace
MutableCase::MutableCase(Lab &runtime, std::string engine, int64_t window)
    : lab(runtime), backend(std::move(engine)), identity(unique()),
      pairs(window) {
  require(std::find(backends.begin(), backends.end(), backend) !=
              backends.end(),
          "Unknown mutable backend");
  require(identity.size() == 32 && identity.find_first_not_of(
                                       "0123456789abcdef") == std::string::npos,
          "Mutable identity must be 32 lowercase hex characters");
  auto base = load(lab.results / "lab.json");
  require(base.at("phase") == "ready", "Run make docker-up and make up first");
  rows = base.at("rows");
  require(pairs >= 1 && pairs < rows / 200 * 100,
          "Mutable pair window must leave historical pair intact");
  root = lab.results / "mutable" / identity;
  require(!fs::exists(root), "Mutable case directory already exists");
  directory(root);
  schema = "\"mutable_" + identity + "\"";
  owner = backend == "cedar" ? "orders_owner" : "orders_writer";
  env = {{"CEDAR_LAB_DB_HOST", backend},
         {"CEDAR_LAB_ENGINE", backend},
         {"CEDAR_LAB_USER", owner},
         {"CEDAR_LAB_PASSWORD", "Orders-Lab-1"},
         {"CEDAR_LAB_READ_ONLY", "0"},
         {"MUTABLE_RUN_ID", identity},
         {"MUTABLE_PAIRS", std::to_string(pairs)},
         {"ROWS", std::to_string(rows)}};
  config = {
      {"created_ns", now_ns()},
      {"backend", backend},
      {"identity", identity},
      {"generation", base.at("generation")},
      {"rows", rows},
      {"pairs", pairs},
      {"writer_rate", bounded_setting("RATE", 50, 1, 1000)},
      {"reader_rate", bounded_setting("MUTABLE_READ_RATE", 20, 1, 1000)},
      {"backend_contract", load(lab.root / "config/mutable-contract.json")},
      {"source_sha256", source_hashes(lab.root)},
      {"contract",
       "Synchronous repeatable-read transactions. Each paired UPDATE or "
       "DELETE/reinsert and its native receipt commit atomically. External "
       "intent/ACK journal; no mutation retries. Whole group totals stay fixed "
       "while actual queried bodies change."}};
  save(root / "config.json", config);
}
Json MutableCase::command(const Args &args, const Env &extra) {
  try {
    return lab.app(backend, args, merged(env, extra), false, 300);
  } catch (const NativeError &error) {
    save(root / (args.at(0) + "-failed.json"),
         {{"returncode", error.result.code},
          {"stdout", error.result.out},
          {"stderr", error.result.err}});
    throw;
  }
}
void MutableCase::seed() {
  lab.app(backend,
          {"sql", "CREATE SCHEMA " + schema + " AUTHORIZATION " + owner});
  save(root / "seed.json", command({"mutable-seed"}));
  save(root / "negative-controls.json", command({"mutable-controls"}));
}
Json MutableCase::snapshot() {
  auto value = lab.native_snapshot(backend);
  value["base_table_compression"] = value.at("native_compression");
  value.erase("native_compression");
  std::string sql, scope;
  if (backend == "cedar") {
    sql =
        "SELECT "
        "v.attributename,v.encoding,v.generalcompression,v.uncompressedsize,v."
        "encodedsize,v.compressedsize FROM cedardb_compression_info v JOIN "
        "pg_class c ON c.oid=v.oid JOIN pg_namespace n ON n.oid=c.relnamespace "
        "WHERE c.relname='mutable_orders' AND n.nspname='mutable_" +
        identity + "'";
    scope = "Native cold-column statistics for this case's mutable_orders; "
            "empty rows do not establish no compression";
  } else {
    sql = "SELECT "
          "coalesce(pg_column_compression(payload),'none'),count(*),sum(pg_"
          "column_size(payload)) FROM " +
          schema + ".mutable_orders GROUP BY pg_column_compression(payload)";
    scope = "Actual mutable payload storage/compression; tuple, index, "
            "receipt, WAL and base fixture bytes are separate";
  }
  try {
    value["native_compression"] = {{"available", true},
                                   {"query", sql},
                                   {"scope", scope},
                                   {"records", lab.app(backend, {"sql", sql})}};
  } catch (const NativeError &error) {
    value["native_compression"] = {{"available", false},
                                   {"query", sql},
                                   {"scope", scope},
                                   {"stdout", error.result.out},
                                   {"stderr", error.result.err}};
  }
  return value;
}
std::string MutableCase::path(const std::string &name) const {
  return "/results/" +
         (root / name).lexically_relative(lab.results).generic_string();
}
void MutableCase::start() {
  for (const auto &role : Args{"writer", "reader"}) {
    auto id = lab.start_actor(
        lab.project + "-mutable-" + identity.substr(0, 12) + "-" + role,
        {"mutable-" + role, path(role + ".jsonl")}, env, root);
    // Retain identity immediately, including on failed resource checks, so the
    // failure path can stop exactly the task that was actually created.
    actors[role] = id;
    auto info = lab.inspect(id);
    actor_budget(info);
    starts_[role] = info.at("State").at("StartedAt");
    save(root / (role + "-started.json"), info);
  }
}
Json MutableCase::events(const std::string &role) const {
  return journal(root / (role + ".jsonl"), true);
}
void MutableCase::assert_running() {
  for (const auto &[role, id] : actors) {
    auto info = lab.inspect(id);
    require(info.at("State").at("Running") == true,
            "Mutable actor stopped: " + role);
    require(starts_.contains(role) &&
                info.at("State").at("StartedAt") == starts_.at(role),
            "Independent mutable actor restarted");
  }
}
Json MutableCase::progress(Json before) {
  if (before.empty())
    for (const auto &[role, id] : actors) {
      (void)id;
      before[role] = 0;
    }
  auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(30);
  while (std::chrono::steady_clock::now() < deadline) {
    assert_running();
    Json counts = Json::object();
    bool advanced = true;
    for (const auto &[role, id] : actors) {
      (void)id;
      counts[role] = successes(events(role));
      advanced = advanced && counts[role].get<int64_t>() >=
                                 before.at(role).get<int64_t>() + 5;
    }
    if (advanced)
      return counts;
    std::this_thread::sleep_for(std::chrono::milliseconds(100));
  }
  throw std::runtime_error("Mutable reader/writer did not establish progress");
}
void MutableCase::hold(Recorder &recorder, const std::string &label,
                       int seconds) {
  recorder.phase(label);
  auto started = now_ns();
  auto end = std::chrono::steady_clock::now() + std::chrono::seconds(seconds);
  while (std::chrono::steady_clock::now() < end) {
    assert_running();
    std::this_thread::sleep_for(std::chrono::milliseconds(100));
  }
  phases.push_back(
      {{"name", label}, {"started_ns", started}, {"ended_ns", now_ns()}});
  save(root / "phases.json", phases);
}
void MutableCase::close() {
  std::string errors;
  for (const auto &[role, id] : actors)
    if (!cleaned_.contains(role)) {
      try {
        lab.stop_actor(id, root, role);
        save(root / (role + "-stopped.json"),
             load(root / (role + "-inspect.json")));
        cleaned_.insert(role);
      } catch (const std::exception &error) {
        errors += role + ": " + error.what() + "; ";
      }
    }
  require(errors.empty(), errors);
}
Json MutableCase::verify(bool concurrent) {
  if (!concurrent) {
    require(actors.empty(), "Cannot declare active workload absent");
    seal(root / "writer.jsonl", "");
  }
  for (const auto &[mode, name] :
       std::vector<std::pair<std::string, std::string>>{
           {"mutable-export", "rows.csv"},
           {"mutable-receipts", "receipts.csv"}})
    save(root / (mode + ".json"), command({mode, path(name)}));
  auto proof = replay(root, rows, pairs, concurrent);
  proof["compression"] = Json::array();
  for (const auto &name : Args{"rows.csv", "receipts.csv"}) {
    auto compressed = compression(root / name, false);
    proof["compression"].push_back(
        {{"file", name},
         {"codec", "gzip"},
         {"level", 1},
         {"compression_library", compressed.at("compression_library")},
         {"source_bytes", compressed.at("csv_bytes")},
         {"archive_bytes", compressed.at("gzip1_bytes")},
         {"ratio", compressed.at("gzip1_ratio")},
         {"wall_ns",
          int64_t(compressed.at("compression_wall_seconds").get<double>() *
                  1e9)},
         {"cpu_ns",
          int64_t(compressed.at("compression_cpu_seconds").get<double>() *
                  1e9)},
         {"scope",
          "Off-path CSV compressibility, not native engine compression"}});
  }
  save(root / "verification.json", proof);
  return proof;
}
void MutableCase::drop_verified() {
  require(fs::is_regular_file(root / "verification.json"),
          "Cannot drop unverified mutable schema");
  for (const auto &[role, id] : actors) {
    (void)id;
    require(cleaned_.contains(role), "Cannot drop active mutable schema");
  }
  lab.app(backend, {"sql", "DROP SCHEMA " + schema + " CASCADE"});
  save(root / "cleanup.json", {{"schema_dropped_after_verification", true}});
}
Json run_case(Lab &lab, const std::string &backend, bool crash) {
  MutableCase current(lab, backend);
  bool passed = false;
  Json result;
  try {
    auto native_before = lab.native_snapshot(backend);
    Recorder recorder(lab, current.root / "resources.jsonl",
                      {{backend, lab.container(backend).at("Id")}});
    current.seed();
    current.start();
    for (const auto &[role, id] : current.actors)
      recorder.target(role, id);
    current.progress();
    current.hold(recorder, "baseline", 5);
    if (crash) {
      Json before_counts = Json::object();
      for (const auto &[role, id] : current.actors) {
        (void)id;
        before_counts[role] = successes(current.events(role));
      }
      auto before = lab.container(backend);
      auto other = lab.container(backend == "cedar" ? "postgres" : "cedar");
      lab.run({"docker", "kill", "--signal", "KILL", before.at("Id")});
      auto dead = lab.inspect(before.at("Id"));
      save(current.root / "killed.json", dead);
      require(dead.at("State").at("Running") == false &&
                  dead.at("State").at("ExitCode") == 137,
              "Mutable database crash not proved");
      current.hold(recorder, "outage", 5);
      recorder.phase("native-recovery");
      lab.compose({"up", "--detach", "--wait", backend});
      current.progress(before_counts);
      require(lab.container(backend).at("State").at("StartedAt") !=
                  before.at("State").at("StartedAt"),
              "Mutable database generation did not change");
      require(lab.inspect(other.at("Id")).at("State").at("StartedAt") ==
                  other.at("State").at("StartedAt"),
              "Unrelated surviving database restarted");
      current.hold(recorder, "recovered", 10);
    } else {
      recorder.phase("analytics-under-mutations");
      save(current.root / "analytics.json",
           current.command(
               {"mutable-analytics"},
               {{"ANALYTICS_WARMUP_S", "1"}, {"ANALYTICS_DURATION_S", "5"}}));
    }
    current.close();
    recorder.phase("reconciliation");
    auto proof = current.verify();
    auto after = current.snapshot();
    recorder.close();
    Json phases = Json::object();
    for (const auto &phase : current.phases)
      for (const auto &[role, id] : current.actors) {
        (void)id;
        Json selected = Json::array();
        for (const auto &event : current.events(role))
          if (event.value("ended_ns", int64_t{}) <=
              phase.at("ended_ns").get<int64_t>())
            selected.push_back(event);
        phases[phase.at("name").get<std::string>()][role] = phase_summary(
            selected, phase.at("started_ns"), phase.at("ended_ns"));
      }
    for (const auto &phase :
         crash ? Args{"baseline", "recovered"} : Args{"baseline"})
      for (const auto &[role, id] : current.actors) {
        (void)id;
        const auto &stats = phases.at(phase).at(role);
        require(stats.at("ok").at("count").get<int64_t>() >= 5,
                "No independent healthy mutable progress");
        for (const auto &kind : Args{"fail", "ambiguous", "mismatch"})
          require(stats.at(kind).at("count") == 0,
                  "Unexpected request errors in healthy mutable phase");
      }
    if (crash)
      for (const auto &[role, id] : current.actors) {
        (void)id;
        const auto &stats = phases.at("outage").at(role);
        require(stats.at("fail").at("count").get<int64_t>() +
                        stats.at("ambiguous").at("count").get<int64_t>() >
                    0,
                "Both independent actors must observe outage");
      }
    result = {{"passed", false},
              {"scenario_passed", true},
              {"backend", backend},
              {"crash", crash},
              {"proof", proof},
              {"phases", phases},
              {"native_before", native_before},
              {"native_after", after},
              {"resources", summarize(current.root / "resources.jsonl")},
              {"scope", "Functional paired UPDATE/delete-reinsert recovery, "
                        "not performance qualification"}};
    save(current.root / "result.json", result);
    current.drop_verified();
    passed = true;
  } catch (const std::exception &error) {
    const auto original = std::current_exception();
    Json failure = {{"passed", false}, {"error", error.what()}};
    try {
      current.close();
    } catch (const std::exception &cleanup) {
      failure["cleanup_error"] = cleanup.what();
    }
    try {
      save(current.root / "failure.json", failure);
    } catch (const std::exception &publication) {
      std::cerr << "Failed to preserve mutable failure receipt: "
                << publication.what() << '\n';
    }
    std::rethrow_exception(original);
  }
  require(passed, "Mutable functional case incomplete");
  result["passed"] = true;
  save(current.root / "result.json", result);
  std::cout << "Mutable SQL case passed: " << backend << " " << crash << " "
            << current.root << '\n';
  return result;
}
void functional(Lab &lab, bool crash) {
  lab.guard_ready();
  for (const auto &backend : backends)
    run_case(lab, backend, crash);
}
} // namespace cedar::mutable_workload
