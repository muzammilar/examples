#include "cedar.hpp"
#include <algorithm>
#include <numeric>
#include <sstream>
namespace cedar {
static std::string section(const std::string &text, const std::string &start,
                           const std::string &end) {
  auto at = text.find(start);
  require(at != std::string::npos, "Missing native snapshot marker " + start);
  at += start.size();
  auto until = text.find(end, at);
  return text.substr(at, until == std::string::npos ? std::string::npos
                                                    : until - at);
}
Json native_values(const Json &value) {
  auto text =
      value.at("native_counters_disk_and_main_process").get<std::string>();
  auto disk = section(text, "__DISK\n", "__FILESYSTEM");
  std::istringstream lines(disk);
  uint64_t logical, allocated;
  std::string path;
  require(bool(lines >> logical >> path >> allocated >> path),
          "Incomplete database allocation");
  require(text.find("__PROCESS\n") != std::string::npos,
          "Missing PID1 snapshot marker");
  auto process = text.substr(text.find("__PROCESS\n") + 10);
  Json memory = {{"VmRSS", nullptr}, {"VmHWM", nullptr}};
  std::istringstream status(process);
  std::string line;
  while (std::getline(status, line)) {
    std::istringstream fields(line);
    std::string key, unit;
    uint64_t bytes;
    if (fields >> key && (key == "VmRSS:" || key == "VmHWM:")) {
      require(bool(fields >> bytes >> unit) && unit == "kB",
              "Unexpected Linux memory units");
      memory[key.substr(0, key.size() - 1)] = bytes * 1024;
    }
  }
  auto peak = std::stoull(section(text, "__memory.peak\n", "\n"));
  return {{"pid1_memory_bytes", memory},
          {"pid1_status", process},
          {"pid1_memory_scope",
           "Linux /proc/1/status snapshot and lifetime high-water RSS for PID "
           "1 only. Both databases have additional processes: the live CedarDB "
           "audit found a much larger second cedardb process, and PostgreSQL "
           "has backend/worker processes. PID 1 RSS is not whole-engine RSS. "
           "Use cgroup charged memory for whole-database comparisons; RSS is "
           "not heap size."},
          {"database_logical_bytes", logical},
          {"database_allocated_bytes", allocated},
          {"cgroup_peak_memory_bytes_since_last_start", peak},
          {"native_compression", value.at("native_compression")},
          {"native_counter_text", text.substr(0, text.find("__PROCESS"))},
          {"image_id", value.at("container").at("Image")},
          {"image_reference", value.at("container").at("Config").at("Image")},
          {"cpus",
           value.at("container").at("HostConfig").at("NanoCpus").get<double>() /
               1e9},
          {"memory_limit_bytes",
           value.at("container").at("HostConfig").at("Memory")}};
}
std::string table(const Args &head, const std::vector<Args> &rows) {
  auto row = [](const Args &values) {
    std::string out = "| ";
    for (std::size_t i = 0; i < values.size(); ++i) {
      if (i)
        out += " | ";
      out += values[i];
    }
    return out += " |";
  };
  auto result = row(head) + "\n|";
  for (std::size_t i = 0; i < head.size(); ++i)
    result += "---|";
  for (const auto &values : rows)
    result += "\n" + row(values);
  return result;
}
static Json compact(Json value) {
  value.erase("observed_live_ids");
  value.erase("export_process");
  return value;
}
void publish_recovery(Lab &lab) {
  auto state = load(lab.results / "lab.json");
  require(state.at("phase") == "ready", "Fixture not fully initialized");
  std::map<std::pair<std::string, std::string>, std::pair<int64_t, fs::path>>
      selected;
  unsigned candidates = 0;
  for (const auto &entry : fs::directory_iterator(lab.results / "histories")) {
    auto path = entry.path() / "meta.json";
    if (!fs::exists(path))
      continue;
    auto meta = load(path);
    if (meta.value("generation", "initial") !=
        state.at("generation").get<std::string>())
      continue;
    require(!fs::exists(entry.path() / "failure.json"),
            "Qualification generation contains a failed case");
    auto action = meta.at("action").get<std::string>();
    if (action != "graceful" && action != "crash" && action != "backup")
      continue;
    ++candidates;
    auto key = std::pair{meta.at("backend").get<std::string>(), action};
    auto created = meta.at("created_ns").get<int64_t>();
    if (!selected.contains(key) || selected[key].first < created)
      selected[key] = {created, entry.path()};
  }
  require(selected.size() == 6, "Operational cohort incomplete");
  Json cases = Json::array();
  int64_t earliest = INT64_MAX;
  std::set<std::string> actor_images;
  for (const auto &backend : backends)
    for (const auto &action : {"graceful", "crash", "backup"}) {
      auto [created, path] = selected.at({backend, action});
      earliest = std::min(earliest, created);
      auto result = load(path / "result.json");
      require(result.at("passed") == true &&
                  result.at("verification").at("missing_required_acks") == 0,
              "Case failed full readback");
      Json before = Json::object(), after = Json::object(),
           actors = Json::object(), totals = Json::object();
      auto before_raw = load(path / "before.json"),
           after_raw = load(path / "after.json");
      for (const auto &[name, value] : before_raw.items())
        before[name] = native_values(value);
      for (const auto &[name, value] : after_raw.items()) {
        after[name] = native_values(value);
        require(after[name]["cpus"] == 4 && after[name]["memory_limit_bytes"] ==
                                                6ULL * 1024 * 1024 * 1024,
                "Database budgets differ");
      }
      for (const auto &role : {"writer", "reader"}) {
        auto actor = load(path / (std::string(role) + "-inspect.json"));
        require(actor.at("HostConfig").at("NanoCpus") == 1000000000 &&
                    actor.at("HostConfig").at("Memory") == 512 * 1024 * 1024,
                "Workload budgets differ");
        actor_images.insert(actor.at("Image"));
        require(fs::exists(path / (std::string(role) + ".jsonl")),
                "Missing final witness");
        auto events = journal(path / (std::string(role) + ".jsonl"));
        Json counts = Json::object();
        for (const auto &kind :
             {"intent", "ok", "fail", "ambiguous", "mismatch"}) {
          unsigned count = 0;
          for (const auto &e : events)
            count += e.at("kind") == kind;
          counts[kind] = count;
        }
        require(counts["mismatch"] == 0, "Body mismatch in successful output");
        totals[role] = counts;
        actors[role] = {
            {"image_id", actor.at("Image")},
            {"cpus", 1},
            {"memory_limit_bytes", 512 * 1024 * 1024},
            {"process_resources",
             json_lines(read(path / (std::string(role) + ".log")))}};
        for (const auto &p : load(path / "phases.json"))
          for (const auto &kind : {"ok", "fail", "ambiguous", "mismatch"}) {
            std::vector<double> values;
            for (const auto &e : events)
              if (e.at("kind") == kind &&
                  e.at("started_ns") >= p.at("started_ns") &&
                  e.at("started_ns") < p.at("ended_ns"))
                values.push_back(e.at("elapsed_ns").get<double>() / 1e6);
            result["phases"][role][p.at("name").get<std::string>()][kind]
                  ["mean_ms"] =
                      values.empty() ? Json()
                                     : Json(std::accumulate(values.begin(),
                                                            values.end(), 0.0) /
                                            double(values.size()));
          }
      }
      auto raw = journal(path / "resources.jsonl");
      Json phase_resources = Json::object();
      std::set<std::string> phases;
      for (const auto &r : raw)
        phases.insert(r.at("phase"));
      for (const auto &phase : phases) {
        Json subset = Json::array();
        for (const auto &r : raw)
          if (r.at("phase") == phase)
            subset.push_back(r);
        phase_resources[phase] = summarize_records(subset);
      }
      Json c = {{"backend", backend},
                {"action", action},
                {"history", path.filename().string()},
                {"verification", compact(result.at("verification"))},
                {"operation_totals", totals},
                {"phases", result.at("phases")},
                {"longest_success_gap_seconds",
                 result.at("longest_success_gap_seconds")},
                {"restore_summary", result.value("restore_summary", Json())},
                {"actors", actors},
                {"native_after", after},
                {"native_before", before},
                {"resources", summarize_records(raw)},
                {"phase_resources", phase_resources}};
      if (std::string(action) == "backup") {
        auto restored = load(path / "restored-data.json");
        require(restored.at("missing_required_acks") == 0 &&
                    fs::exists(path / "restore-write-rejected.json"),
                "Restore/read-only proof incomplete");
        c["restored"] = compact(restored);
        c["restored_native"] =
            native_values(load(path / "restored-native.json"));
        c["backup_client"] = load(path / "native-backup.json");
        c["maintenance"] = Json::array();
        for (const auto &entry : fs::directory_iterator(path))
          if (entry.path().filename().string().starts_with("maintenance-") &&
              entry.path().extension() == ".json")
            c["maintenance"].push_back(load(entry.path()));
        require(!c["maintenance"].empty(), "Missing maintenance costs");
      }
      cases.push_back(c);
    }
  require(actor_images.size() == 1, "Mixed workload image cohort");
  Json header;
  int64_t latest = 0;
  for (const auto &entry : fs::directory_iterator(lab.results))
    if (entry.path().filename().string().starts_with("environment-") &&
        entry.path().extension() == ".json") {
      auto value = load(entry.path());
      auto created = value.at("created_ns").get<int64_t>();
      if (created <= earliest && created > latest) {
        latest = created;
        header = value;
      }
    }
  require(!header.is_null(), "Missing environment header");
  auto current = source_hashes(lab.root);
  require(header.at("source_sha256") == current,
          "Current source differs from tested source; historical records must "
          "remain historical");
  auto generation =
      lab.results / "generations" / state.at("generation").get<std::string>();
  Json controls = Json::array();
  for (const auto &entry :
       fs::directory_iterator(lab.results / "driver-controls")) {
    auto d = load(entry.path());
    if (d.at("generation") == state.at("generation")) {
      require(d.at("passed") == true, "Driver controls failed");
      controls.push_back(d);
    }
  }
  require(!controls.empty(), "Missing driver controls");
  Json output = {
      {"format_version", 2},
      {"generation", state.at("generation")},
      {"created_ns", now_ns()},
      {"dataset",
       {{"seed_rows_per_backend", state.at("rows")},
        {"customers", 10000},
        {"payload_bytes", 256}}},
      {"versions", header.at("versions")},
      {"environment", header},
      {"contract", load(lab.root / "config/contract.json")},
      {"cases", cases},
      {"additional_passed_histories_in_fixture", candidates - cases.size()},
      {"setup_resources", summarize(generation / "setup-resources.jsonl")},
      {"driver_controls", controls},
      {"tested_runtime_source_sha256", header.at("source_sha256")},
      {"limits", "Single-host recovery observations, not HA/capacity or a "
                 "performance winner. Native resource epochs required for new "
                 "samples; old historical findings and source hashes remain "
                 "unchanged in VERIFIED_RESULTS.json."}};
  save(lab.root / "reports/CPP_VERIFIED_RESULTS.json", output);
}
} // namespace cedar
