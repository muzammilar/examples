#include "evidence.hpp"
#include <iostream>
#include <utility>

namespace {
using namespace lake;
Json compact(const Json &row) {
  const auto &s = row.at("snapshot");
  return {{"snapshot", s.at("snapshot")},
          {"metadata", s.at("metadata")},
          {"table_uuid", s.at("table_uuid")},
          {"snapshot_count", s.at("snapshots").size()},
          {"oracle", row.at("oracle")},
          {"spark", row.at("spark")}};
}
Json report(const fs::path &root, Inputs &inputs) {
  std::vector<fs::path> folders;
  for (const auto &entry : fs::directory_iterator(root / "results")) {
    require(!entry.is_symlink(), "Linked phase input ancestry");
    if (!entry.is_directory())
      continue;
    inputs.watch(entry.path());
    if (inputs.exists(entry.path() / "status.json"))
      folders.push_back(entry.path());
  }
  std::sort(folders.begin(), folders.end());
  Json phases = Json::array();
  for (const auto &folder : folders) {
    auto row = inputs.get(folder / "status.json");
    require(row.is_object(), "Invalid phase status");
    row["raw_path"] = folder.lexically_relative(root).generic_string();
    if (row.contains("ended_ns")) {
      const auto start = count(row.at("started_ns")),
                 end = count(row.at("ended_ns"));
      require(end >= start, "Phase wall duration decreased");
      row["wall_s"] = static_cast<double>(end - start) / 1e9;
    } else
      row["wall_s"] = nullptr;
    if (inputs.exists(folder / "source-sha256.json"))
      row["source_manifest_sha256"] =
          inputs.stream(folder / "source-sha256.json", [](std::string_view) {});
    const auto data = logs(inputs, folder);
    const auto before = inputs.exists(folder / "before-cgroups.json"),
               after = inputs.exists(folder / "after-cgroups.json");
    if (before && after) {
      auto resource = resources(inputs, folder, row, data);
      auto combined = resource["native_retained_role_deltas"];
      for (const auto &actor : resource["actor_lifetime_counters"])
        for (const auto *key : {"cpu_us", "rbytes", "wbytes", "rios", "wios"})
          if (actor.at("counters").contains(key)) {
            auto value = combined.contains(key) ? count(combined[key]) : 0;
            add(value, count(actor["counters"][key]));
            combined[key] = value;
          }
      resource["observed_native_plus_actor_lower_bound"] = combined;
      row["resources"] = std::move(resource);
    } else
      row["resources"] = {
          {"unavailable", "No full collector window; see failure/status"}};
    row["_producer_samples"] = data.producers;
    row["_read_samples"] = data.reads;
    if (!data.compactions.empty())
      row["compaction_receipts"] = data.compactions;
    for (const auto *name : {"baseline", "verification", "final-verification",
                             "retained-verify", "post-drain-verification"}) {
      const auto path = folder / (std::string(name) + ".json");
      if (inputs.exists(path))
        row[name] = compact(inputs.get(path));
    }
    if (inputs.exists(folder / "recovery.json")) {
      auto recovery = inputs.get(folder / "recovery.json");
      for (const auto *key : {"final", "frozen_read"})
        recovery[key] = compact(recovery.at(key));
      row["recovery"] = recovery;
    }
    for (const auto *name : {"retention", "candidate-export", "remnants"}) {
      const auto path = folder / (std::string(name) + ".json");
      if (inputs.exists(path))
        row[name] = inputs.get(path);
    }
    if (inputs.exists(folder / "checkpoints.json")) {
      auto native = inputs.get(folder / "checkpoints.json");
      row["native_checkpoints"] = {
          {"counts", native.at("counts")},
          {"restored", native.at("latest").at("restored")}};
    }
    const auto killed_present = inputs.exists(folder / "fault-killed.json"),
               restored_present = inputs.exists(folder / "fault-restored.json");
    if (killed_present && restored_present) {
      const auto killed = inputs.get(folder / "fault-killed.json"),
                 restarted = inputs.get(folder / "fault-restored.json");
      row["fault"] = {{"role", killed.at("Config").at("Labels").at(
                                   "com.docker.compose.service")},
                      {"exit_code", killed.at("State").at("ExitCode")},
                      {"oom", killed.at("State").at("OOMKilled")},
                      {"killed_at", killed.at("State").at("FinishedAt")},
                      {"restarted_at", restarted.at("State").at("StartedAt")}};
    }
    if (inputs.exists(folder / "native-failed-tasks.json")) {
      Json tasks = Json::array();
      for (const auto &task : inputs.get(folder / "native-failed-tasks.json"))
        tasks.push_back({{"stage", task.at("Stage ID")},
                         {"reason", task.at("Task End Reason")}});
      row["failed_spark_tasks"] = tasks;
    }
    std::vector<fs::path> volumes;
    for (const auto &entry : fs::directory_iterator(folder))
      if (entry.path().filename().string().starts_with("volumes-") &&
          entry.path().extension() == ".json")
        volumes.push_back(entry.path());
    std::sort(volumes.begin(), volumes.end());
    if (!volumes.empty()) {
      Json samples = Json::array();
      for (const auto &path : volumes) {
        Json sample = Json::object();
        const auto raw = inputs.get(path);
        for (const auto &[key, value] : raw.items())
          if (!key.starts_with('_'))
            sample[key] = value;
        samples.push_back(sample);
      }
      row["storage_samples"] = samples;
    }
    phases.push_back(std::move(row));
  }
  return {
      {"performance_depth", 3},
      {"phases", phases},
      {"limitations",
       Json::array({"One shared Docker VM, simulated zones and no physical "
                    "power-loss proof.",
                    "Paced one-million-message phases are correctness/recovery "
                    "diagnostics, not sustained capacity.",
                    "Producer timing is a 1000-record ProduceSync batch plus "
                    "local witness work; not individual record latency.",
                    "Pinned reader measures one previously verified Parquet "
                    "body, not full-table SQL or latest-snapshot visibility.",
                    "Snapshot timestamp is allocated before commit; it does "
                    "not prove publication visibility time.",
                    "Per-phase resources include verification and background "
                    "maintenance; one-shot tools are separately reported.",
                    "Native cgroup I/O excludes cache hits; disk service "
                    "time/queue depth and isolated codec CPU unavailable.",
                    "Volume allocation is not unique physical extent usage; "
                    "container temporary-layer peaks and host instrumentation "
                    "overhead are incomplete.",
                    "No all-role HA, independent restore, update/delete "
                    "semantics or destructive orphan expiration."})}};
}
Json request() {
  std::string raw;
  std::array<char, 65536> bytes{};
  while (std::cin.read(bytes.data(), bytes.size()) || std::cin.gcount()) {
    require(raw.size() + std::cin.gcount() <= 8 * 1024 * 1024,
            "Request exceeds 8 MiB");
    raw.append(bytes.data(), std::cin.gcount());
  }
  require(std::cin.eof() && !std::cin.bad() && raw.find('\0') == raw.npos,
          "Invalid report request");
  return Json::parse(raw);
}
} // namespace
int main(int argc, char **argv) {
  try {
    require(resource_source_sha256() == LAKE_REPORT_SOURCE_SHA256,
            "Mixed report source objects");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256")
      std::cout << LAKE_REPORT_SOURCE_SHA256 << '\n';
    else {
      require(argc == 3 || argc == 4,
              "Usage: lake-report-evidence report|resources|parse|memory ROOT "
              "[PHASE]");
      const std::string_view mode(argv[1]);
      Json result;
      if (mode == "parse")
        result = counters(request().at("text").get<std::string>());
      else if (mode == "memory")
        result = memory_bytes(request().at("text").get<std::string>());
      else {
        const auto root = fs::absolute(argv[2]);
        require(fs::canonical(root) == root, "Expected physical report root");
        Inputs inputs(root / "results");
        if (mode == "report") {
          require(argc == 3, "Unexpected report path");
          result = report(root, inputs);
        } else {
          require(mode == "resources" && argc == 4, "Unknown report operation");
          const auto phase = fs::absolute(argv[3]);
          inputs.watch(phase);
          const auto status = inputs.get(phase / "status.json");
          result = resources(inputs, phase, status, logs(inputs, phase, false));
        }
        result = {{"value", result}, {"inputs", inputs.finish()}};
      }
      std::cout << result.dump() << '\n';
    }
    std::cout.flush();
    return std::cout ? 0 : 2;
  } catch (const std::exception &error) {
    std::cerr << "lake-report-evidence: " << error.what() << '\n';
    return 2;
  }
}
