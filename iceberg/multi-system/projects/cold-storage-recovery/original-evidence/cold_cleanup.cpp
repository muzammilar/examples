#include "evidence.hpp"
#include "files.hpp"
#include <regex>

namespace compound {
namespace {
using namespace evidence_files;

bool same_container(const json &final, const json &other) {
  return final.at("id") == other.at("id") &&
         final.at("image_id") == other.at("image_id") &&
         integer(final.at("restart_count")) >= 0 &&
         integer(final.at("restart_count")) ==
             integer(other.at("restart_count"));
}

bool same_process(const json &final, const json &other) {
  return same_container(final, other) &&
         final.at("state").at("StartedAt") == other.at("state").at("StartedAt");
}

std::set<std::string> capability_set(const json &names) {
  require(names.is_null() || names.is_array(),
          "invalid native capability list");
  std::set<std::string> values;
  for (const auto &item : names) {
    auto value = string(item);
    if (value.starts_with("CAP_"))
      value.erase(0, 4);
    values.insert(std::move(value));
  }
  return values;
}

void limits(const json &host, const json &expected) {
  const auto memory = integer(expected.at("memory"));
  require(integer(host.at("NanoCpus")) == integer(expected.at("nanocpus")) &&
              integer(host.at("Memory")) == memory &&
              integer(host.at("MemorySwap")) == memory,
          "effective CPU/memory/swap caps differ from cleanup profile");
}

void runtime(const json &request, const json &final) {
  const auto &raw = request.at("runtime");
  const auto &state = raw.at("State");
  const auto &final_state = final.at("state");
  const json current{{"id", raw.at("Id")},
                     {"image_id", raw.at("Image")},
                     {"restart_count", raw.at("RestartCount")},
                     {"state", state}};
  require_stopped_process(current);
  const auto &config = raw.at("Config");
  const auto &labels = config.at("Labels");
  const auto &host = raw.at("HostConfig");
  require(host.at("Privileged") == false,
          "privileged cleanup containers are outside the isolation contract");
  require(
      same_process(final, current) &&
          integer(state.at("ExitCode")) ==
              integer(final_state.at("ExitCode")) &&
          state.at("OOMKilled").is_boolean() &&
          state.at("OOMKilled") == final_state.at("OOMKilled") &&
          state.value("Error", json()) == final_state.value("Error", json()) &&
          state.at("FinishedAt") == final_state.at("FinishedAt") &&
          raw.at("Name") == "/" + string(request.at("name")) &&
          labels.at(string(request.at("label"))) == request.at("label_value"),
      "current container differs from fenced recorded identity");
  auto observed_mounts = request.at("mounts");
  auto expected_mounts = request.at("expected_mounts");
  for (const auto *mounts : {&observed_mounts, &expected_mounts}) {
    require(mounts->is_array(), "invalid native mount list");
    for (const auto &mount : *mounts)
      require(mount.is_array() && mount.size() == 4 &&
                  (mount[0] == "bind" || mount[0] == "volume") &&
                  mount[1].is_string() && mount[2].is_string() &&
                  mount[3].is_boolean(),
              "invalid native mount");
  }
  std::sort(observed_mounts.begin(), observed_mounts.end());
  std::sort(expected_mounts.begin(), expected_mounts.end());
  require(observed_mounts == expected_mounts,
          "container mounts differ from the exact owned mounts");

  limits(host, request.at("limits"));
  const auto &mode = request.at("mode");
  if (mode == "readback") {
    const auto name = string(request.at("network"));
    const auto &networks = raw.at("NetworkSettings").at("Networks");
    require(labels.at("com.docker.compose.service") == request.at("role") &&
                request.at("owned_working_dir") == true &&
                host.at("NetworkMode") == name && networks.is_object() &&
                networks.size() == 1 && networks.contains(name),
            "Compose working directory/service/network differs");
    return;
  }
  require(mode == "checkpoint", "unknown cleanup mode");
  const auto security = host.value("SecurityOpt", json());
  require(host.at("NetworkMode") == "none" &&
              host.at("ReadonlyRootfs") == true && config.at("User") == "0:0" &&
              capability_set(host.value("CapDrop", json())) ==
                  std::set<std::string>{"ALL"} &&
              capability_set(host.value("CapAdd", json())) ==
                  capability_set(request.at("capabilities")) &&
              security.is_array() &&
              std::ranges::find(security, "no-new-privileges:true") !=
                  security.end(),
          "utility isolation/capabilities differ");
}

// Keep the digest of the same bytes consumed when deriving the removal plan.
struct PlanEvidence {
  const fs::path &root;
  json artifacts = json::object();

