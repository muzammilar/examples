#include "curation.hpp"
#include <cmath>
#include <fstream>
#include <map>
#include <set>
#include <sstream>
#include <stdexcept>
#include <sys/stat.h>
#include <tuple>
#include <vector>

nlohmann::json verify_topology(const nlohmann::json &request);
namespace operator_evidence {
namespace {
using Json = nlohmann::json;
namespace fs = std::filesystem;
void need(bool value, const char *message) {
  if (!value)
    throw std::runtime_error(message);
}
using Stamp =
    std::tuple<std::uint64_t, std::uint64_t, std::int64_t, std::int64_t,
               std::int64_t, std::int64_t, std::int64_t>;
Stamp stamp(const fs::path &path) {
  for (auto p = path;; p = p.parent_path()) {
    need(!fs::is_symlink(fs::symlink_status(p)), "Linked curation evidence");
    if (p == p.root_path())
      break;
  }
  struct stat value{};
  need(::lstat(path.c_str(), &value) == 0 &&
           (S_ISREG(value.st_mode) || S_ISDIR(value.st_mode)),
       "Expected regular curation evidence");
#ifdef __APPLE__
  const auto modified = value.st_mtimespec, changed = value.st_ctimespec;
#else
  const auto modified = value.st_mtim, changed = value.st_ctim;
#endif
  return {value.st_dev,     value.st_ino,   value.st_size,  modified.tv_sec,
          modified.tv_nsec, changed.tv_sec, changed.tv_nsec};
}
std::vector<fs::path> files(const fs::path &root, std::string_view prefix,
                            std::string_view suffix, bool directories = false) {
  std::vector<fs::path> result;
  for (const auto &entry : fs::directory_iterator(root)) {
    const auto name = entry.path().filename().string();
    if (name.starts_with(prefix) && name.ends_with(suffix)) {
      need(!entry.is_symlink(), "Linked curation candidate");
      if (directories && !entry.is_directory())
        continue;
      need(directories ? entry.is_directory() : entry.is_regular_file(),
           "Invalid curation candidate type");
      result.push_back(entry.path());
    }
  }
  return result;
}
fs::path latest(const std::vector<fs::path> &paths) {
  need(!paths.empty(), "Missing curation evidence cohort");
  auto selected = paths.front();
  for (const auto &path : paths)
    if (fs::last_write_time(path) > fs::last_write_time(selected))
      selected = path;
  for (const auto &path : paths)
    need(path == selected ||
             fs::last_write_time(path) != fs::last_write_time(selected),
         "Ambiguous latest curation cohort mtime");
  return selected;
}
std::map<fs::path, Stamp> inventory(const fs::path &root) {
  std::map<fs::path, Stamp> result;
  for (const auto &entry : fs::directory_iterator(root / "results")) {
    const auto name = entry.path().filename().string();
    if (name.starts_with("native-") || name.starts_with("verify-") ||
        name.starts_with("backend-recovery-") ||
        name.starts_with("operator-recovery-")) {
      need(!entry.is_symlink(), "Linked curation cohort");
      if (entry.is_directory()) {
        result[entry.path()] = stamp(entry.path());
        for (const auto &child : fs::directory_iterator(entry.path()))
          if (child.is_regular_file() || child.is_symlink())
            result[child.path()] = stamp(child.path());
      } else
        result[entry.path()] = stamp(entry.path());
    } else if (name.starts_with("resources-") && name.ends_with(".jsonl"))
      result[entry.path()] = stamp(entry.path());
  }
  for (const auto *name :
       {"results/docker-environment.json", "config/upstream.json",
        ".build/source-inventory.json"})
    result[root / name] = stamp(root / name);
  return result;
}
std::uint64_t count(const Json &value) {
  need(value.is_number_unsigned(),
       "Expected exact unsigned qualification count");
  return value.get<std::uint64_t>();
}
void verification(const Json &receipt, const Json &body,
                  std::set<std::string> &names, std::set<std::string> &uids) {
  const auto revision = count(receipt.at("revision")),
             replica = count(receipt.at("replica_index"));
  need(receipt.at("mode") == "verify" && (revision == 1 || revision == 2) &&
           replica < 3,
       "Invalid body verification selector");
  const auto elapsed = receipt.at("elapsed_s").get<double>();
  need(receipt.at("elapsed_s").is_number() && std::isfinite(elapsed) &&
           elapsed >= 0,
       "Invalid verification elapsed time");
  const auto &job = receipt.at("job"), &metadata = job.at("metadata");
  need(job.at("kind") == "Job" && metadata.at("namespace") == "doris-lab" &&
           names.insert(metadata.at("name").get<std::string>()).second &&
           uids.insert(metadata.at("uid").get<std::string>()).second &&
           !metadata.at("uid").get<std::string>().empty() &&
           count(job.at("status").at("succeeded")) == 1 &&
           (!job.at("status").contains("failed") ||
            count(job.at("status").at("failed")) == 0),
       "Duplicate or unsuccessful body verification Job");
  need(metadata.at("name").get<std::string>().starts_with("orders-verify-"),
       "Foreign verification Job name");
  const auto &containers =
      job.at("spec").at("template").at("spec").at("containers");
  need(containers.is_array() && containers.size() == 1 &&
           containers[0].at("args") == Json::array({"verify"}) &&
           containers[0].at("name") == "orders-workload" &&
           containers[0].at("image") == "examples/doris-operator-orders:4.0.8",
       "Mismatched body verification Job");
  std::map<std::string, std::string> env;
  for (const auto &row : containers[0].at("env"))
    need(env.emplace(row.at("name").get<std::string>(),
                     row.at("value").get<std::string>())
             .second,
         "Duplicate verification Job environment");
  need(env.at("EXPECTED_REVISION") == std::to_string(revision) &&
           env.at("REPLICA_INDEX") == std::to_string(replica) &&
           env.at("DORIS_ADDRESS") == "orders-fe-service:9030" &&
           count(body.at("expected_revision")) == revision &&
           count(body.at("fixed_replica_index")) == replica &&
           count(body.at("orders")) == 1000000 &&
           count(body.at("missing")) == 0 && count(body.at("wrong")) == 0 &&
           count(body.at("amount_cents")) ==
               (revision == 1 ? 599500000ULL : 1599500000ULL),
       "Mismatched or failed exact body verification");
}
} // namespace
Json curate(const fs::path &root, const std::string &tested_at) {
  const auto before = inventory(root);
  const auto results = root / "results";
  auto candidates = files(results, "native-", "", true);
  std::erase_if(candidates, [](const fs::path &p) {
    return files(p, "", "-effective-config.json").size() != 3;
  });
  const auto native = latest(candidates);
  Json recoveries = Json::object();
  for (const auto *mode : {"backend", "operator"}) {
    std::vector<fs::path> receipts;
    for (const auto &dir :
         files(results, std::string(mode) + "-recovery-", "", true))
      if (fs::exists(dir / "result.json"))
        receipts.push_back(dir / "result.json");
    const auto receipt = json_file(latest(receipts));
    if (!receipt.at("passed").is_boolean() || receipt.at("passed") != true)
      throw std::runtime_error(std::string(mode) +
                               " recovery receipt did not pass");
    need(receipt.at("passed") == true && receipt.at("passed").is_boolean() &&
             receipt.at("mode") == mode &&
             receipt.at("input_reloaded") == false &&
             receipt.at("database_pod_and_pvc_uids_unchanged") == true,
         "Unqualified recovery receipt");
    recoveries[mode] = receipt;
  }
  Json verifications = Json::array();
  std::map<std::uint64_t, std::set<std::uint64_t>> checked;
  std::set<std::string> names, uids;
  for (const auto &dir : files(results, "verify-", "", true)) {
    if (!fs::exists(dir / "receipt.json"))
      continue;
    const auto receipt = json_file(dir / "receipt.json");
    Json bodies = Json::array();
    std::istringstream log(text_file(dir / "job.log"));
    for (std::string line; std::getline(log, line);)
      if (line.starts_with("{"))
        bodies.push_back(json_text(line));
    need(bodies.size() == 1, "Expected one body verification per Job log");
    verification(receipt, bodies[0], names, uids);
    checked[count(receipt.at("revision"))].insert(
        count(receipt.at("replica_index")));
    Json row;
    for (const auto *key : {"mode", "revision", "replica_index", "elapsed_s"})
      row[key] = receipt.at(key);
    row["body_check"] = bodies[0];
    verifications.push_back(row);
  }
  for (const auto revision : {1ULL, 2ULL})
    need(checked[revision] == std::set<std::uint64_t>{0, 1, 2},
         "Incomplete replica body verification cohort");
  const auto topology_path =
      latest(files(results, "native-topology-", ".json"));
  const auto topology = json_file(topology_path);
  auto topology_request = topology;
  Json placements = Json::array();
  std::map<std::string, std::map<std::string, std::string>> pod_hosts;
  std::map<std::string, std::set<std::string>> pod_names;
  const auto pod_snapshot = json_file(native / "pods.json");
  for (const auto &pod : pod_snapshot.at("items")) {
    const auto &metadata = pod.at("metadata"), &spec = pod.at("spec");
    const auto role =
        metadata.at("labels").value("lab.example/role", std::string());
    if (role != "frontend" && role != "backend")
      continue;
    Json claims = Json::array();
    for (const auto &volume : spec.at("volumes"))
      if (volume.contains("persistentVolumeClaim"))
        claims.push_back(volume.at("persistentVolumeClaim").at("claimName"));
    placements.push_back({{"role", role},
                          {"name", metadata.at("name")},
                          {"worker", spec.at("nodeName")},
                          {"claims", claims}});
    const auto name = metadata.at("name").get<std::string>();
    need(metadata.at("namespace") == "doris-lab" &&
             pod_names[role].insert(name).second &&
             pod_hosts[role]
                 .emplace(pod.at("status").at("podIP").get<std::string>(), name)
                 .second,
         "Duplicate or foreign database Pod identity");
    if (spec.contains("hostname") && spec.contains("subdomain")) {
      const auto host = spec.at("hostname").get<std::string>() + "." +
                        spec.at("subdomain").get<std::string>() +
                        ".doris-lab.svc.cluster.local";
      need(pod_hosts[role].emplace(host, name).second,
           "Duplicate database Pod hostname");
    }
  }
  topology_request["pods"] = placements;
  for (const auto &[field, role] : std::map<std::string, std::string>{
           {"frontends", "frontend"}, {"backends", "backend"}}) {
    std::set<std::string> observed;
    for (const auto &member : topology.at(field)) {
      const auto host = member.at("Host").get<std::string>();
      need(pod_hosts[role].contains(host) &&
               observed.insert(pod_hosts[role].at(host)).second,
           "Native ring differs from retained database Pod identities");
    }
    need(observed == pod_names[role], "Incomplete retained database Pod ring");
  }
  verify_topology(topology_request);
  std::set<std::string> clusters;
  for (const auto &frontend : topology.at("frontends"))
    clusters.insert(frontend.at("ClusterId").get<std::string>());
  need(clusters.size() == 1 && !clusters.begin()->empty() &&
           count(json_text(*clusters.begin())) > 0,
       "Mixed frontend cluster identities");
  Json settings = Json::object();
  const std::set<std::string> backend_roles{"orders-be-0", "orders-be-1",
                                            "orders-be-2"};
  for (const auto &path : files(native, "", "-effective-config.json")) {
    Json config = Json::object();
    for (const auto &row : json_file(path)) {
      need(row.is_array() && row.size() >= 3 && row[0].is_string() &&
               !config.contains(row[0].get<std::string>()),
           "Duplicate native effective setting");
      config[row[0].get<std::string>()] = row[2];
    }
    need(config.at("num_cores") == "1" && config.at("mem_limit") == "2G",
         "Unexpected native backend limits");
    const auto name = path.filename().string();
    const auto role = name.substr(
        0, name.size() - std::string("-effective-config.json").size());
    need(backend_roles.contains(role), "Foreign effective backend setting");
    settings[role] = {{"num_cores", config.at("num_cores")},
                      {"mem_limit", config.at("mem_limit")}};
  }
  need(settings.size() == 3, "Incomplete backend settings");
  const auto reduced = native_resources(root, native);
  Json histories = Json::array();
  for (const auto &path : files(results, "resources-", ".jsonl"))
    histories.push_back(resource_history(root, path));
  need(!histories.empty(), "Missing resource histories");
  const auto docker = json_file(results / "docker-environment.json");
  Json environment = Json::object();
  for (const auto *key : {"NCPU", "MemTotal", "KernelVersion", "Architecture",
                          "OperatingSystem", "Driver", "ServerVersion"})
    environment[key] = docker.value(key, Json(nullptr));
  environment["disk_class"] =
      "Docker Desktop VM overlay; underlying device unmeasured";
  environment["co_tenancy"] =
      "Only this example lab active; kind workers share one VM";
  std::set<std::string> versions;
  for (const auto &row : topology.at("frontends"))
    versions.insert(row.at("Version").get<std::string>());
  Json kernels = Json::object();
  for (const auto &path : files(native, "", "-kernel.txt"))
    kernels[path.filename().string()] = text_file(path);
  Json report;
  report = Json::parse(
      R"REPORT({
  "qualification": "Initial quiesced-data correctness and recovery diagnostics; no performance comparison or production-readiness qualification",
  "compression_ratio": {
    "value": null,
    "reason": "Native table stats are asynchronous and no matching native uncompressed/compressed payload counters were qualified; directory bytes include metadata and obsolete versions."
  },
  "failed_setup_findings": [
    "Initial kind all-platform import referenced missing foreign-platform content; explicit native-platform import succeeded.",
    "Pod-ready BEs initially returned No available backends; failed setup Job retained. A bounded native capacity gate succeeded without resetting storage or seeding early."
  ],
  "limitations": [
    "All workers share one Docker VM; no independent host/power-loss or backup qualification.",
    "Eight hash tablets are triplicated on three BEs; capacity scale-out and tenant-exclusive placement are unqualified.",
    "Fresh Go Jobs do not clear native or shared VM caches; verified cold-read performance remains unrun.",
    "Finite bulk SQL commands each have one ACK; no external per-row witness or continuous writer during faults.",
    "CPU/Pod memory samples and current-container cgroup peaks differ; startup/exit gaps and counter resets make observed totals lower bounds.",
    "Network raw counters are saved but not aggregated; block I/O service latency, complete short-lived Go CPU/memory and whole build/import resource costs are incomplete.",
    "SHOW DATA can lag successful exact reads; it must not replace the independent row oracle or be treated as a compression measurement.",
    "Existing VM max_map_count is 262144; no privileged host sysctl changes. The small fixture does not qualify upstream production kernel sizing.",
    "Retained repeated setup, scaling, FE/whole-node/disk/quorum loss, partitions, upgrades, pressure, independent restore and fair comparative performance remain unrun."
  ]
})REPORT");
  report["environment"] = environment;
  report["tested_at_utc"] = tested_at;
  report["pins"] = json_file(root / "config/upstream.json");
  report["versions"] = json_file(native / "versions.json");
  report["native_engine_versions"] = versions;
  report["mysql_compatibility_version"] = text_file(native / "version.tsv");
  report["effective_backend_settings"] = settings;
  report["native_topology"] = topology;
  report["full_body_verifications"] = verifications;
  report["recoveries"] = recoveries;
  report["native_storage_directories"] = reduced.at("storage");
  report["native_current_container_cgroups"] = reduced.at("cgroups");
  report["resource_histories"] = histories;
  report["show_data_raw"] = text_file(native / "data.tsv");
  report["show_create_table_raw"] = text_file(native / "table.tsv");
  report["kernel_limits"] = kernels;
  report["source_inventory"] = json_file(root / ".build/source-inventory.json");
  need(inventory(root) == before, "Curation evidence changed during assembly");
  return report;
}
} // namespace operator_evidence
