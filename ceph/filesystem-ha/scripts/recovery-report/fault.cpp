#include "evidence.hpp"
#include "report.hpp"
#include <algorithm>
#include <cmath>
#include <set>
#include <sstream>
#include <tuple>
#include <vector>
namespace recovery_report {
std::string_view fault_source_sha256() { return REPORT_SOURCE_SHA256; }
namespace {
using nlohmann::json;
using namespace detail;
std::uint64_t decimal(const std::string &value) {
  require(!value.empty() &&
              value.find_first_not_of("0123456789") == std::string::npos,
          "invalid diskstats integer");
  return std::stoull(value);
}

json active_mds(const json &observed) {
  const auto &filesystems = observed.at("filesystems");
  require(filesystems.is_array(), "invalid Ceph filesystem roster");
  const json *selected = nullptr;
  for (const auto &fs : filesystems) {
    const auto &mds = fs.at("mdsmap");
    if (mds.at("fs_name") != "labfs")
      continue;
    require(!selected, "duplicate labfs MDS map");
    selected = &mds;
  }
  require(selected && selected->at("info").is_object(),
          "labfs MDS map unavailable");
  json active = json::array();
  for (const auto &[key, daemon] : selected->at("info").items())
    if (daemon.at("state") == "up:active") {
      const auto gid = count(daemon.at("gid"));
      const auto &ranks = selected->at("in");
      require(gid > 0 && count(daemon.at("rank")) == 0 &&
                  key == "gid_" + std::to_string(gid) &&
                  count(selected->at("up").at("mds_0")) == gid &&
                  ranks.is_array() && ranks.size() == 1 &&
                  count(ranks[0]) == 0 && daemon.at("name").is_string() &&
                  !daemon.at("name").get_ref<const std::string &>().empty() &&
                  active.empty(),
              "invalid active MDS name/GID");
      active.push_back(daemon);
    }
  require(active.size() <= 1, "unexpected active MDS count");
  return active;
}

std::uint64_t recent_operations(const json &input) {
  const auto &status = input.at("status");
  const auto &after = input.at("after");
  const auto pid = decimal(status.at("MainPID").get<std::string>());
  const auto start =
      decimal(status.at("ExecMainStartTimestampMonotonic").get<std::string>());
  require(pid > 1 && start > 0 && status.at("SubState") == "running" &&
              status.at("ActiveState") == "active" &&
              after.at("MainPID") == status.at("MainPID") &&
              after.at("ExecMainStartTimestampMonotonic") ==
                  status.at("ExecMainStartTimestampMonotonic") &&
              after.at("SubState") == "running" &&
              after.at("ActiveState") == "active",
          "workload actor exited or changed during log capture");
  const auto role = input.at("role").get<std::string>();
  const auto run = input.at("run").get<std::string>();
  require(role == "writer" || role == "reader", "unknown workload actor role");
  const auto &phase = input.at("phase");
  require(phase.is_null() || phase.is_string(), "invalid workload phase");
  const auto &raw = input.at("log").get_ref<const std::string &>();
  require(raw.find('\0') == raw.npos, "NUL in workload log");
  std::istringstream log(raw);
  std::uint64_t operations = 0;
  std::set<std::uint64_t> acknowledged;
  std::set<std::tuple<std::string, std::uint64_t, std::uint64_t>>
      successful_reads;
  for (std::string line; detail::read_line(log, line);) {
    if (log.eof())
      break;
    if (!line.starts_with('{'))
      continue;
    const auto event = json::parse(line);
    if (!phase.is_null() && event.value("phase_start", json()) != phase)
      continue;
    if (role == "writer" && event.value("event", json()) == "ack") {
      require(event.at("run") == run &&
                  acknowledged.insert(count(event.at("sequence"))).second,
              "foreign or duplicate writer acknowledgement");
      ++operations;
    } else if (role == "reader" && event.value("event", json()) == "read" &&
               event.value("result", json()) == "ok") {
      const auto path = event.at("path").get<std::string>();
      const auto start_ms = count(event.at("utc_start_ms"));
      const auto end_ms = count(event.at("utc_end_ms"));
      require(!path.empty() && end_ms >= start_ms &&
                  successful_reads.emplace(path, start_ms, end_ms).second,
              "invalid or duplicate independent read");
      ++operations;
    }
  }
  require(log.eof() && !log.bad(), "workload log read failed");
  return operations;
}
json operations(const fs::path &path, const fs::path &root,
                const std::string &role) {
  std::ifstream input(owned(path, root));
  require(static_cast<bool>(input), "cannot read operation log");
  std::map<std::string, std::vector<double>> phases;
  std::vector<std::uint64_t> stamps;
  std::set<std::uint64_t> sizes;
  std::uint64_t rows = 0, successes = 0, bytes = 0;
  for (std::string line; detail::read_line(input, line);) {
    if (!line.starts_with('{'))
      continue;
    const auto row = json::parse(line);
    const auto event = row.value("event", std::string());
    if (event != "ack" && event != "ambiguous" && event != "read")
      continue;
    ++rows;
    const auto duration = row.at("duration_ms").get<double>();
    require(std::isfinite(duration), "invalid operation latency");
    phases[row.at("phase_start").get<std::string>()].push_back(duration);
    if (row.contains("bytes"))
      sizes.insert(count(row["bytes"]));
    if (event == "ack" || row.value("result", json()) == "ok") {
      ++successes;
      stamps.push_back(count(row.at("utc_end_ms")));
      add(bytes, count(row.value("bytes", json(0))));
    }
  }
  require(input.eof() && !input.bad(), "operation log read failed");
  json summaries = json::object();
  for (auto &[phase, times] : phases) {
    std::sort(times.begin(), times.end());
    json latency = json::object();
    for (const auto &[name, quantile] :
         std::array<std::pair<const char *, double>, 4>{
             {{"p50", .5}, {"p95", .95}, {"p99", .99}, {"max", 1}}})
      latency[name] = times.at(
          static_cast<std::size_t>(std::ceil(times.size() * quantile)) - 1);
    summaries[phase.empty() ? "startup" : phase] = {
        {"operations", times.size()}, {"latency_ms_nearest_rank", latency}};
  }
  std::sort(stamps.begin(), stamps.end());
  json gap = nullptr;
  for (std::size_t i = 1; i < stamps.size(); ++i) {
    const auto delta = stamps[i] - stamps[i - 1];
    if (gap.is_null() || delta > gap.get<std::uint64_t>())
      gap = delta;
  }
  return {{"operations", rows},
          {"successes", successes},
          {"payload_sizes_bytes", sizes},
          {"successful_payload_bytes", bytes},
          {"errors_or_ambiguous", rows - successes},
          {"max_success_completion_gap_ms", gap},
          {"phases", summaries},
          {"native_unit",
           load(path.parent_path() / (role + "-resources.json"), root)}};
}
} // namespace
json mds_admission(std::string_view mode, const json &input) {
  if (mode == "roles")
    return active_mds(input);
  if (mode == "progress")
    return recent_operations(input);
  if (mode == "stop") {
    if (input.at("ActiveState") == "failed")
      return "failed";
    if (input.at("ActiveState") == "active" &&
        input.at("SubState") == "exited" &&
        decimal(input.at("ExecMainCode").get<std::string>()) == 1 &&
        decimal(input.at("ExecMainStatus").get<std::string>()) == 0 &&
        decimal(input.at("MainPID").get<std::string>()) == 0)
      return "clean";
    return "pending";
  }
  throw std::runtime_error("unknown MDS admission mode");
}
json fault(const std::filesystem::path &root,
           const std::filesystem::path &case_label,
           const std::filesystem::path &resource,
           const std::filesystem::path &native_label) {
  using namespace detail;
  const auto case_path =
      owned(case_label.is_absolute() ? case_label : root / case_label,
            root / "results", true);
  const auto native =
      owned(native_label.is_absolute() ? native_label : root / native_label,
            root / "results");
  const auto fault_file =
      fs::exists(case_path / "killed.json") ? "killed.json" : "injection.json";
  std::map<fs::path, std::string> pinned;
  for (const auto &path : std::array<fs::path, 10>{
           case_path / "result.json", case_path / fault_file,
           case_path / "writer.log", case_path / "reader.log",
           resource.is_absolute() ? resource : root / resource, native,
           case_path / "status.json", case_path / "writer-resources.json",
           case_path / "reader-resources.json",
           root / "files-workload/main.cpp"})
    pinned[path.lexically_normal()] = digest(path, root);
  std::set<fs::path> absent;
  if (std::string_view(fault_file) == "injection.json") {
    require(fs::symlink_status(case_path / "killed.json").type() ==
                fs::file_type::not_found,
            "invalid unused killed evidence");
    absent.insert(case_path / "killed.json");
  }
  for (const auto *name : {"reboot.json", "replacement.json", "degraded.json",
                           "transient-health.json"}) {
    const auto path = case_path / name;
    if (fs::symlink_status(path).type() == fs::file_type::not_found)
      absent.insert(path);
    else
      pinned[path.lexically_normal()] = digest(path, root);
  }
  const auto metrics = resources(root, resource), storage = load(native, root);
  if (metrics.contains("observer_completion_evidence")) {
    const auto receipt =
        (root / metrics.at("observer_completion_evidence").get<std::string>())
            .lexically_normal();
    const auto sha = digest(receipt, root);
    require(sha == metrics.at("observer_completion_sha256").get<std::string>(),
            "native resource completion changed before fault report");
    pinned[receipt] = sha;
  }
  json pools = json::object();
  for (const auto &pool : storage.at("df").at("pools"))
    pools[pool.at("name").get<std::string>()] = pool.at("stats");
  json scsi{{"read_ios", 0},
            {"write_ios", 0},
            {"read_bytes", 0},
            {"write_bytes", 0},
            {"device_io_ms", 0}},
      boots = json::object();
  for (const auto &[node, guest] : storage.at("guests").items()) {
    require(guest.contains("boot_id") && guest.at("boot_id").is_string() &&
                !guest.at("boot_id").get_ref<const std::string &>().empty(),
            "missing guest boot identity");
    boots[node] = guest.at("boot_id");
    std::istringstream lines(guest.at("diskstats").get<std::string>());
    for (std::string line; std::getline(lines, line);) {
      std::istringstream fields(line);
      std::vector<std::string> values;
      for (std::string item; fields >> item;)
        values.push_back(item);
      require(values.size() >= 2, "invalid diskstats line");
      if (decimal(values[0]) != 8 || decimal(values[1]) % 16)
        continue;
      require(values.size() >= 13, "short whole-SCSI diskstats line");
      for (const auto &[key, index, scale] :
           std::array<std::tuple<const char *, std::size_t, std::uint64_t>, 5>{
               {{"read_ios", 3, 1},
                {"write_ios", 7, 1},
                {"read_bytes", 5, 512},
                {"write_bytes", 9, 512},
                {"device_io_ms", 12, 1}}}) {
        require(values[index].find_first_not_of("0123456789") ==
                    std::string::npos,
                "invalid diskstats counter");
        const auto n = decimal(values[index]);
        require(n <= UINT64_MAX / scale, "disk counter overflow");
        auto total = count(scsi[key]);
        add(total, n * scale);
        scsi[key] = total;
      }
    }
  }
  json totals = json::object(), guests = json::array();
  for (const auto &actor : metrics.at("actors")) {
    const auto guest = actor.at("name").get<std::string>().find("guests-") !=
                       std::string::npos;
    if (guest)
      guests.push_back(actor);
    for (const auto &[key, value] : actor.at("counter_deltas").items()) {
      if (key.starts_with("network_") && !guest)
        continue;
      if (key == "cpu_core_s")
        totals[key] = totals.value(key, 0.0) + value.get<double>();
      else {
        auto total = count(totals.value(key, json(0)));
        add(total, count(value));
        totals[key] = total;
      }
    }
  }
  std::uint64_t apparent = 0, allocated = 0;
  for (const auto &disk : storage.at("virtual_disks")) {
    add(apparent, count(disk.at("apparent_bytes")));
    add(allocated, count(disk.at("allocated_bytes")));
  }

  auto limits = metrics.at("limits");
  for (
      const auto &limit : json::parse(
          R"LIMITS(["Docker CPU includes QEMU TCG emulation and guests; native unit CPU is inside guest kernels. These scopes cannot be added.", "Native storage counters are cumulative at the identified snapshot, not fault-only deltas.", "Guest SCSI counters include all owned whole SCSI disks, including unused spares and provisioning; OS root disks and device-mapper duplicates are excluded. Per-daemon io.stat is unavailable because IOAccounting was not enabled for those native daemon units.", "Historical immutable files are read during the fault; new live ACKs are reconciled by fresh clients afterwards.", "Sampling misses very short controls, builder work and sub-second peaks; physical disk latency is unavailable.", "Native PG placement proves the declared three-host layout, not independent raw replica hashes or a completed deep scrub.", "Completion gaps include the intentional 100 ms think time and controller polling. Percentiles are diagnostic samples, not steady-state benchmark estimates."])LIMITS"))
    limits.push_back(limit);
  json evidence = json::object();

  for (const auto &label : std::array<fs::path, 6>{
           case_label / "result.json", case_label / fault_file,
           case_label / "writer.log", case_label / "reader.log", resource,
           native_label})
    evidence[label.generic_string()] = pinned.at(
        (label.is_absolute() ? label : root / label).lexically_normal());
  if (metrics.contains("observer_completion_evidence"))
    evidence[metrics.at("observer_completion_evidence").get<std::string>()] =
        metrics.at("observer_completion_sha256");
  json result{
      {"classification", "correctness/recovery diagnostic; no comparative "
                         "performance qualification"},
      {"execution_status", load(case_path / "status.json", root)},
      {"case", case_label.generic_string()},
      {"result", load(case_path / "result.json", root)},
      {"writer", operations(case_path / "writer.log", root, "writer")},
      {"reader", operations(case_path / "reader.log", root, "reader")},
      {"environment", metrics.at("environment").at("environment")},
      {"docker_observation",
       {{"path", resource.generic_string()},
        {"counter_deltas", totals},
        {"sampled_aggregate_memory_peak_bytes",
         metrics.at("sampled_aggregate_memory_peak_bytes")},
        {"guest_vm_actor", guests}}},
      {"storage",
       {{"guest_scsi_lifetime", scsi},
        {"native_snapshot", native_label.generic_string()},
        {"guest_boot_ids", boots},
        {"ceph_raw_used_bytes",
         storage.at("df").at("stats").at("total_used_raw_bytes")},
        {"file_data", pools.at("labfs_data")},
        {"metadata", pools.at("labfs_meta")},
        {"qcow2_apparent_bytes", apparent},
        {"qcow2_allocated_bytes", allocated},
        {"codec", "none"},
        {"compression_ratio", nullptr},
        {"compression_note",
         "Both CephFS pool compression counters are reported; no compressed "
         "counterpart or compression CPU comparison was run."}}},
      {"limits", limits},
      {"evidence_sha256", evidence},
      {"application_source_sha256",
       pinned.at((root / "files-workload/main.cpp").lexically_normal())}};
  if (metrics.contains("observer_completion_sha256")) {
    result["docker_observation"]["observer_completion_sha256"] =
        metrics.at("observer_completion_sha256");
    result["docker_observation"]["counter_epoch_scope"] =
        metrics.at("counter_epoch_scope");
  }
  if (fs::exists(case_path / "reboot.json"))
    result["guest_reboot"] = load(case_path / "reboot.json", root);
  if (fs::exists(case_path / "replacement.json")) {
    const auto plan = load(case_path / "replacement.json", root);
    auto replacement = plan;
    replacement["affected_nonempty_pgs"] = json::array();
    for (const auto &pg : plan.at("affected_nonempty_pgs"))
      replacement["affected_nonempty_pgs"].push_back(
          {{"pgid", pg.at("pgid")},
           {"state", pg.at("state")},
           {"acting", pg.at("acting")},
           {"objects", pg.at("stat_sum").at("num_objects")}});
    replacement["plan_sha256"] = pinned.at(case_path / "replacement.json");
    result["native_replacement"] = replacement;
  }
  if (fs::exists(case_path / "degraded.json")) {
    const auto observations = load(case_path / "degraded.json", root);
    require(!observations.empty(), "missing degraded observation");
    const auto &last = observations.back();
    result["observed_member_loss"] = {
        {"elapsed_s", last.at("elapsed_s")},
        {"osdmap", last.at("status").at("osdmap")},
        {"pg_states", last.at("status").at("pgmap").at("pgs_by_state")}};
  }
  if (fs::exists(case_path / "transient-health.json"))
    result["transient_health"] =
        load(case_path / "transient-health.json", root);
  for (const auto &[path, sha] : pinned)
    require(digest(path, root) == sha,
            "fault report evidence changed during reduction");
  for (const auto &path : absent)
    require(fs::symlink_status(path).type() == fs::file_type::not_found,
            "fault report optional evidence changed during reduction");
  return result;
}
} // namespace recovery_report
