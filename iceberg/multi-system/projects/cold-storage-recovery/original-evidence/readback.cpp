#include "evidence.hpp"
#include "files.hpp"
#include <regex>
#include <vector>

namespace compound {
std::string_view readback_source_sha256() { return EVIDENCE_SOURCE_SHA256; }

namespace {
using namespace evidence_files;

bool exact(const json &left, const json &right) {
  return left.dump() == right.dump();
}

std::string uuid_hex(const std::string &value) {
  static const std::regex uuid(
      "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}");
  require(std::regex_match(value, uuid),
          "explicit lowercase version-4 UUID required");
  auto hex = value;
  std::erase(hex, '-');
  return hex;
}

json parse(std::string_view body) {
  require(body.find('\0') == body.npos, "NUL in readback evidence");
  using Event = json::parse_event_t;
  std::vector<std::set<std::string>> keys;
  return json::parse(body, [&](int depth, Event event, json &value) {
    require(depth <= 32, "readback evidence nesting exceeds the limit");
    if (event == Event::object_start)
      keys.emplace_back();
    else if (event == Event::key)
      require(keys.back().insert(string(value)).second,
              "duplicate readback evidence key");
    else if (event == Event::object_end)
      keys.pop_back();
    return true;
  });
}

std::array<std::string, 3> volume(const json &entry) {
  std::array<std::string, 3> fields{string(entry.at("Name")),
                                    string(entry.at("CreatedAt")),
                                    string(entry.at("Mountpoint"))};
  require(std::ranges::none_of(fields,
                               [](const auto &part) { return part.empty(); }),
          "incomplete checkpoint volume identity");
  return fields;
}

json checkpoint(const fs::path &path, const std::string &label) {
  const auto id = path.filename().string();
  const auto name = "iceberg-cold-" + uuid_hex(id);
  const auto result = parse(bytes(path / "result.json", path));
  const auto invocation = parse(bytes(path / "invocation.json", path));
  const auto restored = parse(bytes(path / "restore-volume.json", path));
  const auto archive = parse(bytes(path / "archive-proof.json", path));
  require(result.at("passed") == true && result.at("run_id") == id &&
              invocation.at("run_id") == id &&
              result.at("restore_volume") == name &&
              invocation.at("restore_volume") == name &&
              restored.at("Name") == name &&
              restored.at("Labels").at(label) == id &&
              invocation.at("source_volume").at("Name") != name,
          "checkpoint identity, archive or filesystem restore differs");
  const auto tar = owned(path / "storage.tar.gz", path);
  require(archive.at("sha256") == digest(tar, path) &&
              integer(archive.at("bytes")) >= 0 &&
              static_cast<std::uint64_t>(integer(archive.at("bytes"))) ==
                  fs::file_size(tar),
          "checkpoint identity, archive or filesystem restore differs");
  for (const auto &[file, field] :
       {std::pair{"files.sha256", "files_manifest_sha256"},
        std::pair{"metadata.txt", "metadata_manifest_sha256"}}) {
    const auto original = digest(path / file, path);
    require(archive.at(field) == original &&
                digest(path / (std::string("restored-") + file), path) ==
                    original,
            "checkpoint identity, archive or filesystem restore differs");
  }
  return {{"invocation", invocation}, {"restored", restored}};
}

json baseline(const fs::path &path, const json &request) {
  require(volume(request.at("registered_volume")) ==
              volume(request.at("source_volume")),
          "witness is not registered on the checkpoint source volume");
  const auto verification = string(request.at("verification"));
  uuid_hex(verification);
  const auto identifier = path.filename().string();
  const auto workload = owned(path / ("recovery-" + identifier), path);
  const auto directory = owned(workload / "verifications" / verification, path);
  const auto path_to_proof = directory / "verified.json";
  const auto proof = parse(bytes(path_to_proof, path));
  const auto config_text = bytes(workload / "config.json", path);
  const auto config = parse(config_text);
  const auto &diagnostic = proof.at("diagnostic");
  const auto &qualified = proof.at("qualified");
  require(
      proof.at("run_id") == identifier && config.at("run_id") == identifier &&
          proof.at("verification_id") == verification &&
          proof.at("config_sha256") == hash(config_text) &&
          proof.at("integrity_passed") == true && diagnostic.is_boolean() &&
          qualified == !diagnostic.get<bool>() &&
          proof.at("passed") == qualified &&
          exact(proof.at("exports").at("duckdb").at("proof"),
                proof.at("exports").at("clickhouse").at("proof")),
      "baseline must prove complete integrity with honest diagnostic status");
  auto files = json::object();
  auto history = json::object();
  for (const auto &entry : fs::directory_iterator(workload)) {
    const auto name = entry.path().filename().string();
    if (name.ends_with(".jsonl")) {
      auto checksum = digest(entry.path(), path);
      files[name] = checksum;
      history[name] = std::move(checksum);
    } else if (entry.is_regular_file() &&
               (name.ends_with(".json") || name == "STOP" || name == "PHASE")) {
      files[name] = digest(entry.path(), path);
    }
  }
  for (const auto *name : {"config.json", "seed-complete.json"})
    history[name] = files.at(name);
  require(proof.at("history_sha256") == history,
          "external acknowledged history differs from baseline");
  for (const auto *engine : {"duckdb", "clickhouse"}) {
    const auto &entry = proof.at("exports").at(engine);
    const auto filename = std::string(engine) + "-rows.csv";
    require(entry.at("csv_file") == filename &&
                entry.at("csv_sha256") == digest(directory / filename, path),
            "baseline complete-body export changed");
  }
  return {{"workload", workload.string()},
          {"proof_path", path_to_proof.string()},
          {"proof", proof},
          {"files", files}};
}

void restored_proof(const json &request) {
  const auto &proof = request.at("proof");
  const auto &baseline = request.at("baseline");
  bool matched = proof.at("run_id") == request.at("run_id") &&
                 proof.at("verification_id") == request.at("verification") &&
                 proof.at("integrity_passed") == true;
  for (const auto *key : {"config_sha256", "history_sha256", "qualified",
                          "diagnostic", "passed", "snapshot"})
    matched &= exact(proof.at(key), baseline.at(key));
  for (const auto *engine : {"duckdb", "clickhouse"})
    matched &= exact(proof.at("exports").at(engine).at("proof"),
                     baseline.at("exports").at(engine).at("proof"));
  require(matched, "restored bodies, snapshot, witnesses or verdict differ");
  const auto binary = string(request.at("binary_sha"));
  require(binary.size() == 64 &&
              binary.find_first_not_of("0123456789abcdef") == binary.npos,
          "missing built workload identity");
}

void restored_volume(const json &request) {
  const auto &actual = request.at("actual");
  const auto &expected = request.at("expected");
  require(volume(actual) == volume(expected) &&
              actual.value("Labels", json(nullptr)) ==
                  expected.value("Labels", json(nullptr)) &&
              actual.value("Driver", json(nullptr)) == "local" &&
              !truth(actual.value("Options", json(nullptr))),
          "restore volume identity or local ownership differs");
}

bool lower_hex(std::string_view value, std::size_t length) {
  return value.size() == length &&
         value.find_first_not_of("0123456789abcdef") == value.npos;
}

std::string restore_project(const json &request) {
  const auto project = string(request.at("project"));
  constexpr std::string_view prefix = "iceberg-cold-readback-";
  require(project.starts_with(prefix) &&
              lower_hex(std::string_view(project).substr(prefix.size()), 32),
          "unexpected cold readback project");
  return project;
}

void restore_container(const fs::path &root, const json &request) {
  const auto id = string(request.at("id"));
  const auto role = string(request.at("role"));
  require(role == "storage" || role == "clickhouse" || role == "verifier",
          "unexpected cold readback role");
  require(lower_hex(id, 64) && request.at("inspected_id") == id,
          "sealed restore container identity changed");
  const auto &labels = request.at("labels");
  require(labels.at("com.docker.compose.project") == restore_project(request) &&
              labels.at("com.docker.compose.service") == role &&
              labels.at("com.docker.compose.project.working_dir") ==
                  root.string(),
          "foreign or unproven restore container");
}

bool restore_running(const json &state) {
  const auto running = state.at("Running").get<bool>();
  const auto pid = integer(state.at("Pid"));
  const auto status = string(state.at("Status"));
  const auto start = string(state.at("StartedAt"));
  require(state.at("Restarting") == false && state.at("Paused") == false &&
              state.at("Dead") == false && !start.empty() &&
              (running
                   ? pid > 0 && status == "running"
                   : pid == 0 && (status == "exited" || status == "created")),
          "restore container fencing is unknown");
  require(status == "created" || start != "0001-01-01T00:00:00Z",
          "restore process has no start timestamp");
  return running;
}

std::string restore_network_id(const json &links) {
  require(links.is_object() && links.size() == 1,
          "restore requires exactly one private network");
  const auto id = string(links.begin()->at("NetworkID"));
  require(lower_hex(id, 64), "require exact restore network ID");
  return id;
}

void restore_network(const json &request) {
  const auto &network = request.at("network");
  const auto project = restore_project(request);
  require(lower_hex(string(request.at("id")), 64) &&
              network.at("Id") == request.at("id") &&
              network.at("Internal") == true &&
              network.at("Labels").at("com.docker.compose.project") == project,
          "restore network is not isolated and owned");
}

json storage_selection(const fs::path &path, const json &request) {
  const auto baseline = string(
      request.at("invocation").at("services").at("storage").at("image_id"));
  const auto &image = request.at("image");
  const auto &transition = request.at("transition");
  const auto marker = owned(path / "storage-image-transition.json", path);
  if (!fs::exists(marker)) {
    require(image.is_null() && transition.is_null(),
            "storage upgrade has no registered transition");
    return {{"image", baseline}, {"intent", nullptr}};
  }
  const auto raw = bytes(marker, path);
  const auto intent = parse(raw);
  constexpr auto mismatch = "restore is reserved for 4.54; refuse implicit "
                            "downgrade or unknown transition";
  require(intent.at("checkpoint_id") == path.filename().string() &&
              request.at("source_image") == baseline &&
              volume(intent.at("restore_volume")) ==
                  volume(request.at("restored")) &&
              intent.at("source_image") == baseline &&
              intent.at("target_image") == request.at("target_image") &&
              intent.at("target_version") == "4.54" &&
              image == intent.at("target_image"),
          mismatch);
  const auto transition_id = string(intent.at("transition_id"));
  uuid_hex(transition_id);
  require(transition == transition_id, mismatch);
  return {{"image", image},
          {"intent",
           {{"file", marker.filename().string()},
            {"sha256", hash(raw)},
            {"transition_id", transition_id}}}};
}
} // namespace

nlohmann::json check_cold_readback(const std::filesystem::path &input,
                                   const nlohmann::json &request) {
  const auto operation = request.at("mode");
  if (operation == "restored-proof") {
    restored_proof(request);
    return true;
  }
  if (operation == "restored-volume") {
    restored_volume(request);
    return true;
  }
  if (operation == "restore-network-id")
    return restore_network_id(request.at("links"));
  if (operation == "restore-network") {
    restore_network(request);
    return true;
  }
  if (operation == "restore-state") {
    const auto &state = request.at("state");
    const auto running = restore_running(state);
    const auto restarts = integer(request.at("restarts"));
    require(restarts >= 0, "invalid restore restart count");
    if (request.contains("previous_start"))
      require(!running &&
                  state.at("StartedAt") == request.at("previous_start") &&
                  restarts == integer(request.at("previous_restarts")),
              "restore process changed before fencing completed");
    return running;
  }
  if (operation == "restore-verifier-exit") {
    const auto &state = request.at("state");
    require(!restore_running(state) && state.at("Status") == "exited" &&
                state.at("OOMKilled") == false &&
                string(state.at("Error")).empty() &&
                integer(state.at("ExitCode")) ==
                    (request.at("diagnostic").get<bool>() ? 1 : 0),
            "native verifier did not complete with its declared outcome");
    return true;
  }
  const auto path = evidence_files::owned(input, input);
  if (operation == "restore-container") {
    restore_container(path, request);
    return true;
  }
  if (operation == "checkpoint")
    return checkpoint(path, evidence_files::string(request.at("label")));
  if (operation == "baseline")
    return baseline(path, request);
  if (operation == "storage-selection")
    return storage_selection(path, request);
  throw std::runtime_error("unknown cold readback evidence mode");
}
} // namespace compound
