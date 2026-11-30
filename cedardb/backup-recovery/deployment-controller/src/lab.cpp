#include "cedar.hpp"
#include "ownership.hpp"
#include <algorithm>
#include <fstream>
#include <iostream>
#include <sstream>
#include <sys/stat.h>
#include <unistd.h>
namespace cedar {
static bool valid_backend(const std::string &name) {
  return name == "cedar" || name == "postgres" || name == "cedar-restore" ||
         name == "postgres-restore";
}
static bool identifier(const std::string &value) {
  return !value.empty() &&
         value.find_first_not_of("abcdefghijklmnopqrstuvwxyz0123456789-_") ==
             std::string::npos;
}
Lab::Lab(fs::path path, bool connect)
    : root(fs::canonical(path)), results(root / "results"), process(root),
      project("cedardb-backup-recovery-" +
              sha256(root.string()).substr(0, 12)) {
  directory(results);
  bounded_setting("ROWS", 1000000, 10000, 5000000);
  bounded_setting("RATE", 50, 1, 1000);
  if (connect)
    validate_local();
  process.environment["CEDAR_LAB_UID"] = std::to_string(getuid());
  process.environment["CEDAR_LAB_GID"] = std::to_string(getgid());
  process.environment["CEDAR_LAB_PROJECT"] = project;
  process.environment["COMPOSE_PROJECT_NAME"] = project;
}
void Lab::validate_local() {
  endpoint = setting("DOCKER_HOST");
  if (endpoint.empty()) {
    auto context = Json::parse(successful(process.run(
        {"docker", "context", "inspect"}, std::chrono::seconds(15))));
    require(context.is_array() && context.size() == 1,
            "Ambiguous Docker context");
    endpoint = context[0].at("Endpoints").at("docker").at("Host");
  }
  require(endpoint.starts_with("unix:///") &&
              endpoint.find_first_of("\r\n\0", 0, 3) == std::string::npos,
          "Only explicit local Unix Docker endpoints are permitted");
  auto socket = fs::path(endpoint.substr(7));
  require(socket.is_absolute() && fs::is_socket(fs::status(socket)),
          "Local Docker socket unavailable");
  process.environment["DOCKER_HOST"] = endpoint;
  process.environment.erase("DOCKER_CONTEXT");
}
std::string Lab::run(const Args &args, const Env &env, int timeout,
                     const std::string &input) {
  require(!endpoint.empty(),
          "Offline evidence context cannot execute native commands");
  require(!env.contains("DOCKER_HOST") && !env.contains("DOCKER_CONTEXT"),
          "Cannot override isolated daemon");
  return successful(
      process.run(args, std::chrono::seconds(timeout), env, input));
}
std::string Lab::compose(const Args &args, const Env &env, int timeout,
                         const std::string &input) {
  Args command{"docker",
               "compose",
               "--file",
               (root / "docker-compose.yml").string(),
               "--project-directory",
               root.string(),
               "--env-file",
               "/dev/null",
               "--project-name",
               project};
  command.insert(command.end(), args.begin(), args.end());
  auto effective = env;
  for (const auto &[key, value] : effective) {
    (void)value;
    require(!key.starts_with("COMPOSE_"),
            "Compose control overrides are not permitted");
  }
  if (fs::exists(results / "ownership.json")) {
    auto owner = load(results / "ownership.json");
    effective["CEDAR_LAB_WORKLOAD_IMAGE"] = owner.at("workload_image");
    effective["CEDAR_LAB_BACKUP_IMAGE"] = owner.at("backup_image");
  }
  return run(command, effective, timeout, input);
}
Json Lab::inspect(const std::string &id) {
  require(identifier(id), "Invalid container identity");
  auto items = Json::parse(run({"docker", "container", "inspect", id}, {}, 15));
  require(items.size() == 1, "Expected one container");
  auto item = items[0];
  auto labels = item.at("Config").at("Labels");
  require(labels.value("com.docker.compose.project", "") == project &&
              labels.value("com.docker.compose.project.working_dir", "") ==
                  root.string(),
          "Container belongs to a different checkout");
  return item;
}
bool Lab::absent(const std::string &kind, const std::string &identity) {
  require(kind == "container" || kind == "volume" || kind == "network",
          "Unsupported native resource kind");
  auto wanted = identity;
  if (kind == "container" && wanted.starts_with("/"))
    wanted.erase(0, 1);
  require(identifier(wanted), "Invalid native resource lookup");
  Args command{"docker", kind, "ls"};
  if (kind == "container")
    command.push_back("--all");
  if (kind != "volume")
    command.push_back("--no-trunc");
  command.push_back("--format");
  command.push_back(kind == "volume" ? R"({"name":{{json .Name}}})"
                    : kind == "container"
                        ? R"({"id":{{json .ID}},"name":{{json .Names}}})"
                        : R"({"id":{{json .ID}},"name":{{json .Name}}})");
  // Only a successful global enumeration proves absence. Inspect error text is
  // neither a 404 contract nor proof: Docker's wording differs by resource
  // kind.
  auto resources = json_lines(run(command, {}, 15));
  std::set<std::string> identities;
  bool present = false;
  for (const auto &resource : resources) {
    const auto &name = resource.at("name").get_ref<const std::string &>();
    require(!name.empty(), "Native resource enumeration lacks a name");
    present |= name == wanted;
    if (kind != "volume") {
      const auto &id = resource.at("id").get_ref<const std::string &>();
      require(id.size() == 64 &&
                  id.find_first_not_of("0123456789abcdef") ==
                      std::string::npos &&
                  identities.insert(id).second,
              "Native resource enumeration has a truncated, invalid or "
              "duplicate immutable ID");
      if (id == wanted ||
          (wanted.size() >= 12 &&
           wanted.find_first_not_of("0123456789abcdef") == std::string::npos &&
           id.starts_with(wanted)))
        present = true;
    } else
      require(identities.insert(name).second,
              "Native volume enumeration repeats a name");
  }
  return !present;
}
Json Lab::container(const std::string &service) {
  require(valid_backend(service), "Unknown database role");
  std::istringstream ids(compose({"ps", "-a", "-q", service}));
  std::string id, extra;
  ids >> id;
  ids >> extra;
  require(!id.empty() && extra.empty(),
          "Expected one " + service + " container");
  auto item = inspect(id);
  require(item.at("Config").at("Labels").value("com.docker.compose.service",
                                               "") == service,
          "Wrong service role");
  return item;
}
Json Lab::inventory() {
  Json items = Json::object();
  items["containers"] = Json::array();
  items["volumes"] = Json::array();
  items["networks"] = Json::array();
  for (auto kind : {"container", "volume", "network"}) {
    Args args{"docker",   kind,
              "ls",       "-q",
              "--filter", "label=com.docker.compose.project=" + project};
    if (std::string(kind) == "container")
      args.insert(args.begin() + 3, "-a");
    std::istringstream names(run(args, {}, 15));
    std::string name;
    while (names >> name) {
      auto item =
          Json::parse(run({"docker", kind, "inspect", name}, {}, 15))[0];
      if (std::string(kind) == "container")
        item = inspect(name);
      else
        require(item.at("Labels").value("com.docker.compose.project", "") ==
                    project,
                "Resource project label differs");
      items[std::string(kind) + "s"].push_back(item);
    }
  }
  return items;
}
void Lab::ensure_inventory(const Json &expected, bool missing) {
  auto observed = inventory();
  for (auto kind : {"containers", "volumes", "networks"}) {
    std::set<std::string> wanted;
    for (const auto &original : expected.at(kind)) {
      std::string key = std::string(kind) == "volumes" ? "Name" : "Id";
      std::string id = original.at(key);
      wanted.insert(id);
      if (std::string(kind) == "containers") {
        auto named = process.run({"docker", "container", "inspect",
                                  original.at("Name").get<std::string>()},
                                 std::chrono::seconds(15));
        if (named.code == 0)
          require(Json::parse(named.out)[0].at("Id") == original.at("Id"),
                  "Container name replaced");
        else
          require(absent("container", original.at("Name").get<std::string>()),
                  "Cannot verify global container name");
      }
      Args inspect_args{
          "docker", std::string(kind).substr(0, std::string(kind).size() - 1),
          "inspect", id};
      auto answer = process.run(inspect_args, std::chrono::seconds(15));
      if (answer.code != 0) {
        require(missing && absent(std::string(kind).substr(
                                      0, std::string(kind).size() - 1),
                                  id),
                "Expected resource disappeared or inspection failed");
        continue;
      }
      auto current = Json::parse(answer.out)[0];
      require(std::string(kind) == "volumes"
                  ? volume_identity(current) == volume_identity(original)
                  : current.at("Id") == original.at("Id") &&
                        current
                            .at(std::string(kind) == "containers" ? "Config"
                                                                  : "Labels")
                            .is_object(),
              "Resource was replaced");
      if (std::string(kind) == "containers")
        inspect(id);
      else
        require(current.at("Labels").value("com.docker.compose.project", "") ==
                    project,
                "Resource ownership changed");
    }
    for (const auto &item : observed.at(kind)) {
      std::string key = std::string(kind) == "volumes" ? "Name" : "Id";
      require(wanted.contains(item.at(key).get<std::string>()),
              "Unreceipted project resource; preserve and inspect manually");
    }
  }
  // Names are global: an unlabelled replacement must never be silently adopted.
  for (const auto &network : expected.at("networks")) {
    auto lines =
        json_lines(run({"docker", "network", "ls", "--no-trunc", "--filter",
                        "name=^" + network.at("Name").get<std::string>() + "$",
                        "--format", "{{json .}}"},
                       {}, 15));
    for (const auto &line : lines)
      require(network.at("Id") == line.at("ID"),
              "Duplicate/replaced network name");
  }
}
void Lab::guard_ready() {
  require(!fs::exists(results / "teardown-intent.json"),
          "Teardown pending; only status/cleanup/report are permitted");
  require(!fs::exists(results / "bootstrap-intent.json"),
          "Infrastructure initialization incomplete; inspect original task and "
          "resources, never replay blindly");
  require(fs::exists(results / "ownership.json"), "Run make docker-up first");
  auto owner = load(results / "ownership.json");
  require(owner.at("project") == project && owner.at("root") == root.string() &&
              owner.at("endpoint") == endpoint,
          "Ownership receipt differs");
  require(
      owner.at("build_inputs") == build_inputs(root),
      "Application/deployment source differs from the built immutable images");
  for (const auto &entry : fs::directory_iterator(results / "tasks")) {
    auto receipt = load(entry.path());
    require(receipt.value("state", "") != "launching" &&
                receipt.value("state", "") != "running" &&
                receipt.value("state", "") != "reconciliation-required",
            "Ambiguous native task: inspect " + entry.path().string() +
                " and exact named task before recovery; never replay blindly");
    if (receipt.value("state", "") == "removal-pending")
      stop_actor(receipt.at("container").at("Id"),
                 receipt.at("case").get<std::string>(), receipt.at("role"));
    else
      require(receipt.value("state", "") == "completed",
              "Unknown task receipt state");
  }
  auto expected = owner.at("resources");
  for (const auto &original : owner.at("resources").at("containers")) {
    auto item = inspect(original.at("Id"));
    require(item.at("Image") == original.at("Image"),
            "Database image identity changed");
  }
  ensure_inventory(expected, false);
}
std::string Lab::start_actor(const std::string &name, const Args &args,
                             const Env &env, const fs::path &casepath) {
  require(identifier(name) && name.starts_with(project + "-"),
          "Task name must be example-scoped");
  directory(casepath);
  directory(results / "tasks");
  auto path = results / "tasks" / (name + ".json");
  require(!fs::exists(path), "Task identity already receipted; do not replay");
  auto existing = process.run({"docker", "container", "inspect", name},
                              std::chrono::seconds(15));
  require(existing.code != 0 && absent("container", name),
          "Named task already exists or cannot be inspected");
  auto owner = load(results / "ownership.json");
  Json task = {
      {"name", name},           {"project", project},
      {"root", root.string()},  {"state", "launching"},
      {"created_ns", now_ns()}, {"case", fs::canonical(casepath).string()},
      {"args", args},           {"workload_image", owner.at("workload_image")}};
  seal(path, task.dump(2) + "\n");
  Args command{"run",    "--detach", "--no-deps",
               "--name", name,       "orders-workload"};
  command.insert(command.end(), args.begin(), args.end());
  auto id = compose(command, env, 60);
  auto item = inspect(id);
  require(item.at("Name") == "/" + name &&
              item.at("Image") == owner.at("workload_image"),
          "Task native identity differs");
  task["container"] = item;
  task["state"] = "running";
  save(path, task);
  return item.at("Id");
}
static fs::path task_receipt(Lab &lab, const std::string &id) {
  for (const auto &entry : fs::directory_iterator(lab.results / "tasks")) {
    auto task = load(entry.path());
    if (task.contains("container") && task["container"].at("Id") == id)
      return entry.path();
  }
  throw std::runtime_error("No immutable task receipt for " + id);
}
Json Lab::stop_actor(const std::string &id, const fs::path &path,
                     const std::string &role) {
  require(identifier(role), "Invalid evidence role");
  auto receipt = task_receipt(*this, id);
  auto task = load(receipt);
  require(task.at("case") == fs::canonical(path).string(),
          "Task evidence directory differs");
  const auto output = path / (role + ".log"), errors = path / (role + ".stderr");
  const bool analytics = role == "analytics";
  const auto log_limit =
      analytics ? analytics_capture_limit : command_capture_limit;
  auto records = [&] {
    require(fs::file_size(output) <= log_limit,
            "Preserved actor log exceeds capture limit: " + output.string());
    return analytics ? journal(output, false, log_limit)
                     : json_lines(read(output));
  };
  auto check_exit = [&](const Json &state) {
    int code = state.at("ExitCode");
    if (code == 0)
      return;
    regular_file(errors);
    require(fs::file_size(errors) <= command_capture_limit,
            "Preserved actor stderr exceeds capture limit");
    if (analytics)
      throw NativeError({code, "", read(errors) + "\nSee full analytics log " +
                                       output.string()});
    require(fs::file_size(output) <= log_limit,
            "Preserved actor stdout exceeds capture limit");
    throw NativeError({code, read(output), read(errors)});
  };
  if (task.value("state", "") == "removal-pending" ||
      task.value("state", "") == "completed") {
    auto answer = process.run({"docker", "container", "inspect", id},
                              std::chrono::seconds(15));
    if (answer.code != 0) {
      require(absent("container", id), "Cannot prove task absent");
      auto by_name =
          process.run({"docker", "container", "inspect", task.at("name")},
                      std::chrono::seconds(15));
      require(by_name.code != 0 && absent("container", task.at("name")),
              "Task name was replaced");
      require(file_hash(output) == task.at("logs_sha256").get<std::string>(),
              "Captured task logs changed");
      task["state"] = "completed";
      save(receipt, task);
      check_exit(task.at("final").at("State"));
      return records();
    }
  }
  auto item = inspect(id);
  require(item.at("Image") == task.at("container").at("Image"),
          "Task image changed");
  if (item.at("State").at("Running") == true)
    run({"docker", "stop", "--time", "10", id}, {}, 20);
  item = inspect(id);
  auto logs = process.capture({"docker", "logs", id}, std::chrono::seconds(30),
                              log_limit);
  require(logs.code == 0, "Cannot preserve actor logs");
  publish_capture(logs.out, output);
  publish_capture(logs.err, errors);
  save(path / (role + "-inspect.json"), item);
  require(item.at("State").at("Running") == false, "Actor still running");
  auto parsed = records();
  task["state"] = "removal-pending";
  task["role"] = role;
  task["final"] = item;
  task["logs_sha256"] = file_hash(output);
  save(receipt, task);
  run({"docker", "rm", id}, {}, 30);
  task["state"] = "completed";
  save(receipt, task);
  check_exit(item.at("State"));
  return parsed;
}
Json Lab::wait_actor(const std::string &id, const fs::path &path, int timeout,
                     const std::string &role) {
  try {
    auto until =
        std::chrono::steady_clock::now() + std::chrono::seconds(timeout);
    while (inspect(id).at("State").at("Running") == true) {
      require(!Process::interrupted() &&
                  std::chrono::steady_clock::now() < until,
              "Native task deadline exceeded; task persists for explicit "
              "reconciliation");
      std::this_thread::sleep_for(std::chrono::milliseconds(200));
    }
    return stop_actor(id, path, role);
  } catch (...) {
    auto receipt = task_receipt(*this, id);
    auto task = load(receipt);
    if (task.value("state", "") == "running") {
      task["state"] = "reconciliation-required";
      save(receipt, task);
    }
    throw;
  }
}
Json Lab::app(const std::string &backend, const Args &args, const Env &env,
              bool reader, int timeout) {
  require(valid_backend(backend), "Unexpected database endpoint");
  Env effective = {
      {"CEDAR_LAB_DB_HOST", backend},
      {"CEDAR_LAB_ENGINE", backend.starts_with("cedar") ? "cedar" : "postgres"},
      {"CEDAR_LAB_USER",
       reader
           ? (backend.starts_with("cedar") ? "orders_owner" : "orders_reader")
           : "postgres"},
      {"CEDAR_LAB_PASSWORD", reader ? "Orders-Lab-1" : "Cedar-Lab-1"},
      {"CEDAR_LAB_READ_ONLY", reader ? "1" : "0"}};
  for (const auto &[key, value] : env) {
    require(key != "CEDAR_LAB_DB_HOST" || value == backend,
            "Cannot redirect database endpoint");
    effective[key] = value;
  }
  auto owner = load(results / "ownership.json");
  auto name = project + "-task-" + unique();
  auto folder = results / "native-tasks" / name;
  directory(folder);
  auto id = start_actor(name, args, effective, folder);
  try {
    return wait_actor(id, folder, timeout, "output");
  } catch (const NativeError &) {
    throw;
  } catch (const std::exception &) {
    auto item = inspect(id); // A known native nonzero exit is distinct from an
                             // ambiguous timeout.
    if (item.at("State").at("Running") == false) {
      auto logs = process.run({"docker", "logs", id}, std::chrono::seconds(30));
      save(folder / "failed-inspect.json", item);
      replace(folder / "failed.stdout", logs.out);
      replace(folder / "failed.stderr", logs.err);
      auto receipt = task_receipt(*this, id);
      auto task = load(receipt);
      task["state"] = "reconciliation-required";
      task["final"] = item;
      save(receipt, task);
    }
    throw;
  }
}
Json Lab::maintenance(const fs::path &path, const std::string &service,
                      const std::string &command, const Env &env) {
  require(service == "backup-tools" || service == "restore-tools" ||
              service == "postgres-backup",
          "Unknown maintenance role");
  auto name = project + "-maintenance-" + unique();
  auto receipt = results / "tasks" / (name + ".json");
  seal(receipt, Json({{"state", "launching"},
                      {"name", name},
                      {"service", service},
                      {"case", path.string()}})
                        .dump(2) +
                    "\n");
  auto raw = compose(
      {"run", "--detach", "--no-deps", "--name", name, service, command}, env,
      60);
  auto item = inspect(raw);
  auto task = load(receipt);
  task["container"] = item;
  task["state"] = "running";
  save(receipt, task);
  auto records =
      wait_actor(item.at("Id"), path, 300, "maintenance-" + unique());
  Json outputs = Json::array();
  bool resources = false;
  for (const auto &r : records) {
    if (r.value("kind", "") == "maintenance-output")
      outputs.push_back(r.at("stdout"));
    resources |= r.value("kind", "") == "process-resources";
  }
  require(outputs.size() == 1 && resources,
          "Incomplete native maintenance evidence");
  save(path / ("maintenance-" + unique() + ".json"),
       {{"service", service},
        {"command", command},
        {"records", records},
        {"captured_ns", now_ns()}});
  return outputs[0];
}
} // namespace cedar
