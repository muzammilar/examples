#include "evidence.hpp"
#include "files.hpp"
#include <cmath>
#include <map>
#include <regex>
#include <set>
#include <sstream>
#include <utility>
#include <vector>

namespace compound {
std::string_view verification_source_sha256() { return EVIDENCE_SOURCE_SHA256; }

namespace {
using namespace evidence_files;

class ProofFiles {
public:
  explicit ProofFiles(const fs::path &case_path)
      : root(fs::absolute(case_path).lexically_normal()) {}

  fs::path root;
  json artifacts = json::object();

  std::string checksum(const fs::path &path) {
    const auto file = owned(path, root);
    return remember(file, digest(file, root));
  }
  json read(const fs::path &path) {
    const auto file = owned(path, root);
    const auto body = bytes(file, root);
    require(body.find('\0') == body.npos, "raw NUL in verification JSON");
    remember(file, hash(body));
    documents.insert(file);
    return json::parse(body);
  }
  json lines(const fs::path &path) {
    const auto file = owned(path, root);
    const auto body = bytes(file, root);
    require(body.find('\0') == body.npos, "raw NUL in verification JSON");
    remember(file, hash(body));
    documents.insert(file);
    require(body.empty() || body.back() == '\n',
            "incomplete finalized resource history");
    std::istringstream input(body);
    json rows = json::array();
    for (std::string line; std::getline(input, line);)
      rows.push_back(json::parse(line));
    return rows;
  }

  const json &recorded(const fs::path &path) const {
    return artifacts.at(
        owned(path, root).lexically_relative(root).generic_string());
  }