  bool has(const fs::path &relative) const {
    return fs::exists(fs::symlink_status(owned(root / relative, root)));
  }

  json read(const fs::path &relative) {
    const auto body = bytes(root / relative, root);
    require(body.find('\0') == body.npos, "NUL in cleanup JSON evidence");
    artifacts[relative.generic_string()] = hash(body);
    return json::parse(body);
  }

  std::string file(const fs::path &relative) {
    auto sha = digest(root / relative, root);
    artifacts[relative.generic_string()] = sha;
    return sha;
  }
};

std::string uuid_hex(const std::string &value) {
  static const std::regex pattern(
      "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}");
  require(std::regex_match(value, pattern),
          "explicit lowercase version-4 UUID required");
  auto hex = value;
  std::erase(hex, '-');
  return hex;
}

std::string pinned_digest(const json &value) {
  const auto reference = string(value);
  auto digest = std::string_view(reference);
  if (const auto at = digest.find('@'); at != digest.npos) {
    const auto name = digest.substr(0, at);
    require(!name.empty() &&
                std::ranges::all_of(
                    name, [](unsigned char c) { return c >= 33 && c <= 126; }),
            "rendered restore image is not digest-pinned");
    digest.remove_prefix(at + 1);
  }
  require(digest.size() == 71 && digest.starts_with("sha256:") &&
              digest.substr(7).find_first_not_of("0123456789abcdef") ==
                  digest.npos,
          "rendered restore image is not digest-pinned");
  return std::string(digest);
}

std::array<std::string, 3> volume_key(const json &volume) {
  const std::array key{string(volume.at("Name")),
                       string(volume.at("CreatedAt")),
                       string(volume.at("Mountpoint"))};
  require(std::ranges::none_of(key, [](const auto &s) { return s.empty(); }),
          "incomplete volume identity");
  return key;
}

void readback_exports(PlanEvidence &evidence, const json &proof) {
  const auto run = string(proof.at("run_id"));
  const auto verification = string(proof.at("verification_id"));
  uuid_hex(run);
  uuid_hex(verification);
  const fs::path directory =
      fs::path("recovery-" + run) / "verifications" / verification;
  require(evidence.read(directory / "verified.json").dump() == proof.dump(),
          "saved native verification differs from result");
  for (const std::string engine : {"duckdb", "clickhouse"}) {
    const auto name = engine + "-rows.csv";
    const auto &exported = proof.at("exports").at(engine);
    require(exported.at("csv_file") == name &&
                exported.at("csv_sha256") == evidence.file(directory / name),
            "restored complete-body artifact differs");
  }
  for (const auto &entry : fs::directory_iterator(evidence.root / directory)) {
    const auto name = entry.path().filename();
    if (name.string().ends_with("-rows.csv") &&
        !evidence.artifacts.contains((directory / name).generic_string()))
      evidence.file(directory / name);
  }
}

json plan_readback(PlanEvidence &evidence, const fs::path &checkout,
                   const fs::path &results, const std::string &hex,
                   const json &invocation, const json &result,
                   const json &request) {
  const auto &path = evidence.root;
  const auto &checkpoint = request.at("checkpoint");
  const auto &restored = request.at("restored");
  const auto parent = path.parent_path().parent_path();
  const auto project = "iceberg-cold-readback-" + hex;
  const fs::path registered(string(invocation.at("checkpoint")));
  require(std::ranges::none_of(registered,
                               [](const auto &part) { return part == ".."; }),
          "checkpoint reference contains a parent component");
  require(path.parent_path().filename() == "native-readback" &&
              invocation.value("project", json()) == project &&
              owned(checkout / registered, results) == parent &&
              volume_key(invocation.at("restore_volume")) ==
                  volume_key(restored) &&
              result.at("passed") == true &&
              result.at("native_restore_verified") == true &&
              !truth(result.value("error", json())) &&
              !truth(result.value("cleanup_errors", json())),
          "passed, owned native restore proof is required");
  const auto &proof = result.at("verification");
  require(proof.at("integrity_passed") == true &&
              proof.at("diagnostic").is_boolean(),
          "restore integrity did not pass");
  readback_exports(evidence, proof);
  evidence.read("resource-summary.json");
  evidence.file("resources.jsonl");
  evidence.read("built-source.json");
  evidence.file("verifier-console.log");
  const auto compose = evidence.read("compose.json");
  const auto planned = evidence.read("planned-verifier.json");
  const auto verifier_image = string(planned.at("image"));
  const auto verifier = project + "-verifier";
  require(compose.at("name") == project &&
              planned == json{{"name", verifier},
                              {"project", project},
                              {"role", "verifier"},
                              {"image", verifier_image}} &&
              pinned_digest(verifier_image) == verifier_image,
          "verifier ownership/image is not recorded exactly");
  const auto &services = checkpoint.at("services");
  const auto storage_image = string(
      invocation.value("storage_image", services.at("storage").at("image_id")));
  const auto clickhouse_image =
      string(services.at("clickhouse").at("image_id"));
  if (!invocation.value("storage_image_intent", json()).is_null())
    evidence.read("storage-image-transition.json");
  const auto &rendered = compose.at("services");
  require(pinned_digest(rendered.at("storage").at("image")) == storage_image &&
              pinned_digest(rendered.at("clickhouse").at("image")) ==
                  clickhouse_image,
          "rendered service images differ from checkpoint");
  const auto query = project + "_query";
  const auto &source = checkpoint.at("source_volume");
  const auto source_name = string(source.at("Name"));
  const auto restored_name = volume_key(restored)[0];
  require(!source_name.empty() && source_name != restored_name &&
              query != source_name && query != restored_name,
          "temporary volume overlaps retained database storage");
  const json images{{"verifier", verifier_image},
                    {"clickhouse", clickhouse_image},
                    {"storage", storage_image}};
  const json mounts{
      {"verifier", json::array({{"bind", path.string(), "/results", true}})},
      {"clickhouse",
       json::array({{"volume", query, "/var/lib/clickhouse", true},
                    {"bind", (checkout / "config/clickhouse.xml").string(),
                     "/etc/clickhouse-server/config.d/lab.xml", false}})},
      {"storage", json::array({{"volume", restored_name, "/data", true}})}};
  json specs = json::array();
  for (const std::string role : {"verifier", "clickhouse", "storage"}) {
    const auto final = evidence.read(
        role + (role == "verifier" ? "-final.json" : "-stopped.json"));
    const auto earlier = evidence.read(
        role + (role == "verifier" ? "-ended.json" : "-started.json"));
    const int exit =
        role == "verifier" && proof.at("diagnostic") == true ? 1 : 0;
    require_cold_cleanup({{"kind", "readback"},
                          {"final", final},
                          {"earlier", earlier},
                          {"image", images.at(role)},
                          {"exit", exit}});
    specs.push_back(
        {{"role", role},
         {"final", final},
         {"name", role == "verifier" ? verifier : project + "-" + role + "-1"},
         {"mounts", mounts.at(role)}});
  }
  return {
      {"mode", "readback"},
      {"label", "com.docker.compose.project"},
      {"value", project},
      {"specs", std::move(specs)},
      {"query", query},
      {"network", project + "_default"},
      {"retained", {source_name, restored_name}},
      {"retained_expected", {{source_name, source}, {restored_name, restored}}},
      {"invocation", invocation},
      {"storage_image", storage_image}};
}

json plan_checkpoint(PlanEvidence &evidence, const fs::path &results,
                     const std::string &run, const std::string &hex,
                     const json &invocation, const json &result) {
  const auto &path = evidence.root;
  const auto project = "iceberg-cold-" + hex;
  require(path.parent_path() == results / "cold-storage" &&
              invocation.at("run_id") == run && result.at("run_id") == run &&
              invocation.at("restore_volume") == project,
          "checkpoint identity differs");
  const auto &source = invocation.at("source_volume");
  const auto source_name = string(source.at("Name"));
  require(!source_name.empty() && source_name != project,
          "checkpoint restore overlaps source volume");
  json specs = json::array();
  for (const std::string role : {"backup", "restore"}) {
    const auto created_name = role + "-created.json";
    const auto final_name = role + "-final.json";
    if (!evidence.has(created_name)) {
      require(!evidence.has(final_name),
              "final utility has no creation record");
      continue;
    }
    const auto created = evidence.read(created_name);
    const auto final = evidence.read(final_name);
    evidence.file(role + "-console.log");
    evidence.read(role + "-resources.json");
    require_cold_cleanup({{"kind", "utility"},
                          {"final", final},
                          {"earlier", created},
                          {"image", invocation.at("utility_image")}});
    const auto backup = role == "backup";
    const bool legacy =
        run == "710e92e7-1532-4081-b1fa-d1024e8d0a90" && backup &&
        result.at("passed") == false &&
        integer(final.at("state").at("ExitCode")) == 123 &&
        invocation.at("source_sha256").at("cold_storage.py") ==
            "7c88893da5b48558e32ef23f0d9997bbf7cbf1f357cb91228fc1ee41dd1f83b7";
    specs.push_back({{"role", role},
                     {"final", final},
                     {"name", project + "-" + role},
                     {"mounts",
                      {{"bind", path.string(), "/backup", true},
                       {"volume", backup ? source_name : project,
                        backup ? "/source" : "/restore", !backup}}},
                     {"legacy", legacy}});
  }
  require(!specs.empty(), "no recorded utilities to clean");
  json retained_expected{{source_name, source}};
  if (evidence.has("restore-volume.json")) {
    const auto restored = evidence.read("restore-volume.json");
    require(restored.at("Name") == project,
            "checkpoint restore volume name differs");
    retained_expected[project] = restored;
  }
  return {{"mode", "checkpoint"},
          {"label", "org.examples.cold-storage"},
          {"value", run},
          {"specs", std::move(specs)},
          {"query", nullptr},
          {"network", nullptr},
          {"retained", {source_name, project}},
          {"retained_expected", std::move(retained_expected)}};
}
} // namespace

std::string_view cold_cleanup_source_sha256() { return EVIDENCE_SOURCE_SHA256; }

nlohmann::json plan_cold_cleanup(const std::filesystem::path &case_path,
                                 const nlohmann::json &request) {
  const fs::path checkout(string(request.at("checkout")));
  const fs::path results = owned(string(request.at("results")), checkout);
  const fs::path path = owned(case_path, results);
  require(fs::is_directory(path), "missing cleanup evidence directory");
  const auto run = path.filename().string();
  const auto hex = uuid_hex(run);
  PlanEvidence evidence{path};
  const auto invocation = evidence.read("invocation.json");
  const auto result = evidence.read("result.json");
  const auto mode = string(request.at("mode"));
  require(mode == "checkpoint" || mode == "readback",
          "unknown cleanup plan mode");
  auto plan =
      mode == "readback"
          ? plan_readback(evidence, checkout, results, hex, invocation, result,
                          request)
          : plan_checkpoint(evidence, results, run, hex, invocation, result);
  std::set<std::string> identities;
  for (const auto &spec : plan.at("specs"))
    require(identities.insert(string(spec.at("final").at("id"))).second,
            "duplicate recorded container identity");
  plan["artifacts"] = std::move(evidence.artifacts);
  return plan;
}

void require_cold_cleanup(const nlohmann::json &request) {
  const auto &kind = request.at("kind");
  const auto &final = request.at("final");
  require_stopped_process(final);
  if (kind == "runtime") {
    runtime(request, final);
    return;
  }
  require(final.at("image_id") == request.at("image"),
          "stopped cleanup image differs");
  if (kind == "utility") {
    require(same_container(final, request.at("earlier")),
            "utility creation/final image identity differs");
    return;
  }
  require(kind == "readback", "unknown cleanup evidence kind");
  const auto &state = final.at("state");
  require(same_process(final, request.at("earlier")) &&
              integer(state.at("ExitCode")) == integer(request.at("exit")) &&
              state.at("OOMKilled") == false &&
              !truth(state.value("Error", json())),
          "stopped readback identity/verdict differs");
}
} // namespace compound
