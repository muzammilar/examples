#include "evidence.hpp"
#include "files.hpp"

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
} // namespace

std::string_view cold_cleanup_source_sha256() { return EVIDENCE_SOURCE_SHA256; }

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
