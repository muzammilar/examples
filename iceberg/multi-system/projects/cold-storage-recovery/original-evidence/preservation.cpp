#include "evidence.hpp"
#include "files.hpp"
#include <map>
#include <regex>
#include <string_view>

namespace compound {
std::string_view preservation_source_sha256() { return EVIDENCE_SOURCE_SHA256; }

namespace {
using namespace evidence_files;

fs::path relative_file(const json &value) {
  const fs::path path(string(value));
  require(!path.empty() && !path.is_absolute() &&
              std::find(path.begin(), path.end(), "..") == path.end(),
          "preservation reference escaped its owner");
  return path;
}

json pinned(const fs::path &root, const json &reference, const json &files) {
  const auto relative = relative_file(reference.at("file"));
  const auto key = relative.generic_string();
  require(files.contains(key) && files.at(key) == reference.at("sha256"),
          "reviewed preservation input changed");
  return load(root / relative, root, files);
}

json stopped_clients(const fs::path &root, const json &files,
                     const std::set<std::string> &originals) {
  json clients = json::array();
  std::set<std::string> found;
  std::set<std::string> ids;
  for (const std::string parent : {"processes", "maintenance"}) {
    std::set<fs::path> entries;
    for (const auto &entry : fs::directory_iterator(owned(root / parent, root)))
      entries.insert(entry.path());
    for (const auto &entry : entries) {
      const auto directory = owned(entry, root);
      const auto relative = directory.lexically_relative(root).generic_string();
      const auto launch = load(directory / "launch.json", root, files);
      const auto started = load(directory / "started.json", root, files);
      const auto ended = load(directory / "ended.json", root, files);
      if (originals.contains(relative))
        found.insert(relative);
      else
        require(parent == "processes" &&
                    launch.at("service") == "recovery-tools" &&
                    launch.at("command") == "recovery-verify",
                "later failed-case actor is not a read-only verifier");
      require(launch.at("run_id") == root.filename().string() &&
                  launch.at("invocation") == directory.filename().string(),
              "failed-case actor identity or terminal fence differs");
      for (const auto key : {"id", "image_id"}) {
        const auto id = string(ended.at(key));
        require(!id.empty() && id == string(started.at(key)),
                "failed-case actor identity or terminal fence differs");
      }
      const auto restarts = integer(ended.at("restart_count"));
      const auto &state = ended.at("state");
      const auto started_at = string(state.at("StartedAt"));
      require(restarts >= 0 &&
                  restarts == integer(started.at("restart_count")) &&
                  !started_at.empty() &&
                  started_at == string(started.at("state").at("StartedAt")) &&
                  state.at("Running") == false && integer(state.at("Pid")) == 0,
              "failed-case actor identity or terminal fence differs");
      require_stopped_process(ended);
      require(ids.insert(string(ended.at("id"))).second,
              "original actor registry is incomplete or duplicated");
      clients.push_back({{"directory", relative},
                         {"launch", launch},
                         {"record",
                          {{"id", ended.at("id")},
                           {"image_id", ended.at("image_id")},
                           {"restart_count", restarts},
                           {"state", state}}}});
    }
  }
  require(!originals.empty() && found == originals,
          "original actor registry is incomplete or duplicated");
  return clients;
}
} // namespace

json failed_preservation(const fs::path &input, const json &request) {
  const auto root = fs::absolute(input).lexically_normal();
  const auto &plan = request.at("plan");
  const auto run = root.filename().string();
  const auto files = inventory(root, "preservation-receipts");
  const auto metadata = load(root / "case.json", root, files);
  const auto failure = load(root / "failure.json", root, files);
  const auto &kinds = request.at("kinds");
  require(files.at("case.json") == plan.at("case_sha256") &&
              metadata.at("run_id") == run &&
              metadata.at("project") == request.at("project") &&
              kinds.is_array() &&
              std::find(kinds.begin(), kinds.end(), metadata.at("kind")) !=
                  kinds.end() &&
              failure.at("passed") == false &&
              failure.at("native_storage_preserved") == true &&
              !fs::exists(root / "result.json"),
          "original failed identity, verdict or storage status changed");
  const auto source = pinned(root, plan.at("source_seal"), files);
  const auto original = pinned(root, plan.at("original_seal"), files);
  require(source.at("run_id") == run && original.at("run_id") == run &&
              source.at("case_sha256") == plan.at("case_sha256") &&
              source.at("files").is_object() && !source.at("files").empty() &&
              source.at("files") == metadata.at("source_sha256") &&
              original.at("files").is_object() && !original.at("files").empty(),
          "original source/artifact seal differs from failed case");
  const auto source_root = owned(
      root / relative_file(plan.at("source_seal").at("source_root")), root);
  for (const auto &[name, checksum] : source.at("files").items()) {
    const auto path = owned(source_root / relative_file(name), source_root);
    const auto key = path.lexically_relative(root).generic_string();
    require(files.contains(key) && files.at(key) == checksum,
            "preserved original source changed");
  }
  std::set<std::string> originals;
  for (const auto &[name, expected] : original.at("files").items()) {
    const auto path = owned(root / relative_file(name), root);
    const auto size = integer(expected.at("bytes"));
    require(files.contains(name) && files.at(name) == expected.at("sha256") &&
                size >= 0 &&
                fs::file_size(path) == static_cast<std::uint64_t>(size),
            "preserved original artifact changed");
    if (name.ends_with("/launch.json"))
      originals.insert(
          path.parent_path().lexically_relative(root).generic_string());
  }
  return {{"metadata", metadata},
          {"plan", plan},
          {"files", files},
          {"clients", stopped_clients(root, files, originals)},
          {"latest_operation_ns",
           latest_operation(root, files, integer(metadata.at("created_ns")))}};
}

namespace {
bool exact_json(const json &left, const json &right) {
  // The catalog uses full-width integer snapshot IDs. Comparing a fractional
  // JSON number with one of those IDs must never round the integer to double.
  return left.dump() == right.dump();
}

json parse_receipt(const std::string &body) {
  require(body.find('\0') == body.npos && !body.starts_with("\xef\xbb\xbf"),
          "invalid bytes in compound receipt JSON");
  return json::parse(body);
}

void check_receipt_fences(const json &clients, const json &saved) {
  static const std::regex container_id("[0-9a-f]{64}");
  std::set<std::string> listed;
  const auto &all = saved.at("all_container_ids");
  const auto &running = saved.at("running_run_ids");
  require(all.is_array() && running.is_array() && running.empty(),
          "invalid positive native runtime listing");
  for (const auto &value : all) {
    const auto id = string(value);
    require(std::regex_match(id, container_id) && listed.insert(id).second,
            "invalid or duplicate native container ID");
  }

  constexpr std::size_t actor_count = 17;
  const auto &fences = saved.at("fences");
  require(clients.is_array() && clients.size() == actor_count &&
              fences.is_array() && fences.size() == actor_count,
          "saved native fence set differs");
  std::map<std::string, const json *> expected;
  std::set<std::string> expected_ids;
  for (const auto &client : clients) {
    const auto &record = client.at("record");
    require_stopped_process(record);
    require(
        expected_ids.insert(string(record.at("id"))).second &&
            expected.emplace(string(client.at("directory")), &record).second,
        "duplicate original actor identity");
  }
  for (const auto &fence : fences) {
    const auto found = expected.find(string(fence.at("directory")));
    require(found != expected.end(), "saved native fence set differs");
    const auto &record = *found->second;
    const auto &native = fence.at("native");
    require(exact_json(fence.at("record"), record) &&
                (listed.contains(string(record.at("id")))
                     ? exact_json(native, record)
                     : native.is_null()),
            "saved fence does not prove the recorded process stopped/absent");
    expected.erase(found);
  }
}
} // namespace

json check_preservation_proof(const fs::path &case_path, const json &request) {
  const auto &pins = request.at("pins");
  require(request.at("witnesses").is_object() &&
              request.at("selected_artifacts").is_object(),
          "expected preservation artifact maps");
  const auto run = string(pins.at("run_id"));
  auto canonical = [](const json &value) {
    const fs::path path(string(value));
    require(path.is_absolute() && path == path.lexically_normal(),
            "preservation requires canonical absolute paths");
    return path;
  };
  const auto checkout = canonical(request.at("checkout"));
  const auto case_root = owned(case_path, checkout);
  const auto parent = owned(canonical(request.at("checkpoint")), checkout);
  const auto root = owned(canonical(request.at("readback")), parent);
  require(case_path.is_absolute() &&
              case_path == case_path.lexically_normal() &&
              case_root.filename() == run &&
              root.parent_path() == parent / "native-readback",
          "preservation case or readback identity differs");
  json checked = json::object(), external = json::object();
  auto key = [&](const fs::path &path) {
    return path.lexically_relative(checkout).generic_string();
  };
  auto remember = [&](const fs::path &path, const std::string &sha) {
    const auto name = key(path);
    require(!checked.contains(name) || checked.at(name) == sha,
            "preservation evidence changed between uses");
    checked[name] = sha;
  };
  auto read = [&](const fs::path &path, const fs::path &owner) {
    const auto body = bytes(path, owner);
    remember(path, hash(body));
    return parse_receipt(body);
  };
  auto add = [&](const fs::path &path, const fs::path &owner) {
    const auto sha = digest(path, owner);
    remember(path, sha);
    external[key(path)] = sha;
    return sha;
  };
  const auto invocation = read(root / "invocation.json", root);
  const auto proof = read(root / "result.json", root).at("verification");
  const auto directory = root / ("recovery-" + run) / "verifications" /
                         relative_file(proof.at("verification_id"));
  require(directory.parent_path() ==
              root / ("recovery-" + run) / "verifications",
          "invalid preservation verification directory");
  const auto proof_path = directory / "verified.json";
  const auto built = read(root / "built-source.json", root);
  const auto proof_bytes = bytes(proof_path, root);
  remember(proof_path, hash(proof_bytes));
  require(exact_json(parse_receipt(proof_bytes), proof),
          "saved restored proof differs from its pinned verification");
  require(checked.at(key(proof_path)) == pins.at("proof_sha256") &&
              invocation.at("case") ==
                  case_root.lexically_relative(checkout).generic_string() &&
              invocation.at("baseline_verification") ==
                  pins.at("baseline_id") &&
              invocation.at("baseline_sha256") == pins.at("baseline_sha256") &&
              exact_json(invocation.at("source_witnesses"),
                         request.at("witnesses")),
          "native readback is not the pinned source-history replay");
  check_cold_readback(checkout, {{"mode", "restored-proof"},
                                 {"proof", proof},
                                 {"baseline", request.at("baseline")},
                                 {"run_id", run},
                                 {"verification", proof.at("verification_id")},
                                 {"binary_sha", built.at("binary_sha256")}});
  const auto &body = proof.at("exports").at("duckdb").at("proof");
  require(proof.at("passed") == false && proof.at("qualified") == false &&
              proof.at("diagnostic") == true &&
              proof.at("actor_lifecycle_passed") == false &&
              proof.at("strict_mutation_history_passed") == true &&
              proof.at("reader_contract_passed") == true &&
              proof.at("snapshot").at("table_uuid") == pins.at("table_uuid") &&
              integer(proof.at("snapshot").at("snapshot_id")) ==
                  2119811354969392301LL &&
              integer(body.at("acknowledged_rows")) == 3390000 &&
              integer(body.at("rows_verified")) == 3390000 &&
              body.at("canonical_body_sha256") == pins.at("body_sha256"),
          "preservation must retain the original failed qualification and "
          "exact bodies");
  for (const auto &[name, expected] :
       request.at("selected_artifacts").items()) {
    const auto path = root / relative_file(name);
    require(add(path, root) == string(expected),
            "selected preservation artifact changed");
  }
  for (const auto &[name, expected] : request.at("witnesses").items()) {
    const auto path = root / ("recovery-" + run) / relative_file(name);
    require(add(path, root) == string(expected),
            "restored witness copy changed");
  }
  for (const auto name :
       {"invocation.json", "result.json", "archive-proof.json",
        "archive.sha256", "storage.tar.gz", "files.sha256", "metadata.txt",
        "restored-files.sha256", "restored-metadata.txt", "restore-volume.json",
        "storage-stopped.json", "clickhouse-stopped.json", "backup-final.json",
        "restore-final.json", "backup-console.log", "restore-console.log",
        "backup-resources.json", "restore-resources.json"}) {
    const auto sha = add(parent / name, parent);
    if (std::string_view(name) == "storage.tar.gz")
      require(sha == string(pins.at("archive_sha256")),
              "cold archive is not the pinned original native fixture");
  }
  const auto metrics_path = directory / "storage-metrics.json";
  const auto metrics = read(metrics_path, root);
  require(proof.at("storage_metrics").at("sha256") ==
              checked.at(key(metrics_path)),
          "native readback storage measurement changed");
  const auto versions_result = check_native_versions(
      root, {{"directory", directory.lexically_relative(root).generic_string()},
             {"proof", proof},
             {"storage", metrics},
             {"require_versions", true}});
  const auto versions = read(directory / "native-versions.json", root);
  require(versions.at("engine") == "v2.0.1" &&
              versions.at("lab_binary_sha256") == built.at("binary_sha256"),
          "native restored-reader binary/version differs");
  for (const auto &[name, expected] : versions_result.at("artifacts").items())
    require(add(root / relative_file(name), root) == string(expected),
            "native version evidence changed after validation");
  external[key(metrics_path)] = checked.at(key(metrics_path));
  for (const auto &[name, expected] : checked.items())
    require(digest(checkout / relative_file(name), checkout) ==
                string(expected),
            "preservation evidence changed during validation");
  return {{"checkpoint", parent.lexically_relative(checkout).generic_string()},
          {"checkpoint_id", parent.filename().string()},
          {"archive_sha256", pins.at("archive_sha256")},
          {"restore_volume", request.at("restored")},
          {"verification_id", proof.at("verification_id")},
          {"verification_sha256", pins.at("proof_sha256")},
          {"table_uuid", pins.at("table_uuid")},
          {"snapshot", proof.at("snapshot")},
          {"acknowledged_rows", body.at("acknowledged_rows")},
          {"body_sha256", pins.at("body_sha256")},
          {"external_artifacts", external}};
}

json check_compound_receipt(const fs::path &case_path, const json &request) {
  static const std::regex archive_uuid(
      "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}");
  const auto root = fs::absolute(case_path).lexically_normal();
  const auto &selected = request.at("invocation");
  const auto archive_id = string(selected.at("archive_id"));
  const auto run_id = root.filename().string();
  require(std::regex_match(archive_id, archive_uuid) &&
              selected.at("run_id") == run_id,
          "compound archive invocation identity differs");
  const auto directory = fs::path("compound-archives") / archive_id;
  const auto invocation_path = directory / "invocation.json";
  const auto receipt_path = directory / "receipt.json";
  const auto invocation_bytes = bytes(root / invocation_path, root);
  const auto receipt_bytes = bytes(root / receipt_path, root);
  require(exact_json(parse_receipt(invocation_bytes), selected),
          "compound archive invocation changed after selection");
  const auto receipt = parse_receipt(receipt_bytes);
  const auto &identity = request.at("identity");
  const auto &preservation = request.at("preservation");
  const auto &tables = request.at("native_tables");
  require(receipt.at("passed") == false &&
              receipt.at("status") == "failed-but-preserved" &&
              receipt.at("original_status") == "failed" &&
              receipt.at("data_preservation_passed") == true &&
              receipt.at("run_id") == run_id &&
              receipt.at("archive_id") == archive_id &&
              exact_json(receipt.at("invocation"), selected) &&
              exact_json(receipt.at("preservation"), preservation) &&
              exact_json(receipt.at("native_tables"), tables),
          "compound preservation is stale, changed or incomplete");
  for (const auto field :
       {"case_sha256", "source_seal_sha256", "original_seal_sha256",
        "artifacts", "artifacts_fingerprint", "failure_fingerprint",
        "preservation_fingerprint"})
    require(exact_json(receipt.at(field), identity.at(field)),
            "compound preservation artifacts or fingerprints differ");
  if (request.at("require_fresh").get<bool>())
    require(exact_json(receipt.at("fixture"), request.at("fixture")),
            "compound preservation fixture differs");

  const auto &heads = receipt.at("native_heads");
  require(heads.is_object() && tables.is_object() &&
              heads.size() == tables.size(),
          "compound preservation native head set differs");
  for (const auto &[id, table] : tables.items())
    require(heads.at(id).at("table_uuid") == table,
            "compound preservation native table differs");
  require(exact_json(heads.at(run_id), preservation.at("snapshot")),
          "compound preservation native snapshot differs");
  const auto &volume = receipt.at("volume");
  const auto &expected_volume = request.at("volume");
  for (const auto field : {"Name", "CreatedAt", "Mountpoint"}) {
    const auto observed = string(volume.at(field));
    require(!observed.empty() && observed == string(expected_volume.at(field)),
            "compound preservation volume identity differs");
  }

  const auto &fences = receipt.at("native_fences");
  check_receipt_fences(request.at("clients"), fences);
  const auto start = integer(selected.at("started_ns"));
  const auto observed = integer(fences.at("observed_ns"));
  const auto end = integer(receipt.at("completed_ns"));
  require(start > 0 && start <= observed && observed <= end,
          "native fences do not belong to this publication");
  return {{invocation_path.generic_string(), hash(invocation_bytes)},
          {receipt_path.generic_string(), hash(receipt_bytes)}};
}
} // namespace compound
