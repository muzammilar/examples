#include "evidence.hpp"
#include "files.hpp"
#include <cmath>
#include <set>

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
    remember(file, hash(body));
    return json::parse(body);
  }
  const json &recorded(const fs::path &path) const {
    return artifacts.at(
        owned(path, root).lexically_relative(root).generic_string());
  }

private:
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
} // namespace compound
