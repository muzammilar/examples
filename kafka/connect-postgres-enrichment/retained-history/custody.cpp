#include "report.hpp"
#include <algorithm>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>

namespace retained {
namespace {
using json = nlohmann::json;
void require(bool valid, const char *error) {
  if (!valid)
    throw std::runtime_error(error);
}
std::string text(const json &value) {
  require(value.is_string() && !value.get_ref<const std::string &>().empty(),
          "expected nonempty custody identity");
  return value.get<std::string>();
}
std::string digest(const json &value) {
  const auto result = text(value);
  require(result.size() == 64 && std::all_of(result.begin(), result.end(),
                                             [](char c) {
                                               return (c >= '0' && c <= '9') ||
                                                      (c >= 'a' && c <= 'f');
                                             }),
          "invalid custody metadata digest");
  return result;
}
std::set<std::string> names(const json &values) {
  require(values.is_array(), "expected custody name array");
  std::set<std::string> result;
  for (const auto &value : values)
    result.insert(text(value));
  return result;
}
json label(const json &row, const char *key, bool container = false) {
  const auto labels = container
                          ? row.at("Config").value("Labels", json::object())
                          : row.value("Labels", json::object());
  require(labels.is_null() || labels.is_object(), "invalid custody labels");
  return labels.is_null() ? json(nullptr) : labels.value(key, json(nullptr));
}
std::set<std::string> mounted(const json &rows) {
  require(rows.is_array(), "expected custody container array");
  std::set<std::string> result;
  for (const auto &row : rows) {
    require(row.at("Mounts").is_array(), "invalid custody mounts");
    for (const auto &mount : row.at("Mounts"))
      if (mount.at("Type") == "volume")
        result.insert(text(mount.at("Name")));
  }
  return result;
}
json owned(const json &snapshot, const std::string &project,
           const std::string &root) {
  json result = json::array();
  const auto &rows = snapshot.at("containers");
  require(rows.is_array(), "expected custody container array");
  for (std::size_t i = 0; i < rows.size(); ++i) {
    if (label(rows[i], "com.docker.compose.project", true) != project)
      continue;
    require(label(rows[i], "com.docker.compose.project.working_dir", true) ==
                root,
            "same Compose project belongs to another checkout");
    result.push_back(i);
  }
  return result;
}

std::vector<std::string> workload_tags(const std::string &project) {
  require(project == "kafka-connect-postgres-enrichment",
          "unexpected workload build project");
  return {project + "-processor:latest",
          "kafka-enrichment-witness-producer:dev",
          "kafka-enrichment-observer:dev"};
}

bool image_id(std::string_view id) {
  return id.starts_with("sha256:") && id.size() == 71 &&
         id.substr(7).find_first_not_of("0123456789abcdef") == id.npos;
}

bool reuse_workloads(const json &request, const std::string &project) {
  if (request.at("force").get<bool>())
    return false;
  const auto source = digest(request.at("source_sha256"));
  const auto definitions = digest(request.at("build_definitions_sha256"));
  const auto &receipt = request.at("receipt");
  const auto &recorded = receipt.value("images", json::object());
  const auto tags = workload_tags(project);
  if (receipt.value("source_sha256", json()) != source ||
      receipt.value("build_definitions_sha256", json()) != definitions ||
      !recorded.is_object() || recorded.size() != tags.size())
    return false;
  std::istringstream listing(request.at("listing").get<std::string>());
  json available = json::object();
  for (std::string line; std::getline(listing, line);) {
    std::istringstream row(line);
    std::string tag, id, extra;
    row >> tag;
    if (std::ranges::find(tags, tag) == tags.end())
      continue;
    require(bool(row >> id) && !(row >> extra) && image_id(id) &&
                available.emplace(tag, id).second,
            "invalid or repeated owned image listing");
  }
  for (const auto &tag : tags) {
    const auto value = recorded.find(tag);
    if (value == recorded.end() || !value->is_string() ||
        !image_id(value->get_ref<const std::string &>()) ||
        !available.contains(tag) || available.at(tag) != *value)
      return false;
  }
  return true;
}

json record_workloads(const json &request, const std::string &project) {
  const auto tags = workload_tags(project);
  const auto &inspections = request.at("inspections");
  require(inspections.is_object() && inspections.size() == tags.size(),
          "incomplete workload image inspection");
  json images = json::object();
  for (const auto &tag : tags) {
    const auto &rows = inspections.at(tag);
    require(rows.is_array() && rows.size() == 1,
            "expected one owned workload image");
    const auto &row = rows.front();
    const auto id = text(row.at("Id"));
    require(image_id(id), "invalid workload image ID");
    if (tag != tags.front())
      require(label(row, "lab.example.system", true) == project,
              "missing owned workload image label");
    images[tag] = id;
  }
  return {{"source_sha256", digest(request.at("source_sha256"))},
          {"build_definitions_sha256",
           digest(request.at("build_definitions_sha256"))},
          {"images", images}};
}
} // namespace
std::string_view custody_source_sha256() { return RETAINED_SOURCE_SHA256; }

nlohmann::json custody(const nlohmann::json &request) {
  const auto mode = text(request.at("mode"));
  const auto project = text(request.at("project"));
  const auto root = text(request.at("root"));
  if (mode == "workload-sources")
    return workload_sources(root, request.at("tracked"));
  if (mode == "workload-tags")
    return workload_tags(project);
  if (mode == "reuse-workloads")
    return reuse_workloads(request, project);
  if (mode == "record-workloads")
    return record_workloads(request, project);
  if (mode == "mounted")
    return mounted(request.at("rows"));
  if (mode == "owned")
    return owned(request.at("snapshot"), project, root);
  if (mode == "absent") {
    const auto &snapshot = request.at("snapshot");
    const auto volumes = names(request.at("names"));
    require(owned(snapshot, project, root).empty(),
            "owned resources remain; refusing a fresh fixture");
    for (const auto &volume : snapshot.at("volumes")) {
      const auto name = text(volume.at("Name"));
      require(!volumes.contains(name) && !name.starts_with(project + "_") &&
                  label(volume, "com.docker.compose.project") != project,
              "owned resources remain; refusing a fresh fixture");
    }
    for (const auto &network : snapshot.at("networks"))
      require(label(network, "com.docker.compose.project") != project,
              "owned resources remain; refusing a fresh fixture");
    return true;
  }
  if (mode == "remember") {
    const auto &snapshot = request.at("snapshot");
    json rows = json::array();
    for (const auto &index : owned(snapshot, project, root))
      rows.push_back(snapshot.at("containers").at(index.get<std::size_t>()));
    auto volumes = mounted(rows);
    volumes.merge(names(request.at("previous")));
    for (const auto &initial : names(request.at("initial")))
      require(!volumes.contains(initial),
              "owned service mounted a pre-existing foreign volume");
    json ids = json::array();
    for (const auto &row : rows)
      ids.push_back(text(row.at("Id")));
    return {{"owner", text(request.at("owner"))},
            {"volumes", volumes},
            {"containers", ids}};
  }
  if (mode == "unreferenced") {
    const auto &snapshot = request.at("snapshot");
    const auto requested = names(request.at("names"));
    for (const auto &name : mounted(snapshot.at("containers")))
      require(!requested.contains(name),
              "a container still references a volume; refusing deletion");
    std::set<std::string> selected;
    for (const auto &volume : snapshot.at("volumes")) {
      const auto name = text(volume.at("Name"));
      if (requested.contains(name))
        selected.insert(name);
    }
    return selected;
  }
  if (mode == "image") {
    const auto &image = request.at("image");
    const auto &labels = image.at("Config").at("Labels");
    require(labels.is_object() &&
                labels.value("lab.example.system", json()) == project,
            "workload image lacks the owned build label");
    const auto id = text(image.at("Id"));
    for (const auto &row : request.at("containers"))
      require(row.at("Image") != id,
              "workload image is still used by a container");
    return {{"reference", text(request.at("reference"))}, {"id", id}};
  }
  if (mode == "no-live") {
    const auto base = names(request.at("base"));
    for (const auto &row : request.at("rows")) {
      require(row.at("State").at("Running").is_boolean(),
              "invalid workload running state");
      require(!row.at("State").at("Running").get<bool>() ||
                  base.contains(
                      text(label(row, "com.docker.compose.service", true))),
              "a workload is still running; diagnose before teardown");
    }
    return true;
  }
  if (mode == "preserved") {
    const auto &before = request.at("before");
    const auto &after = request.at("after");
    const auto selected = owned(before, project, root);
    std::set<std::size_t> indices;
    for (const auto &index : selected)
      indices.insert(index.get<std::size_t>());
    json states = json::object(), volumes = json::object();
    for (const auto &row : after.at("containers"))
      require(states.emplace(text(row.at("Id")), digest(row.at("state_sha256")))
                  .second,
              "duplicate foreign container identity");
    for (const auto &row : after.at("volumes"))
      require(
          volumes
              .emplace(text(row.at("Name")), digest(row.at("metadata_sha256")))
              .second,
          "duplicate foreign volume identity");
    std::size_t container_count = 0, volume_count = 0;
    for (std::size_t i = 0; i < before.at("containers").size(); ++i) {
      if (indices.contains(i))
        continue;
      const auto &row = before.at("containers")[i];
      const auto id = text(row.at("Id"));
      require(states.contains(id) &&
                  states.at(id) == digest(row.at("state_sha256")),
              "foreign container identity/state changed during teardown");
      ++container_count;
    }
    const auto removed = names(request.at("names"));
    for (const auto &row : before.at("volumes")) {
      const auto name = text(row.at("Name"));
      if (removed.contains(name))
        continue;
      require(volumes.contains(name) &&
                  volumes.at(name) == digest(row.at("metadata_sha256")),
              "foreign volume metadata changed during teardown");
      ++volume_count;
    }
    return {{"foreign_containers", container_count},
            {"foreign_volumes", volume_count}};
  }
  throw std::runtime_error("unknown custody mode");
}
} // namespace retained
