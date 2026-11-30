#include "check.hpp"
#include <algorithm>
#include <array>
#include <fstream>
#include <iomanip>
#include <limits>
#include <map>
#include <memory>
#include <nlohmann/json.hpp>

#include <openssl/evp.h>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
namespace compactor {
std::string_view source_sha256() { return EVIDENCE_SOURCE_SHA256; }
namespace {
namespace fs = std::filesystem;
using nlohmann::json;
const std::array<std::string, 4> phases{"before", "candidate", "interrupted",
                                        "recovered"};
const std::set<std::string> survivors{"storage",    "query",      "writer-000",
                                      "writer-001", "reader-000", "reader-001"};
void require(bool ok, const char *message) {
  if (!ok)
    throw std::runtime_error(message);
}
std::string text(const json &v) { return v.get<std::string>(); }
std::int64_t number(const json &v) {
  require(v.is_number_integer() &&
              (!v.is_number_unsigned() || v.get<std::uint64_t>() <= INT64_MAX),
          "expected bounded integer");
  return v.get<std::int64_t>();
}
bool positive(const json &v) { return v.is_number_integer() && number(v) > 0; }
bool truth(const json &v) {
  if (v.is_null())
    return false;
  if (v.is_boolean())
    return v.get<bool>();
  if (v.is_number())
    return v.get<double>() != 0.0;
  if (v.is_string())
    return !v.get_ref<const std::string &>().empty();
  return !v.empty();
}
std::set<std::string> keys(const json &v) {
  require(v.is_object(), "expected object");
  std::set<std::string> out;
  for (const auto &[k, unused] : v.items()) {
    (void)unused;
    out.insert(k);
  }
  return out;
}
std::string uuid(const json &v, bool hyphenated = true) {
  const auto s = text(v);
  const std::regex pattern(hyphenated
                               ? "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab]["
                                 "0-9a-f]{3}-[0-9a-f]{12}"
                               : "[0-9a-f]{12}4[0-9a-f]{3}[89ab][0-9a-f]{15}");
  require(std::regex_match(s, pattern), "invalid version-4 invocation UUID");
  return s;
}
bool hash(const json &v) {
  return v.is_string() && std::regex_match(text(v), std::regex("[0-9a-f]{64}"));
}
void body(const json &v) {
  require(positive(v.at("rows")) && positive(v.at("batches")) &&
              number(v.at("seed_rows")) >= 0 &&
              v.at("seed_rows") <= v.at("rows") && hash(v.at("body_sha256")),
          "invalid inspected complete-body proof");
}
json process_epoch(const json &v) {
  const auto id = text(v.at("id")), image = text(v.at("image_id"));
  const auto started = text(v.at("state").at("StartedAt"));
  const auto restarts = number(v.at("restart_count"));
  require(!id.empty() && !image.empty() && !started.empty() && restarts >= 0,
          "invalid maintenance process identity");
  return json::array({id, image, started, restarts});
}
json identity(const json &v) {
  auto epoch = process_epoch(v);
  epoch.push_back(number(v.at("state").at("Pid")));
  return epoch;
}
class Evidence {
  fs::path root;

public:
  json artifacts = json::object();
  explicit Evidence(const fs::path &path)
      : root(fs::absolute(path).lexically_normal()) {
    regular(root);
    require(fs::is_directory(root), "missing case directory");
  }
  fs::path regular(const fs::path &path) const {
    const auto absolute = fs::absolute(path).lexically_normal();
    const auto relative = absolute.lexically_relative(root);
    require(!relative.empty() && *relative.begin() != "..",
            "evidence escaped owned directory");
    for (auto p = absolute;; p = p.parent_path()) {
      require(!fs::is_symlink(fs::symlink_status(p)),
              "symlinked evidence is not accepted");
      if (p == p.root_path())
        break;
    }
    return absolute;
  }
  std::string digest(const fs::path &path) const {
    const auto p = regular(path);
    require(fs::is_regular_file(p), "missing/non-regular evidence file");
    std::ifstream input(p, std::ios::binary);
    require(bool(input), "cannot read evidence");
    using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
    Context ctx(EVP_MD_CTX_new(), EVP_MD_CTX_free);
    require(ctx && EVP_DigestInit_ex(ctx.get(), EVP_sha256(), nullptr) == 1,
            "SHA initialization failed");
    std::array<char, 65536> block{};
    while (input.read(block.data(), block.size()) || input.gcount())
      require(EVP_DigestUpdate(ctx.get(), block.data(), input.gcount()) == 1,
              "SHA update failed");
    require(input.eof() && !input.bad(), "SHA read failed");
    std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
    unsigned length = 0;
    require(EVP_DigestFinal_ex(ctx.get(), bytes.data(), &length) == 1,
            "SHA finalization failed");
    std::ostringstream out;
    out << std::hex << std::setfill('0');
    for (unsigned i = 0; i < length; ++i)
      out << std::setw(2) << unsigned(bytes[i]);
    return out.str();
  }
  std::string read_json(const fs::path &path) const {
    const auto p = regular(path);
    require(fs::is_regular_file(p), "missing/non-regular evidence file");
    std::ifstream input(p, std::ios::binary);
    require(bool(input), "cannot read evidence");
    constexpr std::size_t limit = 32 * 1024 * 1024;
    std::string bytes;
    std::array<char, 65536> block{};
    while (input.read(block.data(), block.size()) || input.gcount()) {
      require(bytes.size() + static_cast<std::size_t>(input.gcount()) <= limit,
              "oversized JSON evidence");
      bytes.append(block.data(), static_cast<std::size_t>(input.gcount()));
    }
    require(input.eof() && !input.bad(), "JSON evidence read failed");
    require(bytes.find('\0') == bytes.npos, "NUL in JSON evidence");
    return bytes;
  }
  json load(const fs::path &path) const { return json::parse(read_json(path)); }
  void add(const fs::path &path) {
    artifacts[regular(path).lexically_relative(root).generic_string()] =
        digest(path);
  }
  std::pair<fs::path, json> reference(const json &ref) {
    const fs::path relative(text(ref.at("file")));
    require(!relative.is_absolute() &&
                std::find(relative.begin(), relative.end(), "..") ==
                    relative.end(),
            "compactor evidence reference escaped case");
    const auto p = regular(root / relative);
    const auto bytes = read_json(p);
    std::array<unsigned char, EVP_MAX_MD_SIZE> hash_bytes{};
    unsigned length = 0;
    require(EVP_Digest(bytes.data(), bytes.size(), hash_bytes.data(), &length,
                       EVP_sha256(), nullptr) == 1,
            "SHA failed");
    std::ostringstream checksum;
    checksum << std::hex << std::setfill('0');
    for (unsigned i = 0; i < length; ++i)
      checksum << std::setw(2) << unsigned(hash_bytes[i]);
    require(checksum.str() == text(ref.at("sha256")),
            "compactor evidence bytes changed");
    artifacts[p.lexically_relative(root).generic_string()] = checksum.str();
    return {p, json::parse(bytes)};
  }
};
using States = std::map<std::string, std::pair<json, json>>;
std::string maintenance_prefix(std::string_view service) {
  require(service == "recovery-compactor" ||
              service == "compaction-upload-gate",
          "unknown maintenance helper");
  return service == "recovery-compactor" ? "iceberg-compaction/"
                                         : "compaction-upload-gate/";
}

json maintenance_sources(const json &frozen, std::string_view service) {
  const auto prefix = maintenance_prefix(service);
  require(frozen.is_object(), "invalid case source manifest");
  json expected = json::object();
  for (const auto &[name, value] : frozen.items())
    if (name.starts_with(prefix))
      expected[name] = value;
  require(!expected.empty(), "maintenance sources missing from frozen case");
  return expected;
}

void maintenance_end(const json &started, const json &ended, bool killed) {
  const auto &before = started.at("state"), &after = ended.at("state");
  require(process_epoch(ended) == process_epoch(started) &&
              before.at("Running") == true && positive(before.at("Pid")) &&
              after.at("Running") == false && number(after.at("Pid")) == 0 &&
              after.at("OOMKilled") == false && ended.at("aborted") == false,
          "maintenance helper identity/non-OOM fence differs");
  if (killed)
    require(ended.at("clean") == false && ended.at("forced") == true &&
                number(after.at("ExitCode")) == 137,
            "expected compactor SIGKILL is not proved");
  else
    require(ended.at("clean") == true && ended.at("forced") == false &&
                number(after.at("ExitCode")) == 0,
            "maintenance helper did not stop cleanly");
}

void verify_survivor(const json &current, const json &original) {
  const auto &state = current.at("state");
  require(identity(current) == identity(original) &&
              state.at("Running") == true && state.at("OOMKilled") == false &&
              state.value("Paused", false) == false &&
              state.value("Restarting", false) == false &&
              positive(state.at("Pid")),
          "compaction survivor restarted or exited");
}

States maintenance(Evidence &files, const fs::path &case_path,
                   const json &metadata, const json &evidence) {
  const std::map<std::string, std::string> roles{
      {"fault_invocation", "recovery-compactor"},
      {"recovery_invocation", "recovery-compactor"},
      {"gate_invocation", "compaction-upload-gate"},
      {"baseline_compactor_invocation", "recovery-compactor"},
      {"baseline_gate_invocation", "compaction-upload-gate"}};
  States states;
  std::set<fs::path> directories;
  std::set<json> ids;
  const auto images = files.load(case_path / "profile.json").at("images");
  for (const auto &[key, service] : roles) {
    const auto id = uuid(evidence.at(key), false);
    const auto directory = files.regular(case_path / "maintenance" / id);
    const auto launch = files.load(directory / "launch.json"),
               started = files.load(directory / "started.json"),
               ended = files.load(directory / "ended.json");
    const auto sources =
        maintenance_sources(metadata.at("source_sha256"), service);
    require(launch.at("run_id") == case_path.filename().string() &&
                launch.at("invocation") == id &&
                launch.at("service") == service &&
                started.at("image_id") == images.at(service) &&
                started.at("built_source").at("sources") == sources,
            "maintenance source/image/identity differs");
    maintenance_end(started, ended, key == "fault_invocation");
    for (const auto &entry : fs::recursive_directory_iterator(directory))
      if (entry.is_regular_file())
        files.add(entry.path());
    directories.insert(directory);
    ids.insert(ended.at("id"));
    states[key] = {started, ended};
  }
  std::set<fs::path> actual;
  for (const auto &entry :
       fs::directory_iterator(files.regular(case_path / "maintenance")))
    actual.insert(files.regular(entry.path()));
  require(directories.size() == roles.size() && actual == directories &&
              ids.size() == roles.size(),
          "maintenance invocation/file set differs");
  return states;
}
std::int64_t snapshot_id(const json &value) {
  require(positive(value), "expected positive integral snapshot ID");
  return number(value);
}
std::set<std::int64_t> snapshots(const json &report,
                                 bool replacements = false) {
  const auto &operations = report.at("operations");
  require(operations.is_array(), "expected snapshot operation list");
  std::set<std::int64_t> seen, out;
  for (const auto &row : operations) {
    const auto id = snapshot_id(row.at("snapshot_id"));
    const auto operation = text(row.at("operation"));
    require(!operation.empty() && seen.insert(id).second,
            "duplicate or unlabeled snapshot operation");
    if (!replacements || operation == "replace")
      out.insert(id);
  }
  return out;
}

bool final_upload(const json &record) {
  return (record.at("method") == "PUT" &&
          record.at("operation") == "put-object") ||
         (record.at("method") == "POST" &&
          record.at("operation") == "complete-multipart-upload");
}

bool owned_parquet(const std::string &uri, const std::string &prefix) {
  return !prefix.empty() && uri.starts_with(prefix) &&
         uri.ends_with(".parquet") && uri.find_first_of("?#") == uri.npos &&
         uri.find('\0') == uri.npos && uri.find("/../") == uri.npos;
}

void check_hold(const json &gate_config, const json &status, const json &gate,
                const std::string &run, const std::string &prefix,
                const std::string &config_sha, const std::string &uri,
                const json &inspection_started) {
  const auto &holds = status.at("active_holds");
  // Serialized JSON keeps integer nanosecond stamps distinct from floats.
  const auto held_record = gate.dump();
  require(gate_config.at("hold_final_acks") == true &&
              gate_config.at("run_id") == run &&
              gate_config.at("object_prefix") == prefix &&
              number(gate.at("version")) == 1 && gate.at("run_id") == run &&
              gate.at("config_sha256") == config_sha &&
              gate.at("object_prefix") == prefix &&
              gate.at("object_uri") == uri &&
              gate.at("event") == "backend-complete-ack-held" &&
              gate.at("ack_held") == true &&
              number(gate.at("backend_status")) >= 200 &&
              number(gate.at("backend_status")) < 300 && final_upload(gate) &&
              positive(gate.at("backend_completed_ns")) &&
              number(gate.at("backend_completed_ns")) <=
                  number(inspection_started) &&
              number(status.at("version")) == 1 &&
              status.at("hold_final_acks") == true &&
              !truth(status.at("fatal_error")) &&
              status.at("stopping") == false && status.at("run_id") == run &&
              status.at("config_sha256") == config_sha &&
              status.at("object_prefix") == prefix && holds.is_array() &&
              std::count_if(holds.begin(), holds.end(),
                            [&](const json &hold) {
                              return hold.dump() == held_record;
                            }) == 1,
          "durable successful upload acknowledgement hold is not proved");
}

json observations(Evidence &files, const fs::path &case_path,
                  const std::string &config_sha, const json &evidence) {
  require(keys(evidence.at("inspections")) ==
              std::set<std::string>(phases.begin(), phases.end()),
          "four distinct inspections required");
  json reports = json::object();
  std::set<std::string> seen;
  std::map<std::string, json> tools;
  const auto workload =
      case_path / ("recovery-" + case_path.filename().string());
  for (const auto &entry :
       fs::directory_iterator(files.regular(case_path / "processes"))) {
    const auto launch = files.load(entry.path() / "launch.json");
    if (launch.at("command") != "recovery-inspect")
      continue;
    const auto id = text(launch.at("extra").at("RECOVERY_OBSERVATION_ID"));
    require(tools.emplace(id, launch).second, "duplicate inspection client");
  }
  for (const auto &phase : phases) {
    const auto [path, report] =
        files.reference(evidence.at("inspections").at(phase));
    const auto id = uuid(report.at("observation_id"));
    require(
        !seen.contains(id) &&
            path == workload / "observations" / id / "inspection.json" &&
            report.at("passed") == true &&
            !truth(report.value("error", json())) &&
            report.at("phase") == phase &&
            report.at("run_id") == case_path.filename().string() &&
            report.at("config_sha256") == config_sha &&
            positive(report.at("started_ns")) &&
            number(report.at("ended_ns")) > number(report.at("started_ns")) &&
            tools.at(id).at("extra").at("RECOVERY_INSPECTION_PHASE") == phase,
        "inspection identity/lifecycle differs");
    snapshot_id(report.at("catalog").at("snapshot_id"));
    snapshot_id(report.at("pin").at("snapshot").at("snapshot_id"));
    snapshots(report);
    const auto raw_path = path.parent_path() / "catalog.json";
    const auto raw = files.load(raw_path);
    const auto &table = raw.at("load_table"), &meta = table.at("metadata");
    const json catalog{{"table_uuid", meta.at("table-uuid")},
                       {"snapshot_id", meta.at("current-snapshot-id")},
                       {"metadata_location", table.at("metadata-location")}};
    json operations = json::array();
    std::set<std::int64_t> ids;
    for (const auto &row : meta.at("snapshots")) {
      const auto &id_value = row.at("snapshot-id");
      require(positive(id_value) && ids.insert(snapshot_id(id_value)).second,
              "invalid snapshot history");
      operations.push_back({{"snapshot_id", id_value},
                            {"operation", row.at("summary").at("operation")}});
    }
    require(raw.at("available") == true &&
                raw.at("run_id") == case_path.filename().string() &&
                raw.at("config_sha256") == config_sha &&
                hash(raw.at("body_sha256")) && meta.at("format-version") == 2 &&
                report.at("catalog") == catalog &&
                positive(catalog.at("snapshot_id")) &&
                report.at("operations") == operations && !operations.empty() &&
                ids.contains(snapshot_id(catalog.at("snapshot_id"))),
            "inspection native catalog/snapshot history differs");
    for (const auto &row : operations)
      require(row.at("operation") == "append" ||
                  row.at("operation") == "replace",
              "unsupported snapshot operation in append-only compactor case");
    body(report.at("pin").at("proof"));
    files.add(raw_path);
    reports[phase] = report;
    seen.insert(id);
  }
  std::set<std::string> tool_ids;
  for (const auto &[id, unused] : tools) {
    (void)unused;
    tool_ids.insert(id);
  }
  require(tool_ids == seen, "inspection tool/report set differs");
  const auto &baseline = reports.at("before");
  require(baseline.at("pin").at("observation_id") ==
                  baseline.at("observation_id") &&
              baseline.at("pin").at("snapshot") == baseline.at("catalog"),
          "baseline snapshot is not its own immutable pin");
  const auto replacements = snapshots(baseline, true);
  require(!replacements.empty(),
          "healthy baseline compactor did not publish replacement");
  for (std::size_t index = 1; index < phases.size(); ++index) {
    const auto &phase = phases[index];
    const auto &report = reports.at(phase);
    const auto current = snapshots(report, true);
    require(snapshots(report).contains(snapshot_id(
                baseline.at("pin").at("snapshot").at("snapshot_id"))),
            "pinned snapshot is absent from current catalog history");
    require(std::includes(current.begin(), current.end(), replacements.begin(),
                          replacements.end()) &&
                (phase == "recovered" ? current.size() > replacements.size()
                                      : current == replacements),
            "interrupted/recovered replacement snapshot history differs");
    require(report.at("pin") == baseline.at("pin") &&
                report.at("catalog").at("table_uuid") ==
                    baseline.at("catalog").at("table_uuid") &&
                tools.at(text(report.at("observation_id")))
                        .at("extra")
                        .at("RECOVERY_PIN_OBSERVATION") ==
                    baseline.at("observation_id"),
            "pinned snapshot or exact body changed");
    require(number(reports.at(phases[index - 1]).at("ended_ns")) <
                number(report.at("started_ns")),
            "inspection phase order differs");
  }
  return reports;
}
} // namespace

json runtime(std::string_view operation, const json &request) {
  if (operation == "source-manifest") {
    const auto service = text(request.at("service"));
    const auto &manifest =
        request.at("manifest").get_ref<const std::string &>();
    require(manifest.find('\0') == manifest.npos,
            "NUL in helper source manifest");
    const auto prefix = maintenance_prefix(service);
    json actual = json::object();
    std::istringstream input(manifest);
    for (std::string line; std::getline(input, line);) {
      std::istringstream row(line);
      std::string checksum, name, extra;
      require(bool(row >> checksum >> name) && !(row >> extra) &&
                  hash(checksum),
              "invalid maintenance source manifest");
      if (name.front() == '*')
        name.erase(0, 1);
      const auto key = prefix + name;
      require(!name.empty() && name != "." && name != ".." &&
                  name.find('/') == name.npos && !actual.contains(key),
              "invalid maintenance source name");
      actual[key] = checksum;
    }
    require(actual == maintenance_sources(request.at("frozen"), service),
            "maintenance image sources differ from frozen case");
    return {{"sources", actual}};
  }
  if (operation == "ended")
    maintenance_end(request.at("initial"), request.at("ended"),
                    request.at("expected_kill").get<bool>());
  else if (operation == "survivors") {
    const auto &original = request.at("original");
    const auto &observed = request.at("observed");
    const auto role_set = keys(observed);
    require(role_set == keys(original) &&
                (role_set == survivors ||
                 role_set == std::set<std::string>{"storage", "query"}),
            "unexpected compaction survivor roster");
    for (const auto &role : role_set)
      verify_survivor(observed.at(role), original.at(role));
    return observed;
  } else if (operation == "replacement-snapshots")
    return snapshots(request.at("inspection"), true);
  else if (operation == "spark-report") {
    const auto &report = request.at("report");
    require(report.at("passed") == true &&
                report.at("stop").at("passed") == true,
            "Spark report did not complete cleanly");
  } else
    throw std::runtime_error("unknown compactor runtime check");
  return nullptr;
}

void admit_held_upload(const fs::path &path, const json &request) {
  const auto case_path = fs::absolute(path).lexically_normal();
  Evidence files(case_path);
  const auto run = uuid(case_path.filename().string());
  const auto invocation = uuid(request.at("invocation"), false);
  const auto helper = case_path / "maintenance" / invocation;
  const auto launch = files.load(helper / "launch.json");
  const auto &extra = launch.at("extra");
  const auto prefix = text(extra.at("GATE_OBJECT_PREFIX"));
  require(launch.at("run_id") == run && launch.at("invocation") == invocation &&
              launch.at("service") == "compaction-upload-gate" &&
              extra.at("GATE_RUN_ID") == run &&
              extra.at("GATE_HOLD_FINAL_ACKS") == "true" &&
              extra.at("GATE_RESULTS_DIR") ==
                  "/results/maintenance/" + invocation + "/gate",
          "unexpected held-upload helper invocation");
  const auto &candidate = request.at("inspection");
  const auto uri = text(candidate.at("candidate").at("uri"));
  require(candidate.at("passed") == true &&
              candidate.at("phase") == "candidate" &&
              candidate.at("run_id") == run && owned_parquet(uri, prefix),
          "candidate inspection differs from the held-upload case");
  const auto &expected = request.at("record"), &status = request.at("status");
  const auto run_directory = fs::path("upload-gate-" + run);
  const auto gate_root = helper / "gate";
  const auto config_path = gate_root / run_directory / "config.json";
  const auto config_sha = text(status.at("config_sha256"));
  const auto config =
      files
          .reference({
              {"file",
               config_path.lexically_relative(case_path).generic_string()},
              {"sha256", config_sha},
          })
          .second;
  const auto request_id = text(expected.at("record_id"));
  require(std::regex_match(request_id, std::regex("request-[0-9]+")),
          "invalid held-upload journal request ID");
  const auto journal =
      run_directory / "requests" / request_id / "backend-complete.json";
  require(expected.at("journal_file") == journal.generic_string(),
          "held-upload journal path differs");
  const auto record = files.load(gate_root / journal);
  require(record.dump() == expected.dump(),
          "durable held-upload journal differs from the inspected request");
  check_hold(config, status, record, run, prefix, config_sha, uri,
             candidate.at("started_ns"));
}

json check(const fs::path &path, const json &metadata, const json &result) {
  const auto case_path = fs::absolute(path).lexically_normal();
  Evidence files(case_path);
  const auto [evidence_path, evidence] =
      files.reference(result.at("compactor_evidence"));
  const auto workload =
      case_path / ("recovery-" + case_path.filename().string());
  const auto config = files.load(workload / "config.json");
  const auto config_sha = files.digest(workload / "config.json");
  require(evidence_path == case_path / "compactor-evidence.json" &&
              evidence.at("version") == 1 &&
              evidence.at("run_id") == case_path.filename().string() &&
              evidence.at("config_sha256") == config_sha,
          "compactor evidence identity differs");
  const auto states = maintenance(files, case_path, metadata, evidence);
  const auto reports = observations(files, case_path, config_sha, evidence);
  const auto &baseline = reports.at("before"),
             &candidate = reports.at("candidate").at("candidate");
  require(baseline.at("pin").at("proof").at("seed_rows") ==
              config.at("seed_rows"),
          "baseline pin is missing seed rows");
  const auto native_uuid = uuid(baseline.at("catalog").at("table_uuid"));
  std::string run = case_path.filename().string();
  run.erase(std::remove(run.begin(), run.end(), '-'), run.end());
  const auto prefix =
      "s3://warehouse/lab/recovery_" + run + "-" + native_uuid + "/data/";
  const auto metadata_prefix =
      prefix.substr(0, prefix.size() - 5) + "metadata/";
  require(text(baseline.at("catalog").at("metadata_location"))
              .starts_with(metadata_prefix),
          "baseline metadata is outside owned table");
  const auto final =
      files.load(workload / "verifications" /
                 text(result.at("verification_id")) / "verified.json");
  snapshot_id(final.at("snapshot").at("snapshot_id"));
  require(final.at("snapshot").at("table_uuid") == native_uuid &&
              text(final.at("snapshot").at("metadata_location"))
                  .starts_with(metadata_prefix),
          "final complete-body verification changed table identity");
  body(candidate.at("proof"));
  const auto uri = text(candidate.at("uri"));
  const auto &parquet = candidate.at("parquet");
  require(owned_parquet(uri, prefix) && parquet.at("path") == uri &&
              parquet.at("rows") == candidate.at("proof").at("rows") &&
              parquet.at("manifest_record_count") == parquet.at("rows") &&
              positive(parquet.at("file_bytes")) &&
              positive(parquet.at("footer_bytes")) &&
              number(parquet.at("footer_bytes")) <
                  number(parquet.at("file_bytes")) &&
              truth(parquet.at("groups")),
          "candidate complete Parquet object is not proved");
  for (const auto &group : parquet.at("groups"))
    require(truth(group.at("compression")) && truth(group.at("encodings")) &&
                positive(group.at("column_chunks")) &&
                positive(group.at("compressed_bytes")) &&
                positive(group.at("uncompressed_bytes")),
            "candidate Parquet column statistics invalid");
  const auto [gate_path, gate] = files.reference(evidence.at("gate_record"));
  const auto status = files.reference(evidence.at("gate_status")).second;
  const auto [config_path, gate_config] =
      files.reference(evidence.at("gate_config"));
  const auto baseline_config =
      files.reference(evidence.at("baseline_gate_config")).second;
  const auto expected_gate =
      case_path / "maintenance" / text(evidence.at("gate_invocation")) /
      "gate" / ("upload-gate-" + case_path.filename().string()) / "config.json";
  const auto expected_baseline =
      case_path / "maintenance" /
      text(evidence.at("baseline_gate_invocation")) / "gate" /
      ("upload-gate-" + case_path.filename().string()) / "config.json";
  require(config_path == expected_gate &&
              case_path /
                      text(evidence.at("baseline_gate_config").at("file")) ==
                  expected_baseline,
          "gate configuration belongs to another invocation");
  require(baseline_config.at("hold_final_acks") == false &&
              baseline_config.at("run_id") == case_path.filename().string() &&
              baseline_config.at("object_prefix") == prefix,
          "baseline/fault gate mode differs");
  check_hold(gate_config, status, gate, case_path.filename().string(), prefix,
             text(evidence.at("gate_config").at("sha256")), uri,
             reports.at("candidate").at("started_ns"));
  const auto journal_path = [&](const fs::path &base, const json &value) {
    const fs::path relative(text(value));
    require(!relative.is_absolute() &&
                std::find(relative.begin(), relative.end(), "..") ==
                    relative.end(),
            "gate journal path differs");
    return files.regular(base / relative);
  };
  require(journal_path(config_path.parent_path().parent_path(),
                       gate.at("journal_file")) == gate_path,
          "gate journal path differs");
  const auto [forwarded_path, forwarded] =
      files.reference(evidence.at("baseline_gate_record"));
  require(forwarded.at("version") == 1 &&
              forwarded.at("run_id") == case_path.filename().string() &&
              forwarded.at("config_sha256") ==
                  evidence.at("baseline_gate_config").at("sha256") &&
              forwarded.at("object_prefix") == prefix &&
              text(forwarded.at("object_uri")).starts_with(prefix) &&
              forwarded.at("event") == "backend-complete-ack-forwarded" &&
              forwarded.at("ack_held") == false &&
              number(forwarded.at("backend_status")) >= 200 &&
              number(forwarded.at("backend_status")) < 300 &&
              final_upload(forwarded) &&
              positive(forwarded.at("backend_completed_ns")) &&
              number(forwarded.at("backend_completed_ns")) <
                  number(reports.at("before").at("started_ns")) &&
              journal_path(expected_baseline.parent_path().parent_path(),
                           forwarded.at("journal_file")) == forwarded_path,
          "healthy baseline final-upload forwarding is not proved");
  bool candidate_tool = false;
  for (const auto &entry :
       fs::directory_iterator(files.regular(case_path / "processes"))) {
    const auto launch = files.load(entry.path() / "launch.json");
    if (launch.value("extra", json::object())
            .value("RECOVERY_OBSERVATION_ID", json()) ==
        reports.at("candidate").at("observation_id")) {
      require(launch.at("extra").at("RECOVERY_CANDIDATE_URI") == uri,
              "candidate inspection client URI differs");
      candidate_tool = true;
      break;
    }
  }
  require(candidate_tool, "missing candidate inspection client");
  const auto [before_path, before] =
      files.reference(evidence.at("fault_before"));
  const auto [after_path, after] = files.reference(evidence.at("fault_after"));
  const auto &[fault_started, fault_ended] = states.at("fault_invocation");
  json ended = json::object();
  for (const auto key : {"id", "image_id", "state", "restart_count"})
    ended[key] = fault_ended.at(key);
  require(before_path != after_path &&
              identity(before) == identity(fault_started) &&
              before.at("state").at("Running") == true && after == ended &&
              after.at("state").at("Running") == false &&
              after.at("state").at("Pid") == 0 &&
              after.at("state").at("ExitCode") == 137 &&
              after.at("state").at("OOMKilled") == false &&
              number(reports.at("candidate").at("ended_ns")) <=
                  number(evidence.at("fault_started_ns")) &&
              number(evidence.at("fault_started_ns")) <=
                  number(evidence.at("fault_completed_ns")) &&
              number(evidence.at("fault_completed_ns")) <=
                  number(reports.at("interrupted").at("started_ns")),
          "exact held-upload compactor fault is not proved");
  std::set<fs::path> survivor_paths;
  json seen = json::array();
  for (const auto key : {"survivor_before", "survivor_after", "survivor_final",
                         "service_survivor_final"}) {
    const auto [p, v] = files.reference(evidence.at(key));
    survivor_paths.insert(p);
    seen.push_back(v);
  }
  require(survivor_paths.size() == 4 && keys(seen[0]) == survivors &&
              keys(seen[1]) == survivors && keys(seen[2]) == survivors &&
              keys(seen[3]) == std::set<std::string>{"storage", "query"},
          "all six survivor observations required");
  json original{{"storage", metadata.at("storage")},
                {"query", metadata.at("query")}};
  for (const auto &entry :
       fs::directory_iterator(files.regular(case_path / "processes"))) {
    const auto launch = files.load(entry.path() / "launch.json");
    const auto role = text(launch.at("role"));
    if (survivors.contains(role))
      original[role] = files.load(entry.path() / "started.json");
  }
  for (const auto &role : survivors)
    for (const auto &observed : seen)
      if (observed.contains(role))
        verify_survivor(observed.at(role), original.at(role));
  const json historic{{"spark_version", "4.0.1"},
                      {"iceberg_version", "1.10.1"}},
      current{{"spark_version", "4.1.4"}, {"iceberg_version", "1.12.0"}};
  const auto profile = metadata.value("lab_profile", std::string("historical"));
  const auto versions = metadata.value("maintenance_versions", historic);
  require((profile == "historical" || profile == "current") &&
              versions == (profile == "current" ? current : historic),
          "maintenance release declaration is not a pinned lab profile");
  for (const auto key : {"baseline_report", "recovered_report"}) {
    const bool is_baseline = std::string_view(key) == "baseline_report";
    const auto [report_path, recovered] = files.reference(evidence.at(key));
    const auto &compacted = recovered.at("compaction_result"),
               &effective = compacted.at("configuration");
    const auto expected_invocation = text(evidence.at(
        is_baseline ? "baseline_compactor_invocation" : "recovery_invocation"));
    const auto ids =
        snapshots(reports.at(is_baseline ? "before" : "recovered"));
    require(
        recovered.at("passed") == true && !truth(recovered.at("errors")) &&
            recovered.at("stop").at("attempted") == true &&
            recovered.at("stop").at("passed") == true &&
            report_path.parent_path() ==
                case_path / "maintenance" / expected_invocation / "spark" &&
            compacted.at("spark_version") == versions.at("spark_version") &&
            compacted.at("iceberg_version") == versions.at("iceberg_version") &&
            recovered.at("configuration") == effective &&
            effective.at("live_writers") == true &&
            effective.at("rewrite_manifests") == false &&
            effective.at("s3_endpoint") ==
                (is_baseline ? "http://compaction-upload-gate:8333"
                             : "http://storage:8333") &&
            effective.at("catalog_url") == "http://storage:8181" &&
            effective.at("rewrite_options") ==
                json{{"partial-progress.enabled", "false"},
                     {"max-concurrent-file-group-rewrites", "1"}} &&
            compacted.at("table") == "lab." + text(config.at("table")) &&
            compacted.at("retained_snapshot_rows") ==
                compacted.at("before").at("rows") &&
            number(compacted.at("after").at("rows")) >=
                number(compacted.at("before").at("rows")) &&
            ids.contains(snapshot_id(compacted.at("before").at("snapshot"))) &&
            ids.contains(snapshot_id(compacted.at("after").at("snapshot"))) &&
            truth(recovered.at("resources").at("jvm").at("generations")),
        "recovered Spark maintenance/resource report did not qualify");
    files.add(files.regular(report_path.parent_path() /
                            text(recovered.at("samples_file"))));
  }
  return {{"evidence", evidence}, {"artifacts", files.artifacts}};
}
} // namespace compactor
