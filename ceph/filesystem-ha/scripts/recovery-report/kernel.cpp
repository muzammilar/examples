#include "evidence.hpp"
#include "report.hpp"
#include <algorithm>
#include <boost/multiprecision/cpp_int.hpp>
#include <cmath>
#include <map>
#include <set>
#include <vector>
namespace recovery_report {
std::string_view kernel_source_sha256() { return REPORT_SOURCE_SHA256; }
namespace {
using namespace detail;
// Bind each parsed byte stream and recheck its digest before returning a
// report.
class Inputs {
  fs::path root;
  std::map<fs::path, std::string> hashes;
  struct Selection {
    fs::path directory;
    bool recursive;
    std::string prefix, suffix;
    std::vector<fs::path> paths;
  };
  std::vector<Selection> selections;
  std::vector<fs::path> scan(const Selection &s) const {
    std::vector<fs::path> paths;
    const auto accept = [&](const auto &entry) {
      const auto name = entry.path().filename().string();
      if (name.starts_with(s.prefix) && name.ends_with(s.suffix))
        paths.push_back(owned(entry.path(), root));
    };
    if (s.recursive) {
      for (const auto &e : fs::recursive_directory_iterator(s.directory))
        accept(e);
    } else {
      for (const auto &e : fs::directory_iterator(s.directory))
        accept(e);
    }
    std::sort(paths.begin(), paths.end());
    return paths;
  }

public:
  explicit Inputs(const fs::path &path) : root(fs::canonical(path)) {}
  fs::path file(const fs::path &path) const {
    return owned(path.is_absolute() ? path : root / path, root);
  }
  fs::path directory(const fs::path &path) const {
    return owned(path.is_absolute() ? path : root / path, root, true);
  }
  std::string sha(const fs::path &path) {
    const auto p = file(path);
    if (!hashes.contains(p))
      hashes[p] = digest(p, root);
    return hashes.at(p);
  }
  std::string bytes(const fs::path &path) {
    const auto p = file(path);
    const auto expected = sha(p);
    std::ifstream input(p, std::ios::binary);
    require(bool(input), "cannot read kernel evidence");
    std::string body;
    std::array<char, 65536> block{};
    while (input.read(block.data(), block.size()) || input.gcount()) {
      require(body.size() + input.gcount() <= 32 * 1024 * 1024,
              "kernel evidence exceeds 32 MiB");
      body.append(block.data(), input.gcount());
    }
    require(input.eof() && !input.bad(), "kernel evidence read failed");
    std::array<unsigned char, EVP_MAX_MD_SIZE> hash{};
    unsigned size = 0;
    require(EVP_Digest(body.data(), body.size(), hash.data(), &size,
                       EVP_sha256(), nullptr) == 1,
            "kernel evidence SHA failed");
    std::ostringstream encoded;
    encoded << std::hex << std::setfill('0');
    for (unsigned i = 0; i < size; ++i)
      encoded << std::setw(2) << unsigned(hash[i]);
    require(encoded.str() == expected,
            "kernel evidence changed before parsing");
    return body;
  }
  json get(const fs::path &path) { return json::parse(bytes(path)); }
  json events(const fs::path &path) {
    std::istringstream input(bytes(path));
    json result = json::array();
    for (std::string line; read_line(input, line);)
      if (line.starts_with('{'))
        result.push_back(json::parse(line));
    return result;
  }
  std::string relative(const fs::path &path) const {
    return fs::absolute(path)
        .lexically_normal()
        .lexically_relative(root)
        .generic_string();
  }
  std::vector<fs::path> select(const fs::path &directory, bool recursive,
                               std::string prefix, std::string suffix) {
    Selection s{this->directory(directory),
                recursive,
                std::move(prefix),
                std::move(suffix),
                {}};
    s.paths = scan(s);
    selections.push_back(s);
    return s.paths;
  }
  void finish() const {
    for (const auto &[path, expected] : hashes)
      require(digest(path, root) == expected,
              "kernel evidence changed during reduction");
    for (const auto &s : selections)
      require(scan(s) == s.paths,
              "kernel evidence inventory changed during reduction");
  }
};
std::uint64_t decimal(const std::string &text) {
  require(!text.empty() && text.find_first_not_of("0123456789") == text.npos,
          "invalid kernel diskstats integer");
  return std::stoull(text);
}
json diskstats(const json &guest, bool complete) {
  json disks = json::object();
  std::istringstream input(guest.at("diskstats").get<std::string>());
  for (std::string line; std::getline(input, line);) {
    std::istringstream tokens(line);
    std::vector<std::string> fields;
    for (std::string token; tokens >> token;)
      fields.push_back(token);
    require(fields.size() >= 3, "short kernel diskstats line");
    decimal(fields[0]);
    decimal(fields[1]);
    if (fields[0] != "8" ||
        (fields[2] != "sda" && fields[2] != "sdb" && fields[2] != "sdc"))
      continue;
    require(fields.size() >= (complete ? 14 : 10),
            "short kernel whole-device counters");
    json counters;
    const std::array<std::tuple<const char *, unsigned, unsigned>, 7> columns{
        {{"reads", 3, 1},
         {"read_bytes", 5, 512},
         {"read_ms", 6, 1},
         {"writes", 7, 1},
         {"write_bytes", 9, 512},
         {"write_ms", 10, 1},
         {"weighted_io_ms", 13, 1}}};
    for (const auto &[name, index, scale] : columns) {
      if (!complete && index != 3 && index != 5 && index != 7 && index != 9)
        continue;
      const auto n = decimal(fields.at(index));
      require(n <= UINT64_MAX / scale, "kernel disk counter overflow");
      counters[name] = n * scale;
    }
    require(!disks.contains(fields[2]), "duplicate kernel disk counter");
    disks[fields[2]] = counters;
  }
  require(disks.size() == 3,
          "Expected three complete native OSD-disk counters per guest");
  return disks;
}
json totals(const json &snapshot) {
  json result{
      {"read_bytes", 0}, {"write_bytes", 0}, {"reads", 0}, {"writes", 0}};
  for (const auto &guest : snapshot.at("guests"))
    for (const auto &disk : diskstats(guest, false))
      for (const auto &[name, value] : disk.items()) {
        auto total = count(result.at(name));
        add(total, count(value));
        result[name] = total;
      }
  return result;
}
std::string matching_cluster(const json &before, const json &after) {
  const auto fsid = before.at("status").at("fsid").get<std::string>();
  require(!fsid.empty() && after.at("status").at("fsid") == fsid,
          "Snapshots belong to different clusters");
  for (const auto *snapshot : {&before, &after}) {
    const auto &guests = snapshot->at("guests");
    require(guests.is_object() && guests.size() == 3 && guests.contains("0") &&
                guests.contains("1") && guests.contains("2"),
            "Expected all three guest snapshots");
  }
  return fsid;
}
double number(const json &value) {
  require(value.is_number(), "invalid kernel measurement");
  const auto n = value.get<double>();
  require(std::isfinite(n), "non-finite kernel measurement");
  return n;
}
json first_event(const json &events, const char *name) {
  for (const auto &row : events)
    if (row.value("event", json()) == name)
      return row;
  throw std::runtime_error("missing kernel process resource event");
}
json unit_number(const json &value) {
  if (!value.is_string())
    return nullptr;
  const auto text = value.get<std::string>();
  if (text.empty() || text.find_first_not_of("0123456789") != text.npos)
    return nullptr;
  return decimal(text);
}
json daemons(const json &before, const json &after, const std::string &victim) {
  json result = json::object();
  for (const auto &[node, guest] : after.at("guests").items()) {
    const auto &prior = before.at("guests").at(node);
    const double elapsed = (count(guest.at("sample_monotonic_ns")) -
                            count(prior.at("sample_monotonic_ns"))) /
                           1e9;
    require(elapsed > 0, "nonpositive daemon observation window");
    for (const auto &[name, unit] : guest.at("units").items()) {
      const bool created = !prior.at("units").contains(name),
                 restarted = name == "ceph-mds@" + victim + ".service";
      const json first = created ? json(0)
                                 : unit_number(prior.at("units").at(name).value(
                                       "CPUUsageNSec", json()));
      const json last = unit_number(unit.value("CPUUsageNSec", json()));
      json delta = nullptr;
      if (!first.is_null() && !last.is_null() && count(last) >= count(first) &&
          !restarted)
        delta = (count(last) - count(first)) / 1e9;
      result[node + "/" + name] = {
          {"unit_created_during_window", created},
          {"known_restarted", restarted},
          {"cpu_core_s_delta", delta},
          {"cpu_pct_one_core_average",
           delta.is_null() ? json(nullptr)
                           : json(100 * delta.get<double>() / elapsed)},
          {"memory_current_bytes",
           unit_number(unit.value("MemoryCurrent", json()))},
          {"memory_peak_bytes", unit_number(unit.value("MemoryPeak", json()))},
          {"scope", "Unit counters; restarted MDS CPU delta is unavailable, "
                    "while whole-guest Docker counters include it"}};
    }
  }
  return result;
}
double mean(const std::vector<double> &values) {
  // Match statistics.mean by rounding only after summing and dividing.
  boost::multiprecision::cpp_rational average;
  for (double value : values)
    average += boost::multiprecision::cpp_rational(value);
  average /= values.size();
  return average.convert_to<double>();
}
json kernel_resources(Inputs &in, const fs::path &root,
                      const fs::path &observer, std::string_view command) {
  in.sha(observer);
  auto report = resources(root, observer);
  if (report.contains("observer_completion_evidence")) {
    const auto receipt =
        root / report.at("observer_completion_evidence").get<std::string>();
    require(in.sha(receipt) ==
                report.at("observer_completion_sha256").get<std::string>(),
            "native resource completion changed before kernel report");
  }
  const auto &argv = report.at("environment").at("command");
  if (report.at("environment").contains("observer")) {
    const auto selected = fs::canonical(root).string();
    require(argv.is_array() && (argv.size() == 7 || argv.size() == 8) &&
                argv[0] == "make" && argv[1] == "--directory" &&
                argv[2] == selected && argv[3] == "--file" &&
                argv[4] == (fs::path(selected) / "Makefile").string() &&
                argv[5] == command &&
                argv.back() == "COMPOSE_PROJECT_NAME=ceph-filesystem-ha",
            "native Docker resource window belongs to a different kernel "
            "operation");
    if (argv.size() == 8) {
      const auto option = argv[6].get<std::string>();
      require(option.starts_with("PYTHON=") && option.size() > 7 &&
                  option.find_first_of("\n\0", 0, 2) == option.npos,
              "unexpected native observer Make option");
    }
  }
  require(
      argv.is_array() && argv.size() >= 2 && argv.front() == "make" &&
          std::count(argv.begin(), argv.end(), "kernel-compare") +
                  std::count(argv.begin(), argv.end(), "kernel-mds-failure") ==
              1 &&
          std::find(argv.begin(), argv.end(), command) != argv.end(),
      "Docker resource window belongs to a different kernel operation");
  return report;
}
} // namespace
json kernel_comparison(const fs::path &root,
                       const std::vector<fs::path> &paths) {
  Inputs in(root);
  const auto case_path = in.directory(paths.at(0)),
             before_path = in.file(paths.at(1)),
             after_path = in.file(paths.at(2));
  auto result = in.get(case_path / "result.json");
  require(result.value("trials", json::array()).size() == 6 &&
              !result.value("aggregate", json()).empty(),
          "Comparison has not passed its final verification");
  const auto before = in.get(before_path), after = in.get(after_path);
  const auto fsid = matching_cluster(before, after);
  const auto observer = in.file(paths.at(3)), mounts = in.file(paths.at(4)),
             remount = in.file(paths.at(5));
  const auto mount_proof = in.get(mounts);
  for (const auto *node : {"1", "2"}) {
    const auto &mount = mount_proof.at("guests").at(node).at("mount");
    require(mount.at("fstype") == "ceph" &&
                mount.at("source").get<std::string>().find("@" + fsid + ".") !=
                    std::string::npos,
            "Kernel mount proof belongs to a different filesystem");
  }
  const auto remount_proof = in.get(remount);
  require(remount_proof.at("passed") == true &&
              remount_proof.at("input_reloaded") == false,
          "Kernel remount did not preserve the prior input");
  result["classification"] = "Level-3 complete access-path diagnostics; recent "
                             "writes, no explicit cache eviction";
  json limits = json::array();
  for (const auto &text : result.at("limits"))
    if (!text.get<std::string>().starts_with("All data and host caches"))
      limits.push_back(text);
  for (const auto *text :
       {"Physical cache residency is unverified; this is not a physical "
        "cold-cache comparison.",
        "SDK cross-directory rename (/staging to /objects) differs from kernel "
        "same-directory rename. Results do not isolate client-layer overhead.",
        "Native guest I/O deltas include all verification and background work "
        "in the comparison window; they cannot be attributed to individual "
        "paths.",
        "No compaction/codec comparison: compression disabled; high-entropy "
        "data; storage ratios include replication, metadata and allocation."})
    limits.push_back(text);
  result["limits"] = limits;
  for (const auto *backend : {"libcephfs", "kernel"})
    for (const auto *operation : {"write", "read"}) {
      std::vector<double> values;
      for (const auto &row : result.at("trials"))
        if (row.at("backend") == backend)
          values.push_back(number(row.at(operation).at("operations_per_s")));
      require(values.size() == 3, "expected three trials per access path");
      std::sort(values.begin(), values.end());
      const auto quantile = [&](std::size_t i) {
        const auto m = (values.size() - 1) * i, j = m / 4, d = m % 4;
        return (values.at(j) * (4 - d) +
                values.at(std::min(j + 1, values.size() - 1)) * d) /
               4;
      };
      result["aggregate"][backend][std::string(operation) + "_operations_per_s"]
            ["iqr"] = quantile(3) - quantile(1);
    }
  json usage = json::array();
  for (unsigned repeat = 1; repeat <= 3; ++repeat) {
    const auto cell = case_path / ("repeat-" + std::to_string(repeat));
    const auto seed = in.select(cell, false, "seed-", ".log"),
               verify = in.select(cell, false, "fresh-verify-", ".log");
    require(seed.size() == 1 && verify.size() == 1,
            "ambiguous paired comparison process logs");
    for (const auto &path : std::array<fs::path, 4>{seed.at(0), verify.at(0),
                                                    cell / "kernel-seed.log",
                                                    cell / "guest-2.log"}) {
      json rows = json::array();
      for (auto row : in.events(path))
        if (row.value("event", json()) == "resources" ||
            row.value("event", json()) == "process_resources") {
          row.erase("proc_status");
          rows.push_back(row);
        }
      usage.push_back({{"evidence", in.relative(path)}, {"resources", rows}});
    }
  }
  const auto first = totals(before), last = totals(after);
  json deltas;
  for (const auto &[key, value] : first.items()) {
    // Preserve signed diagnostic deltas, including counter reset observations.
    require(count(value) <= INT64_MAX && count(last.at(key)) <= INT64_MAX,
            "disk delta exceeds signed range");
    deltas[key] = last.at(key).get<std::int64_t>() - value.get<std::int64_t>();
  }
  result["resources"] = {
      {"docker", kernel_resources(in, root, observer, "kernel-compare")},
      {"processes", usage},
      {"guest_osd_whole_disk_deltas", deltas},
      {"ceph_df_after", after.at("df")},
      {"sparse_disks_after", after.at("virtual_disks")},
      {"native_snapshot_before", before_path.string()},
      {"native_snapshot_after", after_path.string()}};
  result["provenance"] = {
      {"comparison", case_path.string()},
      {"raw_result_sha256", in.sha(case_path / "result.json")},
      {"mounts", in.relative(mounts)},
      {"remount", in.relative(remount)}};
  for (const auto &path :
       in.select(root / "results", false, "retired-fixture-", ".json")) {
    const auto fixture = in.get(path);
    const auto id = fixture.at("id").get<std::string>();
    require(fs::path(id).filename() == id,
            "invalid retired kernel fixture identity");
    const auto receipt = root / "results" / ("destroyed-" + id + ".json");
    if (fixture.at("fsid") == after.at("status").at("fsid") &&
        fs::exists(receipt))
      result["cleanup"] = in.get(receipt);
  }
  in.finish();
  return result;
}
json kernel_recovery(const fs::path &root, const std::vector<fs::path> &paths) {
  Inputs in(root);
  const auto case_path = in.directory(paths.at(0)),
             before_path = in.file(paths.at(1)),
             after_path = in.file(paths.at(2)), observer = in.file(paths.at(3)),
             namespace_path = in.directory(paths.at(4));
  const auto finalizer_errors =
      in.get(case_path / "finalizer.json").at("errors");
  require(in.get(case_path / "status.json").at("passed") == true &&
              finalizer_errors.is_array() && finalizer_errors.empty(),
          "Recovery and finalizer must pass");
  const auto before = in.get(before_path), after = in.get(after_path);
  const auto fsid = matching_cluster(before, after);
  const auto recovery = in.get(case_path / "recovery.json");
  const auto live_run = recovery.at("case").get<std::string>();
  const auto writer = in.events(case_path / "writer.log"),
             reader = in.events(case_path / "reader.log");
  std::vector<double> durations;
  std::vector<std::int64_t> stamps;
  std::set<std::uint64_t> sequences;
  for (const auto &row : writer) {
    const auto event = row.value("event", json());
    require(event != "ambiguous" && event != "fatal",
            "Do not qualify an incomplete/error-bearing kernel corpus");
    if (event == "ack") {
      const auto sequence = count(row.at("sequence"));
      require(
          row.at("run") == live_run && sequence < 512 &&
              sequences.insert(sequence).second,
          "Foreign, out-of-range or duplicate kernel writer acknowledgement");
      durations.push_back(number(row.at("duration_ms")));
      require(count(row.at("utc_end_ms")) <= INT64_MAX,
              "ack timestamp exceeds signed range");
      stamps.push_back(row.at("utc_end_ms").get<std::int64_t>());
    }
  }
  require(durations.size() == 512,
          "Do not qualify an incomplete/error-bearing kernel corpus");
  const auto live_readback = in.get(case_path / "live-readback/result.json");
  const auto old_readback =
      in.get(case_path / "old-kernel-readback/result.json");
  for (const auto *proof : {&live_readback, &old_readback})
    require(proof->at("wrong") == 0 && proof->at("missing_ack") == 0,
            "Kernel readback contained wrong or missing rows");
  require(count(live_readback.at("acks")) == durations.size(),
          "Live readback did not cover all writer acknowledgements");
  std::set<std::string> baseline_runs;
  unsigned cycles = 0, reads = 0;
  for (const auto &row : reader) {
    const auto event = row.value("event", json());
    require(event != "fatal" && event != "read_cycle_fail",
            "Historical kernel reader reported an error");
    if (event == "verified") {
      ++cycles;
      baseline_runs.insert(row.at("run").get<std::string>());
    }
    reads += event == "body_read";
  }
  require(baseline_runs.size() == 1 && !baseline_runs.contains(live_run),
          "Expected one independent baseline reader run");
  const double average = mean(durations);
  std::sort(durations.begin(), durations.end());
  json disks = json::object();
  for (const auto &[node, first] : before.at("guests").items()) {
    const auto &last = after.at("guests").at(node);
    require(first.at("boot_id").is_string() &&
                !first.at("boot_id").get<std::string>().empty() &&
                first.at("boot_id") == last.at("boot_id"),
            "Guest clock/counter identity changed during the MDS case");
    const auto start = count(first.at("sample_monotonic_ns")),
               end = count(last.at("sample_monotonic_ns"));
    require(end > start,
            "Guest clock/counter identity changed during the MDS case");
    const double elapsed = (end - start) / 1e9;
    const auto old = diskstats(first, true), now = diskstats(last, true);
    for (const auto &[name, values] : old.items()) {
      json delta;
      for (const auto &[key, value] : values.items()) {
        require(count(now.at(name).at(key)) >= count(value),
                "Virtual-disk counters reset");
        delta[key] = count(now.at(name).at(key)) - count(value);
      }
      disks[node + "/" + name] = {
          {"counter_deltas", delta},
          {"observed_s", elapsed},
          {"read_iops", number(delta.at("reads")) / elapsed},
          {"write_iops", number(delta.at("writes")) / elapsed},
          {"read_bytes_per_s", number(delta.at("read_bytes")) / elapsed},
          {"write_bytes_per_s", number(delta.at("write_bytes")) / elapsed},
          {"mean_read_completion_ms",
           count(delta.at("reads"))
               ? json(number(delta.at("read_ms")) / number(delta.at("reads")))
               : json(nullptr)},
          {"mean_write_completion_ms",
           count(delta.at("writes"))
               ? json(number(delta.at("write_ms")) / number(delta.at("writes")))
               : json(nullptr)},
          {"mean_outstanding_virtual_ios",
           number(delta.at("weighted_io_ms")) / (elapsed * 1000)}};
    }
  }
  json namespaces = json::array();
  std::set<std::pair<std::string, std::uint64_t>> covered;
  for (const auto &path :
       in.select(namespace_path, true, "guest-", "-namespace.json")) {
    const auto row = in.get(path);
    const auto run = row.at("run").get<std::string>();
    const auto node = count(row.at("node"));
    const auto &names = row.at("names");
    const auto expected = run == live_run ? count(live_readback.at("acks"))
                                          : count(old_readback.at("acks"));
    require(row.at("all_regular_files") == true && names.is_array() &&
                names.size() == expected && expected > 0 &&
                (node == 1 || node == 2) &&
                (run == live_run || baseline_runs.contains(run)) &&
                covered.emplace(run, node).second,
            "Invalid or duplicate kernel namespace receipt");
    std::vector<std::string> expected_names;
    expected_names.reserve(names.size());
    for (std::size_t sequence = 0; sequence < names.size(); ++sequence)
      expected_names.push_back(std::to_string(sequence));
    std::sort(expected_names.begin(), expected_names.end());
    require(names == expected_names,
            "Kernel namespace names differ from the corpus");
    namespaces.push_back({{"run", row.at("run")},
                          {"node", row.at("node")},
                          {"files", row.at("names").size()},
                          {"evidence", in.relative(path)}});
  }
  require(covered.size() == 4,
          "Need both mounts for baseline and live namespaces");
  std::set<json> versions;
  for (const auto &path :
       in.select(case_path / "library-readback", false, "", ".log"))
    for (const auto &row : in.events(path))
      if (row.contains("libcephfs_version"))
        versions.insert(row.at("libcephfs_version"));
  const auto fault = in.get(case_path / "fault.json");
  require(fault.at("kill_proven") == true, "MDS kill was not observed");
  const auto provenance = in.get(case_path / "provenance.json");
  const auto source_sha =
      provenance.at("projects/kernel-client/posix-workload-source/main.cpp")
          .get<std::string>();
  require(source_sha.size() == 64 && source_sha.find_first_not_of(
                                         "0123456789abcdef") == source_sha.npos,
          "invalid recorded POSIX source digest");
  std::int64_t gap = INT64_MIN;
  for (std::size_t i = 1; i < stamps.size(); ++i)
    gap = std::max(gap, stamps[i] - stamps[i - 1]);
  json result = {
      {"date", "2026-11-27"},
      {"classification",
       "One bounded level-3 kernel-client MDS recovery diagnostic"},
      {"fsid", fsid},
      {"libcephfs_versions", versions},
      {"namespace_verification", namespaces},
      {"recovery", recovery},
      {"fault", fault},
      {"live_readback", live_readback},
      {"old_kernel_readback", old_readback},
      {"library_readback", in.get(case_path / "library-readback/result.json")},
      {"writer",
       {{"acks", 512},
        {"ambiguous", 0},
        {"mean_publication_ms", average},
        {"p50_ms", durations[255]},
        {"p95_ms", durations[486]},
        {"p99_ms", durations[506]},
        {"max_ms", durations.back()},
        {"max_ack_completion_gap_ms", gap},
        {"process_resources", first_event(writer, "resources")}}},
      {"reader",
       {{"successful_cycles", cycles},
        {"body_reads", reads},
        {"errors", 0},
        {"process_resources", first_event(reader, "resources")}}},
      {"docker_resources",
       kernel_resources(in, root, observer, "kernel-mds-failure")},
      {"virtual_osd_disks", disks},
      {"native_daemons",
       daemons(before, after, fault.at("name").get<std::string>())},
      {"storage_after",
       {{"ceph_df", after.at("df")},
        {"osd_perf_snapshot", after.at("osd_perf")},
        {"data_pool_config", after.at("data_pool_config")},
        {"metadata_pool_config", after.at("metadata_pool_config")},
        {"virtual_disks", after.at("virtual_disks")}}},
      {"provenance",
       {{"case", in.relative(case_path)},
        {"before", in.relative(before_path)},
        {"after", in.relative(after_path)},
        {"observer", in.relative(observer)},
        {"executed_controller_sha256", provenance},
        {"posix_source_sha256", source_sha}}}};
  json kernels = json::object();
  for (const auto &[node, guest] : after.at("guests").items())
    kernels[node] = guest.at("kernel");
  result["guest_kernels"] = kernels;
  result["limits"] = json::parse(
      R"LIMITS(["Guest whole-device counters measure virtual OSD disks, not physical host storage. Completion times include the virtual block path; they are not physical-device service latency.","Per-guest monotonic sample windows are separate and non-atomic; rates include verification and background work.","CPU/memory of the POSIX process excludes kernel/mount/backend memory; Docker includes guest RAM/caches and control jobs.","No long soak, physical cold-cache comparison, disk/node-loss or independent backup/restore claim.","Native guest CPU and Docker host CPU are different, overlapping accounting domains and must not be summed. Docker outer-interface network counters do not qualify complete private-guest replication traffic.","Native pool compression is disabled; zero compressed counters are not a codec-ratio benchmark.","Linux diskstats request times are accumulated and truncated to millisecond counters; derived mean times have that resolution limit."])LIMITS");
  in.finish();
  return result;
}
} // namespace recovery_report