  void finish() const {
    for (const auto &path : documents)
      require(recorded(path) == digest(path, root),
              "verification evidence changed after parsing");
  }

private:
  std::set<fs::path> documents;
  std::string remember(const fs::path &file, std::string sha) {
    const auto key = file.lexically_relative(root).generic_string();
    require(!artifacts.contains(key) || artifacts.at(key) == sha,
            "verification evidence changed during inspection");
    artifacts[key] = sha;
    return sha;
  }
};

std::set<std::string> keys(const json &object) {
  require(object.is_object(), "expected verification object");
  std::set<std::string> result;
  for (auto it = object.begin(); it != object.end(); ++it)
    result.insert(it.key());
  return result;
}

std::set<std::string> filenames(const fs::path &directory,
                                std::string_view suffix) {
  std::set<std::string> result;
  for (const auto &file : fs::directory_iterator(directory)) {
    const auto name = file.path().filename().string();
    if (name.ends_with(suffix))
      result.insert(name);
  }
  return result;
}

bool alphabet(const json &value, std::string_view characters,
              std::size_t length = 0) {
  if (!value.is_string())
    return false;
  const auto &text = value.get_ref<const std::string &>();
  return !text.empty() && (!length || text.size() == length) &&
         text.find_first_not_of(characters) == std::string::npos;
}

constexpr std::string_view lowercase_hex = "0123456789abcdef";

json built_sources(const fs::path &lab, const json &request) {
  const auto app = owned(lab / "app", lab);
  auto names = filenames(app, ".go");
  require(!names.empty(), "no local Go workload sources");
  names.insert({"go.mod", "go.sum", "Dockerfile", "Dockerfile.duckdb2",
                "go.duckdb2.mod", "go.duckdb2.sum"});

  json actual = json::object();
  std::istringstream sources(string(request.at("sources")));
  for (std::string line; std::getline(sources, line);) {
    std::istringstream row(line);
    std::string checksum, filename;
    row >> checksum >> std::ws;
    std::getline(row, filename);
    if (filename.starts_with('*'))
      filename.erase(0, 1);
    require(alphabet(checksum, lowercase_hex, 64) && names.erase(filename) == 1,
            "built workload sources differ: invalid or duplicate entry");
    require(digest(app / filename, app) == checksum,
            "built workload sources differ from current app source");
    actual[filename] = checksum;
  }
  require(names.empty(), "built workload sources differ: missing entry");

  std::istringstream binary(string(request.at("binary")));
  std::string checksum, filename, trailing;
  require(bool(binary >> checksum >> filename) && !(binary >> trailing) &&
              alphabet(checksum, lowercase_hex, 64) &&
              filename == "/usr/local/bin/lab",
          "invalid native workload binary hash");
  return {{"sources", actual}, {"binary_sha256", checksum}};
}

json storage_settings(const json &request) {
  static const std::regex storage_release(R"(\b4\.54\b)");
  const auto version = string(request.at("storage_version"));
  constexpr std::int64_t memory_limit = 629145600;
  constexpr std::int64_t slots = 16;
  require(std::regex_search(version, storage_release) &&
              version.find("5ef99c1d8") != version.npos &&
              request.at("clickhouse_version") == "26.10.10.3" &&
              integer(request.at("topology").at("Topology").at("Max")) == slots,
          "current native versions or bounded storage settings differ");

  constexpr std::string_view metric = "go_gc_gomemlimit_bytes ";
  std::istringstream metrics(string(request.at("metrics")));
  bool seen = false;
  for (std::string line; std::getline(metrics, line);) {
    if (!line.starts_with(metric))
      continue;
    std::istringstream fields(line.substr(metric.size()));
    std::string sample, trailing;
    require(!seen && bool(fields >> sample) && !(fields >> trailing),
            "expected one native Go memory limit");
    double value = 0;
    std::istringstream number(sample);
    require(bool(number >> value) && number.eof() &&
                value == static_cast<double>(memory_limit),
            "current native storage settings differ: Go memory limit");
    seen = true;
  }
  require(seen, "expected one native Go memory limit");

  const auto &args = request.at("command");
  require(args.is_array() && !args.empty() && args.front() == "mini",
          "native storage command must launch weed mini");
  std::map<std::string, std::string> options;
  for (std::size_t i = 1; i < args.size(); ++i) {
    const auto arg = string(args.at(i));
    const auto equals = arg.find('=');
    const auto prefix = arg.starts_with("--") ? 2U : 1U;
    require(arg.starts_with('-') && equals != arg.npos && equals > prefix &&
                arg[prefix] != '-',
            "native storage command requires explicit name=value flags");
    require(options
                .emplace(arg.substr(prefix, equals - prefix),
                         arg.substr(equals + 1))
                .second,
            "duplicate native storage command setting");
  }
  const std::map<std::string, std::string> required = {
      {"volume.max", "16"},
      {"master.volumeSizeLimitMB", "256"},
      {"s3.readerCacheSizeMB", "256"},
      {"s3.cacheCapacityMB", "0"}};
  for (const auto &[name, expected] : required) {
    const auto found = options.find(name);
    require(found != options.end() && found->second == expected,
            "native storage command setting differs");
  }
  return {{"effective_go_memory_limit_bytes", memory_limit},
          {"native_volume_slots", slots},
          {"reader_budget_MiB", 256}};
}

void native_versions(ProofFiles &files, const fs::path &directory,
                     const json &proof, const json &storage,
                     bool require_versions) {
  if (!proof.contains("native_versions") &&
      !storage.contains("native_versions")) {
    require(!require_versions, "native version evidence is required");
    return;
  }
  const auto ref = proof.value("native_versions", json());
  require(ref.is_object() &&
              keys(ref) == std::set<std::string>{"file", "sha256"} &&
              ref == storage.value("native_versions", json()) &&
              ref.at("file") == "native-versions.json",
          "native version references differ");
  const auto path = directory / "native-versions.json";
  const auto versions = files.read(path);
  require(files.recorded(path) == ref.at("sha256"),
          "native version evidence changed");

  const auto engine = versions.value("engine", json());
  const auto binding = versions.value("duckdb_go_version", json());
  const auto platform = versions.value("platform", json());
  constexpr std::string_view hex = "0123456789abcdef";
  require(((engine == "v2.0.1" && binding == "v2.20000.0") ||
           (engine == "v1.5.5" && binding == "v2.10505.0")) &&
              alphabet(platform, "abcdefghijklmnopqrstuvwxyz0123456789_") &&
              alphabet(versions.value("lab_binary_sha256", json()), hex, 64),
          "invalid native engine/binding identity");
  const auto ext = versions.value("extensions", json());
  require(ext.is_array() && ext.size() == 3, "invalid native extension set");
  const auto prefix =
      "/opt/duckdb/extensions/" + string(engine) + "/" + string(platform) + "/";
  std::set<std::string> names;
  for (const auto &item : ext) {
    require(item.is_object(), "invalid native extension set");
    const auto name = string(item.at("name"));
    names.insert(name);
    require(alphabet(item.value("version", json()), hex) &&
                alphabet(item.value("sha256", json()), hex, 64) &&
                item.value("installed", json()) == true &&
                item.value("loaded", json()).is_boolean() &&
                item.value("install_path", json()) ==
                    prefix + name + ".duckdb_extension",
            "invalid native extension identity/path");
  }
  require(names == std::set<std::string>{"avro", "httpfs", "iceberg"},
          "invalid native extension set");
}

void verify_storage(ProofFiles &files, const fs::path &directory,
                    const json &proof, bool require_versions,
                    const std::string &config_sha) {
  const auto path = directory / "storage-metrics.json";
  const auto storage = files.read(path);
  const auto &ref = proof.at("storage_metrics");
  const auto snapshot = proof.at("snapshot").dump();
  require(ref.at("file") == path.filename().string() &&
              ref.at("snapshot").dump() == snapshot &&
              ref.at("sha256") == files.recorded(path),
          "native storage measurement evidence changed");
  require(storage.at("passed") == true &&
              storage.at("run_id") == files.root.filename().string() &&
              storage.at("verification_id") == directory.filename().string() &&
              storage.at("config_sha256") == config_sha &&
              storage.at("snapshot").dump() == snapshot,
          "native storage measurement identity differs");
  native_versions(files, directory, proof, storage, require_versions);
  const auto &totals = storage.at("totals");
  for (const auto key : {"files", "rows", "file_bytes", "column_chunks",
                         "compressed_chunk_bytes", "uncompressed_chunk_bytes"})
    require(integer(totals.at(key)) > 0,
            "invalid native storage measurement totals/ratio");
  const auto &ratio = storage.at("encoded_parquet_chunk_compression_ratio");
  const auto expected =
      static_cast<double>(integer(totals.at("uncompressed_chunk_bytes"))) /
      integer(totals.at("compressed_chunk_bytes"));
  require(storage.at("files").is_array() &&
              integer(totals.at("files")) ==
                  static_cast<std::int64_t>(storage.at("files").size()) &&
              integer(totals.at("rows")) ==
                  integer(proof.at("exports").at("duckdb").at("proof").at(
                      "rows_verified")) &&
              ratio.is_number() && std::isfinite(ratio.get<double>()) &&
              std::abs(ratio.get<double>() - expected) <=
                  1e-12 * std::max(std::abs(ratio.get<double>()), expected),
          "invalid native storage measurement totals/ratio");
}
} // namespace

json check_runtime_proof(const fs::path &lab, const json &request) {
  const auto mode = string(request.at("mode"));
  if (mode == "built-sources")
    return built_sources(lab, request);
  require(mode == "storage-settings", "unknown runtime proof mode");
  return storage_settings(request);
}

json check_clients(const fs::path &case_path, const json &request) {
  ProofFiles files(case_path);
  const auto profile_path = files.root / "profile.json";
  const auto images = files.read(profile_path).at("images");
  const auto completed = integer(request.at("completed_ns"));
  const auto &cutoff = request.at("artifact_cutoff_ns");
  const auto artifact_cutoff = cutoff.is_null() ? INT64_MAX : integer(cutoff);
  const bool allow_failed = request.at("allow_failed_verifiers").get<bool>();
  json sources = json::object(), artifacts = json::object();
  const auto &source_sha = request.at("source_sha256");
  require(source_sha.is_object(), "invalid original client sources");
  for (const auto &[name, checksum] : source_sha.items()) {
    if (!name.starts_with("app/"))
      continue;
    const auto filename = fs::path(name).filename().string();
    require(!filename.empty() && !sources.contains(filename),
            "duplicate original client build source");
    sources[filename] = string(checksum);
  }

  std::set<std::string> roles, identities;
  std::multiset<std::string> tools;
  const auto processes = owned(files.root / "processes", files.root);
  for (const auto &entry : fs::directory_iterator(processes)) {
    const auto directory = owned(entry.path(), files.root);
    const auto launch_path = directory / "launch.json";
    const auto started_path = directory / "started.json";
    const auto ended_path = directory / "ended.json";
    const auto launch = files.read(launch_path);
    const auto started = files.read(started_path);
    const auto ended = files.read(ended_path);
    require(launch.at("run_id") == files.root.filename().string() &&
                launch.at("invocation") == directory.filename().string(),
            "external client invocation identity changed");
    const auto service = string(launch.at("service"));
    const auto command = string(launch.at("command"));
    const auto role = string(launch.at("role"));
    require(service == "recovery-tools" || service == "recovery-writer" ||
                service == "recovery-reader",
            "unrecognized recovery client role");
    const auto created = integer(launch.at("created_host_ns"));
    const bool original = created <= completed;
    const bool verifier =
        service == "recovery-tools" && command == "recovery-verify";
    require(original || verifier,
            "post-result mutation actor is not an authorized verification");
    const auto &state = ended.at("state");
    const auto id = string(ended.at("id"));
    require(!id.empty() && identities.insert(id).second &&
                ended.at("id") == started.at("id") &&
                ended.at("image_id") == started.at("image_id") &&
                state.at("Running") == false && integer(state.at("Pid")) == 0,
            "external client lacks matching positive fencing");
    if (original) {
      const auto exit = integer(state.at("ExitCode"));
      const bool failed =
          allow_failed && verifier && exit == 1 && ended.at("clean") == false;
      require(((ended.at("clean") == true && exit == 0) || failed) &&
                  ended.at("forced") == false && ended.at("aborted") == false &&
                  state.at("OOMKilled") == false &&
                  state.at("StartedAt") ==
                      started.at("state").at("StartedAt") &&
                  integer(ended.at("restart_count")) ==
                      integer(started.at("restart_count")),
              "original client did not end cleanly");
      require(started.at("image_id") == images.at(service),
              "original client image differs from frozen profile");
      require(started.at("built_source").at("sources") == sources,
              "original client build sources differ from frozen case");
      if (service == "recovery-tools")
        tools.insert(command);
    }
    if (service != "recovery-tools") {
      require(role.starts_with(service == "recovery-writer" ? "writer-"
                                                            : "reader-"),
              "original actor role differs from service");
      require(roles.insert(role).second, "duplicate original actor");
    }
    if (created <= artifact_cutoff) {
      for (const auto &artifact : fs::recursive_directory_iterator(directory)) {
        const auto path = owned(artifact.path(), files.root);
        if (fs::is_regular_file(path))
          artifacts[path.lexically_relative(files.root).generic_string()] =
              files.checksum(path);
        else
          require(fs::is_directory(path), "non-regular client evidence");
      }
    } else {
      for (const auto &path : {launch_path, started_path, ended_path})
        files.checksum(path);
    }
  }
  require(roles == std::set<std::string>{"writer-000", "writer-001",
                                         "reader-000", "reader-001"},
          "missing external actor lifecycle proof");
  std::multiset<std::string> expected{"recovery-seed", "recovery-verify"};
  if (allow_failed)
    expected.insert("recovery-verify");
  if (request.at("kind") == "iceberg-compactor-crash")
    for (int i = 0; i < 4; ++i)
      expected.insert("recovery-inspect");
  require(tools == expected, "missing original seed/verification client proof");
  files.checksum(profile_path);
  return {{"artifacts", artifacts}};
}

json check_native_versions(const fs::path &case_path, const json &request) {
  ProofFiles files(case_path);
  const auto directory =
      owned(files.root / string(request.at("directory")), files.root);
  native_versions(files, directory, request.at("proof"), request.at("storage"),
                  request.at("require_versions").get<bool>());
  return {{"artifacts", files.artifacts}};
}

json check_verification(const fs::path &case_path, const json &request) {
  ProofFiles files(case_path);
  const auto run = files.root.filename().string();
  const auto id = string(request.at("verification_id"));
  require(fs::path(id).filename() == id && !id.empty() && id != "." &&
              id != "..",
          "invalid verification directory identity");
  const auto workload = owned(files.root / ("recovery-" + run), files.root);
  const auto directory = workload / "verifications" / id;
  const auto verified_path = directory / "verified.json";
  const auto proof = files.read(verified_path);
  require(files.recorded(verified_path) == request.at("verification_sha256"),
          "verification evidence changed");
  for (const auto flag :
       {"passed", "qualified", "integrity_passed", "actor_lifecycle_passed",
        "strict_mutation_history_passed", "reader_contract_passed"})
    require(proof.at(flag) == true,
            "failed or diagnostic verification cannot authorize teardown");
  const auto &issues = proof.at("qualification_issues");
  require(proof.at("diagnostic") == false &&
              (issues.is_null() || (issues.is_array() && issues.empty())),
          "failed or diagnostic verification cannot authorize teardown");

  const auto config_path = workload / "config.json";
  const auto config = files.read(config_path);
  const auto config_sha = string(files.recorded(config_path));
  require(integer(config.at("version")) == 1 && config.at("run_id") == run &&
              config.at("table") == request.at("table") &&
              proof.at("run_id") == run && proof.at("verification_id") == id &&
              proof.at("config_sha256") == config_sha,
          "verification/config identity mismatch");
  require(integer(config.at("writers")) == 2 &&
              integer(config.at("readers")) == 2,
          "unexpected actor topology in fixture");
  const std::array actors{"writer-000", "writer-001", "reader-000",
                          "reader-001"};
  std::set<std::string> journals{"bootstrap.jsonl", "seed.jsonl",
                                 "seed-checks.jsonl"};
  std::set<std::string> ended;
  for (const auto actor : actors) {
    journals.insert(std::string(actor) + ".jsonl");
    ended.insert(std::string(actor) + "-ended.json");
  }
  require(filenames(workload, ".jsonl") == journals,
          "witness file set changed");
  journals.insert("config.json");
  journals.insert("seed-complete.json");
  const auto &history = proof.at("history_sha256");
  require(keys(history) == journals, "witness file set changed");
  for (const auto &name : journals)
    require(files.checksum(workload / name) == string(history.at(name)),
            "witness bytes changed");

  const auto seed = files.read(workload / "seed-complete.json");
  require(seed.at("run_id") == run && seed.at("config_sha256") == config_sha &&
              integer(seed.at("rows")) == integer(config.at("seed_rows")),
          "seed completion identity differs");
  require(filenames(workload, "-ended.json") == ended,
          "actor completion file set changed");
  for (const auto actor : actors) {
    const auto state =
        files.read(workload / (std::string(actor) + "-ended.json"));
    require(state.at("run_id") == run &&
                state.at("config_sha256") == config_sha &&
                state.at("clean_shutdown") == true,
            "actor completion identity/clean shutdown differs");
    if (std::string_view(actor).starts_with("reader"))
      require(state.at("engine") == (std::string_view(actor) == "reader-000"
                                         ? "duckdb"
                                         : "clickhouse"),
              "reader completion engine differs");
  }
  const auto invocation = files.read(directory / "invocation.json");
  require(invocation.at("run_id") == run &&
              invocation.at("verification_id") == id &&
              invocation.at("config_sha256") == config_sha &&
              invocation.at("diagnostic") == false,
          "verification invocation identity differs");
  require(integer(proof.at("utc_ns")) >= integer(request.at("newest_ns")),
          "stale verification predates latest fixture operation");
  const auto &exports = proof.at("exports");
  require(keys(exports) == std::set<std::string>{"duckdb", "clickhouse"},
          "both engines require complete exports");
  for (const auto &[engine, entry] : exports.items()) {
    const auto name = engine + "-rows.csv";
    require(entry.at("run_id") == run && entry.at("verification_id") == id &&
                entry.at("config_sha256") == config_sha &&
                entry.at("csv_file") == name,
            "export identity differs");
    const auto native = files.read(directory / (engine + "-proof.json"));
    require(native.dump() == entry.dump() && files.checksum(directory / name) ==
                                                 string(entry.at("csv_sha256")),
            "full-body CSV/proof changed");
  }
  require(exports.at("duckdb").at("proof").dump() ==
              exports.at("clickhouse").at("proof").dump(),
          "full-engine body proofs differ");
  verify_storage(files, directory, proof,
                 request.at("require_versions").get<bool>(), config_sha);
  return {{"proof", proof}, {"artifacts", files.artifacts}};
}

namespace {
json fence(const json &ended) {
  json value;
  for (const auto *name : {"id", "image_id", "state", "restart_count"})
    value[name] = ended.at(name);
  return value;
}
std::string canonical_uuid(const json &value) {
  const auto id = string(value);
  require(id.size() == 36 && id[14] == '4' &&
              std::string_view("89ab").find(id[19]) != std::string_view::npos,
          "expected canonical version-4 verification UUID");
  for (std::size_t i = 0; i < id.size(); ++i)
    require((i == 8 || i == 13 || i == 18 || i == 23)
                ? id[i] == '-'
                : std::string_view("0123456789abcdef").find(id[i]) !=
                      std::string_view::npos,
            "expected canonical verification UUID");
  return id;
}
json readonly_fences(ProofFiles &files, const json &request) {
  const auto cutoff = integer(request.at("original_cutoff"));
  const auto end = request.value("completed_ns", json());
  json expected = json::object();
  for (const auto &entry :
       fs::directory_iterator(owned(files.root / "processes", files.root))) {
    const auto directory = owned(entry.path(), files.root);
    const auto launch = files.read(directory / "launch.json");
    const auto created = integer(launch.at("created_host_ns"));
    if (created <= cutoff || (!end.is_null() && created > integer(end)))
      continue;
    require(launch.at("service") == "recovery-tools" &&
                launch.at("command") == "recovery-verify" &&
                launch.at("run_id") == files.root.filename().string() &&
                launch.at("invocation") == directory.filename().string(),
            "later retirement helper is not the owned read-only verifier");
    const auto ended = files.read(directory / "ended.json");
    require(ended.at("state").at("Running") == false &&
                integer(ended.at("state").at("Pid")) == 0,
            "later retirement helper is not positively fenced");
    auto value = fence(ended);
    value["invocation"] = directory.filename().string();
    value["service"] = launch.at("service");
    expected[directory.filename().string()] = value;
  }
  return expected;
}
json corrected(ProofFiles &files, const json &request) {
  std::vector<std::pair<fs::path, json>> matches;
  for (const auto &entry :
       fs::directory_iterator(owned(files.root / "processes", files.root))) {
    const auto launch = files.read(entry.path() / "launch.json");
    if (launch.value("extra", json::object())
            .value("RECOVERY_VERIFICATION_ID", json()) ==
        request.at("verification_id"))
      matches.emplace_back(entry.path(), launch);
  }
  require(matches.size() == 1,
          "one exact corrected verification client required");
  const auto &[directory, launch] = matches.front();
  const auto started = files.read(directory / "started.json");
  const auto ended = files.read(directory / "ended.json");
  json sources = json::object();
  for (const auto &[name, checksum] : request.at("sources").items()) {
    if (!name.starts_with("app/"))
      continue;
    const auto key = fs::path(name).filename().string();
    require(!sources.contains(key), "duplicate corrected build source name");
    sources[key] = checksum;
  }
  const auto &state = ended.at("state");
  require(
      launch.at("run_id") == files.root.filename().string() &&
          launch.at("invocation") == directory.filename().string() &&
          launch.at("service") == "recovery-tools" &&
          launch.at("command") == "recovery-verify" &&
          launch.value("extra", json::object())
                  .value("RECOVERY_DIAGNOSTIC", json("false")) == "false" &&
          started.at("image_id") ==
              request.at("plan").at("images").at("recovery-tools") &&
          started.at("built_source").at("sources").dump() == sources.dump() &&
          ended.at("clean") == true && ended.at("forced") == false &&
          ended.at("aborted") == false && state.at("Running") == false &&
          integer(state.at("Pid")) == 0 && integer(state.at("ExitCode")) == 0 &&
          state.at("OOMKilled") == false &&
          !string(state.at("StartedAt")).empty() &&
          string(state.at("StartedAt")) ==
              string(started.at("state").at("StartedAt")) &&
          integer(ended.at("restart_count")) >= 0 &&
          integer(ended.at("restart_count")) ==
              integer(started.at("restart_count")) &&
          ended.at("id") == started.at("id") &&
          ended.at("image_id") == started.at("image_id"),
      "corrected verification client identity/source/clean exit differs");
  const auto role = string(launch.at("role"));
  require(!role.empty() && role != "storage" && role != "clickhouse",
          "corrected helper sampler role collides");
  return {{"native", fence(ended)},
          {"role", launch.at("role")},
          {"invocation", directory.filename().string()}};
}
void add_tree(ProofFiles &files, const fs::path &directory, json &selected) {
  require(fs::is_directory(owned(directory, files.root)),
          "missing read-only verification directory");
  for (const auto &entry : fs::recursive_directory_iterator(directory)) {
    require(!entry.is_symlink(), "linked read-only verification artifact");
    if (entry.is_regular_file())
      selected[entry.path().lexically_relative(files.root).generic_string()] =
          files.checksum(entry.path());
  }
}
struct Collector {
  std::string id;
  json invocation, result;
};
Collector collector(ProofFiles &files, const fs::path &directory) {
  require(
      directory.parent_path() == files.root / "preservation" &&
          directory.filename().string().starts_with("corrected-verification-"),
      "completed export must be the owned preservation job");
  const auto invocation = files.read(directory / "invocation.json");
  const auto id = canonical_uuid(invocation.at("verification_id"));
  const auto result = files.read(directory / "result.json");
  require(directory.filename().string() == "corrected-verification-" + id &&
              invocation.at("run_id") == files.root.filename().string() &&
              result.at("verification_id") == id &&
              result.at("data_verification_passed") == true &&
              result.at("original_case_passed") == false &&
              result.at("error").is_null() &&
              integer(result.at("completed_ns")) >
                  integer(invocation.at("started_ns")),
          "completed read-only export did not finalize cleanly");
  return {id, invocation, result};
}
} // namespace

json check_retirement_readonly(const fs::path &case_path, const json &request) {
  ProofFiles files(case_path);
  const auto operation = string(request.at("operation"));
  json result, selected;
  if (operation == "original-fences") {
    result = json::object();
    for (const auto &entry :
         fs::directory_iterator(owned(files.root / "processes", files.root))) {
      const auto launch = files.read(entry.path() / "launch.json");
      if (integer(launch.at("created_host_ns")) >
          integer(request.at("original_cutoff")))
        continue;
      auto value = fence(files.read(entry.path() / "ended.json"));
      value["invocation"] = entry.path().filename().string();
      value["service"] = launch.at("service");
      result[entry.path().filename().string()] = value;
    }
  } else if (operation == "readonly-fences") {
    result = readonly_fences(files, request);
  } else if (operation == "corrected-client") {
    result = corrected(files, request);
  } else if (operation == "corrected-catalog") {
    auto checked = check_verification(case_path, request.at("verification"));
    const auto &proof = checked.at("proof");
    require(proof.at("snapshot").dump() == request.at("snapshot").dump() &&
                proof.at("exports").at("duckdb").at("proof").dump() ==
                    request.at("bodies").dump(),
            "corrected verification changed original snapshot/body proof");
    const auto directory =
        files.root / ("recovery-" + files.root.filename().string()) /
        "verifications" /
        canonical_uuid(request.at("verification").at("verification_id"));
    const auto config = files.checksum(
        files.root / ("recovery-" + files.root.filename().string()) /
        "config.json");
    for (const auto *name :
         {"verify-start-catalog.json", "verify-duckdb-catalog.json",
          "verify-clickhouse-catalog.json"}) {
      const auto record = files.read(directory / name);
      const auto &body = record.at("load_table");
      const json snapshot{
          {"table_uuid", body.at("metadata").at("table-uuid")},
          {"snapshot_id", body.at("metadata").at("current-snapshot-id")},
          {"metadata_location", body.at("metadata-location")}};
      require(record.at("available") == true &&
                  record.at("run_id") == files.root.filename().string() &&
                  record.at("config_sha256") == config &&
                  record.at("body_sha256") == request.at("catalog_sha256") &&
                  snapshot.dump() == request.at("snapshot").dump(),
              "corrected native catalog changed from original raw body");
    }
    result = proof;
    for (const auto &[name, sha] : checked.at("artifacts").items()) {
      require(!files.artifacts.contains(name) ||
                  files.artifacts.at(name) == sha,
              "corrected artifacts changed between checks");
      files.artifacts[name] = sha;
    }
  } else if (operation == "readonly-artifacts") {
    selected = json::object();
    const auto completed = integer(request.at("completed_ns"));
    const auto workload =
        files.root / ("recovery-" + files.root.filename().string());
    for (const auto &entry : fs::directory_iterator(
             owned(workload / "verifications", files.root))) {
      const auto invocation = files.read(entry.path() / "invocation.json");
      require(invocation.at("run_id") == files.root.filename().string() &&
                  canonical_uuid(invocation.at("verification_id")) ==
                      entry.path().filename().string(),
              "read-only verification directory identity differs");
      if (integer(invocation.at("utc_ns")) <= completed)
        add_tree(files, entry.path(), selected);
    }
    for (const auto &entry : fs::directory_iterator(
             owned(files.root / "preservation", files.root))) {
      const auto name = entry.path().filename().string();
      if (!name.starts_with("corrected-verification-"))
        continue;
      const auto invocation = files.read(entry.path() / "invocation.json");
      require(invocation.at("run_id") == files.root.filename().string() &&
                  name == "corrected-verification-" +
                              canonical_uuid(invocation.at("verification_id")),
              "preserved collector invocation identity differs");
      if (integer(invocation.at("started_ns")) <= completed) {
        files.read(entry.path() / "result.json");
        add_tree(files, entry.path(), selected);
      }
    }
    result = nullptr;
  } else if (operation == "completed-export") {
    const auto directory =
        owned(files.root / string(request.at("directory")), files.root);
    const auto collected = collector(files, directory);
    const auto &id = collected.id;
    const auto &invocation = collected.invocation;
    const auto &completed = collected.result;
    require(invocation.dump() == request.at("invocation").dump() &&
                completed.dump() == request.at("result").dump(),
            "completed export changed during admission");
    const auto verified_path = files.root /
                               ("recovery-" + files.root.filename().string()) /
                               "verifications" / id / "verified.json";
    const auto verified = files.read(verified_path);
    const auto config_sha = files.checksum(
        files.root / ("recovery-" + files.root.filename().string()) /
        "config.json");
    require(verified.at("run_id") == files.root.filename().string() &&
                verified.at("verification_id") == id &&
                verified.at("config_sha256") == config_sha &&
                verified.at("diagnostic") == false &&
                verified.at("integrity_passed") == true,
            "verification identity/config/integrity differs");
    for (const auto *flag :
         {"passed", "qualified", "actor_lifecycle_passed",
          "strict_mutation_history_passed", "reader_contract_passed"})
      require(verified.at(flag) == true, "native verification did not qualify");
    require(!truth(verified.at("qualification_issues")),
            "native verification did not qualify");
    const json reference{
        {"verification_id", id},
        {"verification_sha256", files.recorded(verified_path)}};
    require(reference.dump() == completed.at("reference").dump(),
            "completed export reference changed");
    const auto client = corrected(files, {{"verification_id", id},
                                          {"plan", request.at("plan")},
                                          {"sources", request.at("sources")}});
    auto records = files.lines(directory / "resources.jsonl");
    const json identities{
        {"storage", request.at("storage_id")},
        {"clickhouse", request.at("query_id")},
        {string(client.at("role")), client.at("native").at("id")}};
    for (const auto &record : records) {
      const auto role = string(record.at("role"));
      require(identities.contains(role) &&
                  record.at("container_id") == identities.at(role) &&
                  integer(record.at("host_ended_ns")) <=
                      integer(completed.at("completed_ns")),
              "completed export sampler identity/time differs");
    }
    require(integer(verified.at("utc_ns")) >=
                std::max(integer(request.at("newest_ns")),
                         integer(invocation.at("started_ns"))),
            "completed export predates latest fixture operation");
    result = {{"reference", reference},
              {"client", client},
              {"started_ns", invocation.at("started_ns")}};
    result["records"] = std::move(records);
  } else if (operation == "completed-artifacts") {
    const auto directory =
        owned(files.root / string(request.at("directory")), files.root);
    const auto collected = collector(files, directory);
    require(collected.id == canonical_uuid(request.at("verification_id")),
            "completed collector artifact identity differs");
    for (const auto *name : {"invocation.json", "result.json", "profile.json",
                             "resources.jsonl", "resource-summary.json"})
      files.checksum(directory / name);
    result = nullptr;
  } else {
    throw std::runtime_error("unknown read-only retirement operation");
  }
  if ((operation == "original-fences" || operation == "readonly-fences") &&
      request.contains("fences")) {
    const auto &actual = request.at("fences");
    const auto *error = operation == "original-fences"
                            ? "saved original native fence set differs"
                            : "saved later helper native fence set differs";
    require(actual.is_array() && actual.size() == result.size() &&
                (operation == "original-fences" ? result.size() == 7
                                                : !result.empty()),
            error);
    std::set<std::string> identities;
    for (const auto &[invocation, value] : result.items()) {
      const auto id = string(value.at("id"));
      require(!id.empty() && identities.insert(id).second, error);
    }
    std::set<std::string> seen;
    for (const auto &value : actual) {
      const auto invocation = string(value.at("invocation"));
      require(result.contains(invocation) && seen.insert(invocation).second &&
                  result.at(invocation).dump() == value.dump(),
              error);
    }
  }
  files.finish();
  json output;
  output["value"] = std::move(result);
  output["artifacts"] =
      selected.is_null() ? std::move(files.artifacts) : std::move(selected);
  return output;
}
} // namespace compound
