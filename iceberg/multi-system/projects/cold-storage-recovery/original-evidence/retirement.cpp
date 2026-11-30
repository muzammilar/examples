#include "evidence.hpp"
#include "files.hpp"

namespace compound {
std::string_view retirement_source_sha256() { return EVIDENCE_SOURCE_SHA256; }

namespace {
using namespace evidence_files;

fs::path relative_path(const json &value) {
  const fs::path path(string(value));
  require(!path.empty() && !path.is_absolute() &&
              std::find(path.begin(), path.end(), "..") == path.end(),
          "invalid preservation seal path");
  return path;
}

void record_digest(json &artifacts, const std::string &key,
                   const json &sha256) {
  require(!artifacts.contains(key) || artifacts.at(key) == sha256,
          "original evidence changed between checks");
  artifacts[key] = sha256;
}

json document(const fs::path &path, const fs::path &root,
              const json &artifacts) {
  const auto key = owned(path, root).lexically_relative(root).generic_string();
  return artifacts.contains(key) ? load(path, root, artifacts)
                                 : json::parse(bytes(path, root));
}

json checked_seal(const fs::path &root, const fs::path &path,
                  const json &reference, const std::string &run,
                  json &artifacts, bool source) {
  const auto raw = bytes(path, root);
  const auto sha = hash(raw);
  require(sha == string(reference.at("sha256")),
          "original preservation seal changed");
  const auto seal = json::parse(raw);
  const auto &members = seal.at("files");
  require(seal.at("run_id") == run && members.is_object() && !members.empty(),
          "original preservation seal identity differs");
  const auto member_root = source ? path.parent_path() : root;
  for (const auto &[name, entry] : members.items()) {
    const auto member = owned(member_root / relative_path(name), member_root);
    const auto expected = integer(entry.at("bytes"));
    const auto checksum = digest(member, root);
    require(expected >= 0 &&
                fs::file_size(member) == static_cast<std::uint64_t>(expected) &&
                checksum == string(entry.at("sha256")),
            "original sealed artifact changed");
    record_digest(artifacts, member.lexically_relative(root).generic_string(),
                  checksum);
  }
  record_digest(artifacts, path.lexically_relative(root).generic_string(), sha);
  return seal;
}

json exported_bodies(const fs::path &root, const fs::path &directory,
                     const json &invocation, const json &artifacts) {
  json proofs = json::object();
  for (const std::string engine : {"duckdb", "clickhouse"}) {
    const auto proof =
        document(directory / (engine + "-proof.json"), root, artifacts);
    const auto filename = engine + "-rows.csv";
    const auto path = owned(directory / filename, root);
    const auto key = path.lexically_relative(root).generic_string();
    const auto checksum = digest(path, root);
    require(
        (!artifacts.contains(key) || string(artifacts.at(key)) == checksum) &&
            proof.at("run_id") == invocation.at("run_id") &&
            proof.at("verification_id") == invocation.at("verification_id") &&
            proof.at("config_sha256") == invocation.at("config_sha256") &&
            proof.at("csv_file") == filename &&
            proof.at("csv_sha256") == checksum,
        "original complete body export changed");
    proofs[engine] = proof.at("proof");
  }
  const auto &duckdb = proofs.at("duckdb");
  require(duckdb == proofs.at("clickhouse") &&
              integer(duckdb.at("rows_verified")) > 0 &&
              integer(duckdb.at("acknowledged_rows")) > 0,
          "original complete body proofs differ");
  return duckdb;
}
} // namespace

json check_retirement_original(const fs::path &case_path, const json &request) {
  const auto root = fs::absolute(case_path).lexically_normal();
  const auto run = root.filename().string();
  require(run == string(request.at("run_id")) &&
              !fs::exists(fs::symlink_status(root / "result.json")),
          "only the identified failed instrumentation case is eligible");
  json artifacts = json::object();
  const auto case_file = root / "case.json";
  const auto metadata_raw = bytes(case_file, root);
  const auto metadata = json::parse(metadata_raw);
  const auto &kind = metadata.at("kind");
  require(metadata.at("run_id") == run &&
              metadata.at("project") == request.at("project") &&
              kind == "iceberg-storage-crash",
          "original failed case identity differs");
  const auto &source_ref = request.at("source_manifest");
  const auto &artifact_ref = request.at("original_manifest");
  const auto source =
      checked_seal(root, root / relative_path(source_ref.at("path")),
                   source_ref, run, artifacts, true);
  const auto original =
      checked_seal(root, root / relative_path(artifact_ref.at("path")),
                   artifact_ref, run, artifacts, false);
  const auto &sources = metadata.at("source_sha256");
  const auto &sealed_sources = source.at("files");
  require(source.at("original_case_sha256") == hash(metadata_raw) &&
              sources.is_object() && sources.size() == sealed_sources.size(),
          "original frozen source set differs");
  for (const auto &[name, checksum] : sources.items())
    require(sealed_sources.contains(name) &&
                sealed_sources.at(name).at("sha256") == checksum,
            "original source does not match case");

  const auto rounded = integer(request.at("rounded_snapshot"));
  const auto needle =
      "Could not find snapshot with id " + std::to_string(rounded);
  const auto failure = document(root / "failure.json", root, artifacts);
  const auto error = string(failure.at("error"));
  require(failure.at("passed") == false &&
              failure.at("native_storage_preserved") == true &&
              error.find(needle) != std::string::npos &&
              error.find("recovery-verify") != std::string::npos,
          "failure is not the identified instrumentation failure");
  const auto cutoff = integer(original.at("captured_ns"));
  require(cutoff > integer(metadata.at("created_ns")),
          "invalid original process cutoff");
  const auto clients = check_clients(
      root, {{"completed_ns", cutoff},
             {"source_sha256", sources},
             {"kind", kind},
             {"allow_failed_verifiers", true},
             {"artifact_cutoff_ns", request.at("artifact_cutoff_ns")}});
  for (const auto &[key, checksum] : clients.at("artifacts").items())
    record_digest(artifacts, key, checksum);

  const auto &catalog_ref = request.at("catalog");
  const auto catalog_path = root / relative_path(catalog_ref.at("path"));
  const auto catalog_raw = bytes(catalog_path, root);
  const auto catalog_sha = hash(catalog_raw);
  require(catalog_sha == string(catalog_ref.at("sha256")),
          "original native catalog body changed");
  const auto catalog = json::parse(catalog_raw);
  const auto &data = catalog.at("metadata");
  const auto actual = integer(data.at("current-snapshot-id"));
  require(integer(data.at("format-version")) == 2 &&
              actual == integer(request.at("actual_snapshot")),
          "original exact native snapshot differs");
  json snapshot = {{"table_uuid", data.at("table-uuid")},
                   {"snapshot_id", actual},
                   {"metadata_location", catalog.at("metadata-location")}};
  record_digest(artifacts,
                catalog_path.lexically_relative(root).generic_string(),
                catalog_sha);

  const auto workload = root / ("recovery-" + run);
  const auto config = digest(workload / "config.json", root);
  const auto verify = relative_path(request.at("verification_id"));
  require(verify == verify.filename(), "invalid original verification ID");
  const auto directory = workload / "verifications" / verify;
  const auto invocation =
      document(directory / "invocation.json", root, artifacts);
  require(invocation.at("diagnostic") == false &&
              invocation.at("run_id") == run &&
              invocation.at("verification_id") == verify.string() &&
              invocation.at("config_sha256") == config &&
              !fs::exists(fs::symlink_status(directory / "verified.json")),
          "original verification identity/verdict differs");
  const auto storage =
      document(directory / "storage-metrics.json", root, artifacts);
  const auto failed = document(directory / "failure.json", root, artifacts);
  auto rounded_snapshot = snapshot;
  rounded_snapshot["snapshot_id"] = rounded;
  require(storage.at("passed") == false &&
              string(storage.at("unavailable_error")).find(needle) !=
                  std::string::npos &&
              string(failed.at("error")).find(needle) != std::string::npos &&
              integer(storage.at("snapshot").at("snapshot_id")) == rounded &&
              storage.at("snapshot") == rounded_snapshot,
          "original failure is not isolated to snapshot instrumentation");
  const auto bodies = exported_bodies(root, directory, invocation, artifacts);
  for (const auto name :
       {"verify-start-catalog.json", "verify-duckdb-catalog.json",
        "verify-clickhouse-catalog.json"}) {
    const auto old_catalog = document(directory / name, root, artifacts);
    require(old_catalog.at("available") == true &&
                old_catalog.at("body_sha256") == catalog_sha &&
                integer(old_catalog.at("load_table")
                            .at("metadata")
                            .at("current-snapshot-id")) == rounded,
            "original rounded catalog identity differs");
  }
  return {{"metadata", metadata},
          {"completed_ns", cutoff},
          {"snapshot", snapshot},
          {"proof", bodies},
          {"artifacts", artifacts}};
}
} // namespace compound
