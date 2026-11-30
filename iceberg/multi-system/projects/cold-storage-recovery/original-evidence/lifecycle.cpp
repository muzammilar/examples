#include "evidence.hpp"
#include "files.hpp"
#include <array>
#include <map>

namespace compound {
std::string_view lifecycle_source_sha256() { return EVIDENCE_SOURCE_SHA256; }

namespace {
using namespace evidence_files;
using Volume = std::array<std::string, 3>;
constexpr const char *resources[] = {"containers", "volumes", "networks"};
constexpr const char *project_label = "com.docker.compose.project";
constexpr const char *role_label = "com.docker.compose.service";

bool docker_id(std::string_view id) {
  return id.size() == 64 && id.find_first_not_of("0123456789abcdef") == id.npos;
}

const json &list(const json &value, const char *name) {
  const auto &rows = value.at(name);
  require(rows.is_array(), "expected a complete lifecycle inventory array");
  return rows;
}

std::string role(const json &container) {
  return string(container.at("Config").at("Labels").at(role_label));
}

Volume volume(const json &value) {
  Volume result{string(value.at("Name")), string(value.at("CreatedAt")),
                string(value.at("Mountpoint"))};
  require(std::ranges::none_of(result,
                               [](const auto &part) { return part.empty(); }),
          "incomplete volume identity");
  return result;
}

std::set<std::string> names(const json &values) {
  require(values.is_array(), "invalid lifecycle identity list");
  std::set<std::string> result;
  for (const auto &value : values) {
    auto name = string(value);
    require(!name.empty() && result.insert(std::move(name)).second,
            "missing or duplicate lifecycle identity");
  }
  return result;
}

void check_inventory(const fs::path &root, const json &request) {
  const auto project = string(request.at("project"));
  require(project == "iceberg-multi-system" ||
              project == "iceberg-multi-system-current" ||
              project == "iceberg-multi-system-current-http",
          "foreign Iceberg lifecycle project");
  const auto services = names(request.at("services"));
  const auto &inventory = request.at("inventory");
  const auto &listed = request.at("listed");
  for (const auto *kind : resources) {
    const bool container = std::string_view(kind) == "containers";
    const bool named_volume = std::string_view(kind) == "volumes";
    std::set<std::string> inspected;
    for (const auto &entry : list(inventory, kind)) {
      const auto &labels =
          container ? entry.at("Config").at("Labels") : entry.at("Labels");
      const auto id = string(entry.at(named_volume ? "Name" : "Id"));
      require(named_volume || docker_id(id),
              "expected a full native lifecycle ID");
      require(!id.empty() && inspected.insert(id).second,
              "duplicate inspected lifecycle resource");
      require(labels.at(project_label) == project,
              "inspected lifecycle resource belongs to another project");
      if (container) {
        const auto checkout = fs::path(
            string(labels.at("com.docker.compose.project.working_dir")));
        require(checkout.is_absolute() &&
                    fs::weakly_canonical(checkout) == root,
                "inspected container belongs to another checkout");
        require(services.contains(role(entry)),
                "unknown owned service; preserve resources");
      } else if (named_volume) {
        volume(entry);
        require(!string(labels.at("com.docker.compose.volume")).empty(),
                "volume lacks its Compose role");
      } else {
        require(!string(labels.at("com.docker.compose.network")).empty(),
                "network lacks its Compose role");
      }
    }
    require(inspected == names(listed.at(kind)),
            "inspected lifecycle identities differ from listing");
  }
}

json storage_volume(const json &inventory) {
  json result;
  for (const auto &entry : list(inventory, "volumes"))
    if (entry.value("Labels", json::object())
            .value("com.docker.compose.volume", "") == "storage") {
      require(result.is_null(), "ambiguous current storage fixture");
      result = volume(entry);
    }
  return result;
}

bool live(const json &container) {
  const auto &state = container.at("State");
  const auto pid = integer(state.at("Pid"));
  require(pid >= 0 && state.at("Running").is_boolean(),
          "malformed native process state");
  return state.at("Running").get<bool>() || state.value("Paused", false) ||
         state.value("Restarting", false) || pid != 0;
}

void fence_recovery_clients(const json &inventory) {
  for (const auto &container : list(inventory, "containers")) {
    const auto service = role(container);
    if (service.starts_with("recovery-") || service == "compaction-upload-gate")
      require(!live(container),
              "live/unfenced recovery client remains; preserve state");
  }
}

std::set<Volume> volumes(const json &inventory) {
  std::set<Volume> result;
  for (const auto &entry : list(inventory, "volumes"))
    result.insert(volume(entry));
  return result;
}

std::set<std::string> retained_ids(const json &inventory, bool storage) {
  std::set<std::string> result;
  for (const auto &entry :
       list(inventory, storage ? "containers" : "networks")) {
    if (storage && role(entry) != "storage")
      continue;
    const auto id = string(entry.at("Id"));
    require(docker_id(id) && result.insert(id).second,
            "invalid retained infrastructure identity");
  }
  require(!storage || result.size() <= 1, "ambiguous retained storage role");
  return result;
}

void check_storage_mount(const json &request) {
  const auto &key = request.at("volume");
  require(key.is_array() && key.size() == 3, "invalid storage-volume key");
  const auto &storage = request.at("storage");
  require(role(storage) == "storage", "wrong catalog role");
  const json *data = nullptr;
  for (const auto &mount : list(storage, "Mounts")) {
    if (mount.at("Destination") == "/data") {
      require(data == nullptr, "ambiguous native catalog /data mount");
      data = &mount;
    }
  }
  require(data && data->at("Type") == "volume" && data->at("Name") == key[0] &&
              data->at("Source") == key[2] && data->at("RW") == true,
          "native catalog is not on the selected writable storage volume");
}

json check_removable_volumes(const json &request) {
  const auto existing = names(request.at("listed"));
  const auto &declared = request.at("declared");
  require(declared.is_object(), "invalid Compose volume declarations");
  std::map<std::string, std::string> removable;
  for (const auto &[logical, spec] : declared.items()) {
    if (spec.value("external", false))
      continue;
    auto name = string(spec.at("name"));
    require(!name.empty() && removable.emplace(std::move(name), logical).second,
            "ambiguous Compose volume name");
  }
  std::set<std::string> inspected;
  for (const auto &value : list(request.at("inventory"), "volumes")) {
    const auto name = string(value.at("Name"));
    const auto expected = removable.find(name);
    require(expected != removable.end() &&
                value.at("Labels").at("com.docker.compose.volume") ==
                    expected->second &&
                existing.contains(name) && inspected.insert(name).second,
            "owned volume differs from the removable Compose volume inventory");
  }
  for (const auto &[name, ignored] : removable) {
    (void)ignored;
    require(!existing.contains(name) || inspected.contains(name),
            "configured volume exists outside the admitted project inventory");
  }
  return {{"declared", removable}, {"present", inspected}};
}

void check_after(const json &request) {
  const auto action = string(request.at("action"));
  const auto &after = request.at("after");
  require(after.is_object() && after.size() == std::size(resources),
          "expected all lifecycle resource categories after teardown");
  if (action == "docker-down") {
    for (const auto *resource : resources)
      require(list(after, resource).empty(),
              "owned containers/volumes/networks remain after teardown");
    return;
  }
  require(action == "down", "unknown lifecycle teardown action");
  for (const auto &container : list(after, "containers"))
    require(role(container) == "storage",
            "application/one-shot resources remain after down");
  const auto &before = request.at("before");
  require(volumes(after) == volumes(before),
          "down unexpectedly changed retained volumes");
  require(retained_ids(after, true) == retained_ids(before, true) &&
              retained_ids(after, false) == retained_ids(before, false),
          "down unexpectedly changed retained storage or networks");
}
} // namespace

nlohmann::json check_lifecycle(const std::filesystem::path &root,
                               const nlohmann::json &request) {
  const auto mode = evidence_files::string(request.at("mode"));
  if (mode == "inventory") {
    check_inventory(evidence_files::owned(root, root), request);
  } else if (mode == "volume") {
    return storage_volume(request.at("inventory"));
  } else if (mode == "before") {
    fence_recovery_clients(request.at("inventory"));
  } else if (mode == "storage-mount") {
    check_storage_mount(request);
  } else if (mode == "removable-volumes") {
    return check_removable_volumes(request);
  } else if (mode == "remnants") {
    auto ids = json::array();
    for (const auto &container : list(request.at("inventory"), "containers"))
      if (role(container) != "storage") {
        require(!live(container),
                "application container remains running after down");
        const auto id = string(container.at("Id"));
        require(docker_id(id), "expected a full application container ID");
        ids.push_back(id);
      }
    return ids;
  } else if (mode == "after") {
    check_after(request);
  } else {
    throw std::runtime_error("unknown Iceberg lifecycle evidence mode");
  }
  return true;
}
} // namespace compound
