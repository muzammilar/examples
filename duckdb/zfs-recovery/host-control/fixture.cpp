#include "fixture.hpp"
#include "journal.hpp"
namespace ducklab {
namespace {
constexpr auto project = "duckdb-zfs-recovery";
std::string text(const json &value, const char *field) {
  const auto result = value.at(field).get<std::string>();
  if (result.empty() || result.find_first_of("\r\n") != std::string::npos ||
      result.find('\0') != std::string::npos)
    throw std::runtime_error("invalid fixture identity field: " +
                             std::string(field));
  return result;
}
json normalize(const fs::path &example, const json &snapshot) {
  const auto &daemon = snapshot.at("daemon");
  const auto id = text(daemon, "ID");
  const fs::path root = text(daemon, "DockerRootDir");
  if (!root.is_absolute() || root.lexically_normal() != root ||
      daemon.at("OSType") != "linux")
    throw std::runtime_error("expected a local Linux Docker volume root");
  const auto &volumes = snapshot.at("volumes");
  if (!volumes.is_array() || volumes.size() != 2)
    throw std::runtime_error("exactly two fixture volumes required");
  json identity = json::object();
  for (const auto &volume : volumes) {
    const auto &labels = volume.at("Labels");
    const auto role = text(labels, "com.docker.compose.volume");
    if ((role != "primary" && role != "standby") ||
        labels.at("com.docker.compose.project") != project ||
        identity.contains(role))
      throw std::runtime_error("foreign or duplicate fixture volume");
    const auto name = std::string(project) + "_" + role;
    const auto mount = (root / "volumes" / name / "_data").string();
    if (volume.at("Name") != name || volume.at("Mountpoint") != mount ||
        volume.at("Driver") != "local" || volume.at("Scope") != "local" ||
        (!volume.at("Options").is_null() &&
         volume.at("Options") != json::object()))
      throw std::runtime_error(
          "fixture volume name, driver or default storage changed");
    identity[role] = {{"Name", name},
                      {"CreatedAt", text(volume, "CreatedAt")},
                      {"Mountpoint", mount}};
  }
  const auto &containers = snapshot.at("containers");
  if (!containers.is_array() || containers.size() != 2)
    throw std::runtime_error("exactly two owned VM containers required");
  json owners = json::object();
  for (const auto &container : containers) {
    const auto role =
        text(container.at("Config").at("Labels"), "com.docker.compose.service");
    if ((role != "primary" && role != "standby") || owners.contains(role))
      throw std::runtime_error("foreign or duplicate VM owner");
    (void)inspect_owned(example, role, json::array({container}));
    const auto container_id = text(container, "Id");
    if (container.at("Name") != "/" + std::string(project) + "-" + role + "-1")
      throw std::runtime_error("VM container name changed");
    std::size_t found = 0;
    for (const auto &mount : container.at("Mounts")) {
      if (mount.at("Destination") != "/state")
        continue;
      ++found;
      if (mount.at("Type") != "volume" ||
          mount.at("Name") != identity.at(role).at("Name") ||
          mount.at("Source") != identity.at(role).at("Mountpoint") ||
          mount.at("Driver") != "local" || mount.at("RW") != true)
        throw std::runtime_error(
            "VM state mount is not its owned fixture volume");
    }
    if (found != 1)
      throw std::runtime_error("VM must have one exact state volume mount");
    owners[role] = container_id;
  }
  if (owners.at("primary") == owners.at("standby"))
    throw std::runtime_error("VM roles share one container identity");
  return {{"daemon",
           {{"ID", id}, {"DockerRootDir", root.string()}, {"OSType", "linux"}}},
          {"volumes", identity},
          {"containers", owners}};
}
} // namespace
fs::path fresh_host_evidence(const fs::path &example,
                             const fs::path &requested) {
  const auto base = fs::canonical(example);
  const auto absolute = fs::absolute(requested).lexically_normal();
  const auto relative = absolute.lexically_relative(base);
  if (relative.empty() ||
      (*relative.begin() != "results" && *relative.begin() != ".build"))
    throw std::invalid_argument(
        "evidence must be inside this example's results/ or .build/");
  fs::path path = base;
  for (const auto &part : relative) {
    if (part == "..")
      throw std::invalid_argument("evidence escaped example");
    path /= part;
    if (fs::is_symlink(fs::symlink_status(path)))
      throw std::runtime_error("symlinked host evidence path rejected");
  }
  if (!fs::is_directory(absolute.parent_path()) ||
      fs::canonical(absolute.parent_path()) != absolute.parent_path())
    throw std::runtime_error("existing canonical evidence parent required");
  if (!fs::create_directory(absolute))
    throw std::runtime_error("refuse to reuse earlier evidence directory");
  return absolute;
}
json fixture_identity(const fs::path &example, const json &before,
                      const json &after) {
  const auto first = normalize(example, before),
             last = normalize(example, after);
  if (first != last)
    throw std::runtime_error(
        "daemon or fixture identity changed during observation");
  auto result = first;
  result["scope"] = "Read-only daemon/container/volume identity observation; "
                    "no liveness, guest fencing or mutation authorization.";
  return result;
}
json inspect_fixture(const fs::path &example, const fs::path &evidence,
                     const Environment &environment) {
  const auto endpoint = environment.at("DOCKER_HOST"),
             config = environment.at("DOCKER_CONFIG");
  const auto query = [&](const std::string &phase,
                         const std::vector<std::string> &arguments) {
    const auto path = evidence / phase;
    if (!fs::create_directory(path))
      throw std::runtime_error("fresh Docker observation required");
    std::vector<std::string> argv{"docker", "--host", endpoint, "--config",
                                  config};
    argv.insert(argv.end(), arguments.begin(), arguments.end());
    const auto status =
        command(argv, path,
                {std::chrono::seconds(10), std::chrono::milliseconds(100),
                 std::chrono::seconds(2)},
                environment);
    if (status.at("succeeded") != true)
      throw std::runtime_error("read-only Docker observation failed: " + phase);
    return load(path / "stdout");
  };
  const std::vector<std::string> daemon_query{
      "info", "--format",
      "{\"ID\":{{json .ID}},\"DockerRootDir\":{{json "
      ".DockerRootDir}},\"OSType\":{{json .OSType}}}"};
  const std::vector<std::string> volumes_query{"volume", "inspect",
                                               "duckdb-zfs-recovery_primary",
                                               "duckdb-zfs-recovery_standby"};
  const std::vector<std::string> containers_query{
      "inspect", "duckdb-zfs-recovery-primary-1",
      "duckdb-zfs-recovery-standby-1"};
  const json before{
      {"daemon", query("before-daemon", daemon_query)},
      {"volumes", query("before-volumes", volumes_query)},
      {"containers", query("before-containers", containers_query)}};
  json after;
  after["volumes"] = query("after-volumes", volumes_query);
  after["containers"] = query("after-containers", containers_query);
  after["daemon"] = query("after-daemon", daemon_query);
  auto result = fixture_identity(example, before, after);
  result["endpoint"] = endpoint;
  save(evidence / "fixture-identity.json", result);
  return result;
}
} // namespace ducklab
