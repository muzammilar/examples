#include "history.hpp"
#include <stdexcept>

namespace ducklab {
std::string_view runtime_source_sha256() noexcept {
  return DUCKLAB_SOURCE_DIGEST;
}
namespace {
std::string text(const json &object, const char *name) {
  const auto value = object.at(name).get<std::string>();
  if (value.empty() || value.find('\0') != value.npos)
    throw std::runtime_error("missing runtime identity: " + std::string(name));
  return value;
}
const json &selected_compose(const json &request, const std::string &project) {
  const auto &compose = request.at("compose");
  if (compose.at("name") != project)
    throw std::runtime_error("expected this example's Compose project");
  return compose;
}
json selected_profiles(const json &request) {
  const auto &compose = selected_compose(request, text(request, "project"));
  const json legacy = {"python3", "/opt/lab/boot.py"};
  const json native = {"/opt/lab/ducklab-vm-boot", "--run"};
  json expected = json::object();
  for (const auto *role : {"primary", "standby"}) {
    const auto &service = compose.at("services").at(role);
    auto entrypoint = service.value("entrypoint", json());
    if (entrypoint.is_null()) {
      const auto target = service.at("build").value("target", json());
      if (target.is_null() || target == "" || target == "default" ||
          target == "python-runtime")
        entrypoint = legacy;
      else if (target == "native-runtime")
        entrypoint = native;
    }
    if (entrypoint != legacy && entrypoint != native)
      throw std::runtime_error("unrecognized VM boot entrypoint for " +
                               std::string(role));
    expected[role] = entrypoint;
  }
  if (expected.at("primary") != expected.at("standby"))
    throw std::runtime_error(
        "both guests must use the same selected boot profile");
  return expected;
}
void check_cleanup_compose(const json &request) {
  const auto project = text(request, "project");
  const auto &compose = selected_compose(request, project);
  const auto &volumes = compose.at("volumes");
  if (!volumes.is_object() || volumes.size() != 2)
    throw std::runtime_error("expected only the two fixture volumes");
  for (const auto *role : {"primary", "standby"}) {
    const auto &volume = volumes.at(role);
    if (volume.at("name") != project + "_" + role ||
        volume.value("external", json(false)) != false)
      throw std::runtime_error("unowned Compose fixture volume: " +
                               std::string(role));
    const auto &mounts = compose.at("services").at(role).at("volumes");
    if (!mounts.is_array())
      throw std::runtime_error("expected guest volume mount array");
    std::size_t state_mounts = 0;
    for (const auto &mount : mounts) {
      if (mount.at("target") != "/state")
        continue;
      ++state_mounts;
      if (mount.at("type") != "volume" || mount.at("source") != role)
        throw std::runtime_error("unowned guest state mount: " +
                                 std::string(role));
    }
    if (state_mounts != 1)
      throw std::runtime_error("expected one guest state mount: " +
                               std::string(role));
  }
  const auto &networks = compose.at("networks");
  if (!networks.is_object() || networks.size() != 1 ||
      networks.at("default").at("name") != project + "_default" ||
      networks.at("default").value("external", json(false)) != false)
    throw std::runtime_error("unowned Compose fixture network");
}
} // namespace
json runtime_admission(const json &request) {
  const auto mode = text(request, "mode");
  if (mode == "boot-profile") {
    const auto expected = selected_profiles(request);
    const auto &containers = request.at("containers");
    if (!containers.is_array())
      throw std::runtime_error("expected boot owner array");
    for (const auto &container : containers) {
      const auto &config = container.at("Config");
      const auto role = text(config.at("Labels"), "com.docker.compose.service");
      if (!expected.contains(role) ||
          config.value("Entrypoint", json()) != expected.at(role))
        throw std::runtime_error(
            "existing guest belongs to a different boot profile. "
            "Preserve its disks and use an explicit handoff.");
    }
    return nullptr;
  }
  if (mode == "cleanup-compose") {
    check_cleanup_compose(request);
    return nullptr;
  }
  if (mode == "owned-container") {
    const auto &container = request.at("container");
    const auto &labels = container.at("Config").at("Labels");
    const fs::path directory =
        text(labels, "com.docker.compose.project.working_dir");
    const auto resolved = fs::weakly_canonical(
        directory.is_absolute() ? directory
                                : fs::path(text(request, "cwd")) / directory);
    if (labels.value("com.docker.compose.project", json()) !=
            text(request, "project") ||
        resolved != fs::path(text(request, "root")))
      throw std::runtime_error("container does not belong to this example");
    return container;
  }
  if (mode == "volumes") {
    const auto &volumes = request.at("volumes");
    if (!volumes.is_array())
      throw std::runtime_error("expected volume inspection array");
    json identity = json::object();
    const auto project = text(request, "project");
    for (const auto &value : volumes) {
      const auto &labels = value.at("Labels");
      const auto role = text(labels, "com.docker.compose.volume");
      if (labels.value("com.docker.compose.project", json()) != project ||
          (role != "primary" && role != "standby"))
        throw std::runtime_error("unowned native fixture volume");
      if (identity.contains(role))
        throw std::runtime_error("duplicate native fixture volume");
      if (text(value, "Name") != project + "_" + role)
        throw std::runtime_error(
            "native fixture volume name differs from role");
      identity[role] = {{"Name", text(value, "Name")},
                        {"CreatedAt", text(value, "CreatedAt")},
                        {"Mountpoint", text(value, "Mountpoint")}};
    }
    if (identity.size() != 2)
      throw std::runtime_error("complete native fixture identity required");
    return identity;
  }
  if (mode == "launch") {
    const auto &ids = request.at("ids");
    if (!ids.is_array())
      throw std::runtime_error("expected launch lookup array");
    if (ids.empty())
      return nullptr;
    if (ids.size() != 1)
      throw std::runtime_error("archive controller lookup is ambiguous");
    const auto &container = request.at("container");
    if (text(container, "Id") != ids.at(0).get<std::string>() ||
        text(container, "Name") != "/" + text(request, "name") ||
        container.at("Config").at("Labels").value(
            "com.docker.compose.service", json()) != text(request, "service") ||
        (!request.at("image").is_null() &&
         text(container, "Image") != text(request, "image")))
      throw std::runtime_error(
          "archive controller differs from the registered launch");
    return container;
  }
  throw std::runtime_error("unknown runtime admission operation");
}
} // namespace ducklab
