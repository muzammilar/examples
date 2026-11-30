#include "controller.hpp"
#include <algorithm>
#include <iostream>
#include <regex>
#include <set>
#include <sstream>
#include <sys/stat.h>
#include <unistd.h>
namespace slate {
static const std::string backend_image =
    "chrislusf/"
    "seaweedfs:4.55@sha256:"
    "7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9";
static bool real_source(const fs::path &path, const std::string &name) {
  real_path(path.parent_path(), true);
  auto kind = fs::symlink_status(path);
  if (kind.type() == fs::file_type::not_found)
    return false;
  require(name == "cases" ? fs::is_directory(kind) : fs::is_regular_file(kind),
          "Archive source must have its real owned type (no links): " + name);
  return true;
}
static Json select(const Json &value, const Args &keys) {
  Json out = Json::object();
  for (const auto &key : keys)
    out[key] = value.at(key);
  return out;
}
static std::set<std::string> verification_files(const fs::path &dir) {
  std::set<std::string> found;
  for (const auto &row : fs::directory_iterator(dir)) {
    auto name = row.path().filename().string();
    if (name.starts_with("verify-") && name.ends_with(".json"))
      found.insert(name);
  }
  return found;
}
Lab::Lab(fs::path root)
    : root_(fs::canonical(root)), results_(root_ / "results"), process_(root_) {
  project_ = project_name(root_);
  image_ = project_ + "-workload:local";
  process_.environment["LAB_UID"] = std::to_string(getuid());
  process_.environment["LAB_WORKLOAD_IMAGE"] = image_;
  auto endpoint =
      successful(process_.run({"docker", "context", "inspect", "--format",
                               "{{(index .Endpoints \"docker\").Host}}"},
                              std::chrono::seconds(15)));
  require(endpoint.starts_with("unix:///"),
          "Explicit local Unix Docker endpoint required");
  process_.environment["DOCKER_HOST"] = endpoint;
}
Result Lab::docker(const Args &args, int seconds, const std::string &input) {
  Args full{"docker"};
  full.insert(full.end(), args.begin(), args.end());
  return process_.run(full, std::chrono::seconds(seconds), input);
}
std::string Lab::compose(const Args &args, const std::string &input) {
  Args full{"compose", "--env-file", "/dev/null",   "--project-name",
            project_,  "--file",     "compose.yaml"};
  full.insert(full.end(), args.begin(), args.end());
  return successful(docker(full, args[0] == "build" ? 900 : 180, input));
}
std::string Lab::tool(const Args &args) {
  auto path = results_ / "pending-tool.json";
  require(!fs::exists(path), "Ambiguous previous task; inspect pending receipt "
                             "before manual reconciliation");
  require(
      real_source(results_ / "workload-image.json", "workload-image.json") &&
          real_source(results_ / "workload-source.sha256",
                      "workload-source.sha256"),
      "Missing immutable workload receipt");
  auto pinned = load(results_ / "workload-image.json");
  process_.environment["LAB_WORKLOAD_IMAGE"] = immutable_image(pinned);
  require(successful(docker({"image", "inspect", immutable_image(pinned),
                             "--format", "{{.Id}}"})) ==
              immutable_image(pinned),
          "Pinned workload image is missing or differs");
  require(pinned.at("manifest_sha256") ==
              file_hash(results_ / "workload-source.sha256"),
          "Workload image/source receipt mismatch");
  std::set<std::string> before;
  bool sampled = args.at(0) == "writer" || args.at(0) == "verify";
  fs::path directory;
  if (sampled) {
    run_name(args.at(1));
    directory = results_ / "cases" / args[1];
    tree_hashes(results_ / "cases");
    for (const auto &entry : fs::directory_iterator(directory))
      before.insert(entry.path().filename().string());
  }
  auto name = project_ + "-task";
  seal_json(
      path,
      {{"name", name}, {"args", args}, {"image_id", immutable_image(pinned)}});
  Args full{"run", "--rm", "--no-deps", "--name", name, "verifier"};
  full.insert(full.end(), args.begin(), args.end());
  std::string response = compose(full);
  auto remaining = successful(docker({"container", "ls", "--all", "--filter",
                                      "name=^" + name + "$", "--quiet"}));
  require(remaining.empty(),
          "Native task still exists; preserve ambiguous receipt");
  if (sampled) {
    auto prefix = args[0] == "verify" ? "cgroup-verify-"
                                      : "cgroup-writer-" + args.at(2) + "-";
    auto observation = resource_observation(directory, before, prefix);
    observation["args"] = args;
    seal_json(directory / ("resources-" + unique() + ".json"), observation);
  }
  fs::remove(path);
  sync_directory(results_);
  return response;
}
Json Lab::inventory() {
  Json found = {{"containers", Json::object()},
                {"volumes", Json::object()},
                {"networks", Json::object()}};
  for (const auto &kind : Args{"container", "volume", "network"}) {
    Args args{kind, "ls", "--filter",
              "label=com.docker.compose.project=" + project_, "--quiet"};
    if (kind == "container")
      args.push_back("--all");
    std::istringstream ids(successful(docker(args)));
    std::string id;
    while (ids >> id) {
      auto list = Json::parse(successful(docker({kind, "inspect", id})));
      require(list.is_array() && list.size() == 1,
              "Ambiguous native resource inspection");
      auto value = list[0];
      auto labels = kind == "container" ? value.at("Config").at("Labels")
                                        : value.at("Labels");
      require(labels.at("com.docker.compose.project") == project_,
              "Resource project changed");
      if (kind == "container") {
        require(labels.at("com.docker.compose.service") == "object-store" &&
                    labels.at("com.docker.compose.project.working_dir") ==
                        root_.string(),
                "Unowned or active project container");
        require(found["containers"].empty(), "Multiple backend containers");
        found["containers"]["object-store"] = value.at("Id");
      } else if (kind == "volume") {
        auto name = value.at("Name").get<std::string>();
        require(name == project_ + "_objects" &&
                    !value.at("CreatedAt").get<std::string>().empty(),
                "Unexpected volume ownership");
        found["volumes"][name] =
            select(value, {"Name", "CreatedAt", "Driver", "Mountpoint",
                           "Labels", "Options"});
      } else {
        auto name = value.at("Name").get<std::string>();
        require(name == project_ + "_lab", "Unexpected network ownership");
        found["networks"][name] =
            select(value, {"Name", "Id", "Created", "Driver", "Internal",
                           "Labels", "IPAM"});
      }
    }
  }
  return found;
}
void Lab::reject_collisions() {
  auto actual = inventory();
  for (const auto &value : actual)
    require(value.empty(), "Unreceipted labelled project resource");
  for (const auto &kind : Args{"volume", "network", "container"}) {
    Args args{kind, "ls", "--format",
              kind == "container" ? "{{.Names}}" : "{{.Name}}"};
    if (kind == "container")
      args.push_back("--all");
    std::istringstream rows(successful(docker(args)));
    std::string name;
    while (rows >> name)
      require(name != project_ + "_objects" && name != project_ + "_lab" &&
                  name != project_ + "-object-store-1" &&
                  name != project_ + "-task" && name != project_ + "-source",
              "Existing unlabelled resource name collides with this lab");
  }
}
void Lab::check_inventory(const Json &expected, bool allow_missing) {
  auto actual = inventory();
  for (const auto &kind : Args{"containers", "volumes", "networks"}) {
    if (!allow_missing)
      require(actual[kind] == expected.at(kind),
              "Owned native resources changed");
    for (const auto &[name, value] : actual[kind].items())
      require(expected.at(kind).contains(name) &&
                  expected.at(kind).at(name) == value,
              "Foreign or replaced project resource");
  }
  // Global network names are not unique in Docker: compare every matching ID.
  Json networks = Json::array();
  std::istringstream network_lines(
      successful(docker({"network", "ls", "--no-trunc", "--format",
                         "[{{json .ID}},{{json .Name}}]"})));
  std::string network_line;
  while (std::getline(network_lines, network_line))
    networks.push_back(Json::parse(network_line));
  check_network_names(expected.at("networks"), networks);
  for (const auto &row : networks) {
    auto name = row.at(1).get<std::string>();
    if (expected.at("networks").contains(name))
      require(actual["networks"].contains(name),
              "Unlabelled owned network name replacement");
  }
  // A volume name is unique, but label removal must still fail closed.
  std::istringstream names(
      successful(docker({"volume", "ls", "--format", "{{.Name}}"})));
  std::string name;
  while (names >> name)
    if (expected.at("volumes").contains(name))
      require(actual["volumes"].contains(name),
              "Unlabelled replacement at owned volume name");
  std::istringstream lines(
      successful(docker({"container", "ls", "--all", "--no-trunc", "--format",
                         "[{{json .ID}},{{json .Names}}]"})));
  std::string line;
  while (std::getline(lines, line)) {
    auto item = Json::parse(line);
    auto id = item.at(0).get<std::string>();
    auto names = item.at(1).get<std::string>();
    require(names != project_ + "-task" && names != project_ + "-source",
            "An unlabelled native task occupies an example-owned name");
    bool owned =
        id == expected.at("containers").at("object-store").get<std::string>();
    if (owned || names == project_ + "-object-store-1")
      require(actual["containers"].contains("object-store") &&
                  actual["containers"]["object-store"] == id,
              "Owned container ID/name replaced or lost labels");
  }
}
Json Lab::owner() {
  for (const auto &name :
       Args{"owner.json", "workload-source.sha256", "workload-image.json"})
    require(real_source(results_ / name, name),
            "Missing owned receipt: " + name);
  auto value = load(results_ / "owner.json");
  require(value.at("containers").size() == 1 &&
              value.at("volumes").size() == 1 &&
              value.at("networks").size() == 1,
          "Incomplete ownership receipt");
  check_inventory(value, false);
  return value;
}
void Lab::start() {
  bool retained = fs::exists(results_ / "owner.json");
  if (retained)
    owner();
  else {
    reject_collisions();
    if (fs::exists(results_ / "cleanup-complete.json")) {
      auto prior = load(results_ / "cleanup-complete.json");
      validate_intent(prior);
      fs::remove(results_ / "cleanup-complete.json");
      sync_directory(results_);
    }
  }
  auto manifest = materialize(root_);
  if (retained)
    require(read(results_ / "workload-source.sha256") == manifest,
            "Source changed during retained lifecycle; preserve old evidence");
  auto probe = [&](const std::string &id) {
    auto pending = results_ / "pending-tool.json";
    seal_json(pending, {{"name", project_ + "-source"}, {"role", "source"}});
    auto value = docker({"run", "--pull", "never", "--rm", "--network", "none",
                         "--name", project_ + "-source", id, "source"},
                        30);
    require(successful(docker({"container", "ls", "--all", "--filter",
                               "name=^" + project_ + "-source$", "--quiet"}))
                .empty(),
            "Source probe remains live");
    fs::remove(pending);
    sync_directory(results_);
    return value;
  };
  auto inspect_image = [&]() {
    auto result = docker({"image", "inspect", image_, "--format", "{{.Id}}"});
    return result.code == 0 ? successful(result) : std::string{};
  };
  std::string id;
  if (retained) {
    auto receipt = load(results_ / "workload-image.json");
    require(receipt.at("manifest_sha256") == sha256(manifest),
            "Retained image/source proof mismatch");
    id = immutable_image(receipt);
  } else
    id = inspect_image();
  Result cached{-1, "", ""};
  if (!id.empty()) {
    immutable_image({{"id", id}});
    cached = probe(id);
  }
  if (!retained && (cached.code != 0 || cached.out != manifest)) {
    compose({"build", "verifier"});
    id = inspect_image();
    immutable_image({{"id", id}});
    cached = probe(id);
  }
  require(cached.code == 0 && cached.out == manifest,
          "Immutable workload image source differs from local Docker context");
  Json image_receipt = {{"id", id}, {"manifest_sha256", sha256(manifest)}};
  successful(docker({"pull", backend_image}, 300));
  if (!retained) {
    seal_json(results_ / "setup-pending.json",
              {{"project", project_}, {"action", "create object-store"}});
    compose({"create", "object-store"});
    auto owned = inventory();
    require(owned["containers"].size() == 1 && owned["volumes"].size() == 1 &&
                owned["networks"].size() == 1,
            "Incomplete native ownership");
    seal_json(results_ / "owner.json", owned);
    seal(results_ / "workload-source.sha256", manifest);
    seal_json(results_ / "workload-image.json", image_receipt);
  }
  compose({"up", "--detach", "--wait", "object-store"});
  owner();
  if (fs::exists(results_ / "setup-pending.json")) {
    fs::remove(results_ / "setup-pending.json");
    sync_directory(results_);
  }
}
void Lab::up() {
  owner();
  real_source(results_ / "case", "case");
  if (fs::exists(results_ / "case")) {
    verify();
    return;
  }
  if (fs::exists(results_ / "cases"))
    tree_hashes(results_ / "cases");
  require(!fs::exists(results_ / "cases") || fs::is_empty(results_ / "cases"),
          "Unreceipted corpus exists; do not reset/replay");
  for (const auto &statement :
       Args{"fs.configure -locationPrefix=/buckets/slatedb-lab "
            "-replication=000 -fsync=true -volumeGrowthCount=1 -apply",
            "s3.bucket.create -name=slatedb-lab -owner=slatedb-lab"}) {
    seal_json(results_ / "pending-tool.json",
              {{"role", "bucket configuration"}, {"statement", statement}});
    compose({"exec", "-T", "object-store", "weed", "shell",
             "-master=object-store:9333", "-filer=object-store:8888"},
            statement + "\n");
    fs::remove(results_ / "pending-tool.json");
    sync_directory(results_);
  }
  auto run = tool({"init", "100", "1024", "10"});
  run_name(run);
  seal(results_ / "case", run);
  tool({"writer", run, "a"});
  verify();
}
std::string Lab::verify() {
  owner();
  require(real_source(results_ / "case", "case"), "Missing owned case pointer");
  auto run = read(results_ / "case");
  run_name(run);
  tree_hashes(results_ / "cases");
  auto dir = results_ / "cases" / run;
  complete(run, load(dir / "fixture.json"), load(dir / "done-a.json"));
  auto prior = verification_files(dir);
  auto hash = witness(dir);
  auto response = Json::parse(tool({"verify", run}));
  exact(response);
  auto after = verification_files(dir);
  std::vector<std::string> fresh;
  std::set_difference(after.begin(), after.end(), prior.begin(), prior.end(),
                      std::back_inserter(fresh));
  require(fresh.size() == 1 && load(dir / fresh[0]) == response,
          "Verifier did not publish exactly one matching fresh receipt");
  require(hash == witness(dir),
          "Source witnesses changed during exact verification");
  return hash;
}
static const Args source_names{"cases",
                               "case",
                               "owner.json",
                               "workload-source.sha256",
                               "workload-image.json",
                               "verified-teardown"};
static fs::path archive_source(const fs::path &results, const Json &intent,
                               const std::string &name) {
  auto current = results / name,
       archived =
           results / "retired" / intent.at("archive").get<std::string>() / name;
  bool active_present = real_source(current, name),
       archived_present = real_source(archived, name);
  require(active_present != archived_present,
          "Missing or duplicated archive source " + name);
  return active_present ? current : archived;
}
static void validate_archive_entries(const fs::path &archive) {
  real_path(archive);
  static const std::regex staging(R"(^\.controller-[0-9]+-[0-9]+-[0-9]+$)");
  for (const auto &entry : fs::directory_iterator(archive)) {
    auto name = entry.path().filename().string();
    auto kind = entry.symlink_status();
    bool known = name == "archive-owner.json" || name == "report.json" ||
                 std::find(source_names.begin(), source_names.end(), name) !=
                     source_names.end();
    // Only our exact private publication spelling is tolerated after
    // interruption. Its bytes remain untouched and can never qualify as
    // evidence or a report.
    require(known || std::regex_match(name, staging),
            "Foreign archive content");
    require(name == "cases" ? fs::is_directory(kind)
                            : fs::is_regular_file(kind),
            "Archive entry must have its real owned type (no links): " + name);
  }
}
void Lab::validate_intent(const Json &intent) {
  auto name = intent.at("archive").get<std::string>();
  require(!name.empty() &&
              name.find_first_not_of("0123456789-") == std::string::npos,
          "Invalid archive identity");
  auto archive = results_ / "retired" / name;
  require(fs::is_directory(fs::symlink_status(archive)) &&
              fs::is_regular_file(
                  fs::symlink_status(archive / "archive-owner.json")) &&
              load(archive / "archive-owner.json") == intent,
          "Archive owner mismatch");
  validate_archive_entries(archive);
  for (const auto &source : source_names)
    archive_source(results_, intent, source);
  auto run = read(archive_source(results_, intent, "case"));
  run_name(run);
  require(run == intent.at("run").get<std::string>(), "Archived case changed");
  auto dir = archive_source(results_, intent, "cases") / run;
  require(tree_hashes(archive_source(results_, intent, "cases")) ==
              intent.at("case_files"),
          "Archived case evidence changed");
  complete(run, load(dir / "fixture.json"), load(dir / "done-a.json"));
  require(load(archive_source(results_, intent, "workload-image.json")) ==
              intent.at("workload_image"),
          "Archived image proof changed");
  immutable_image(intent.at("workload_image"));
  require(witness(dir) == intent.at("proof").get<std::string>() &&
              read(archive_source(results_, intent, "verified-teardown")) ==
                  intent.at("proof").get<std::string>(),
          "Archived witness changed");
  require(load(archive_source(results_, intent, "owner.json")) ==
              intent.at("ownership"),
          "Archived ownership changed");
  require(
      file_hash(archive_source(results_, intent, "workload-source.sha256")) ==
          intent.at("workload_source_sha256").get<std::string>(),
      "Archived source manifest changed");
}
void archive_files(const fs::path &results, const Json &intent) {
  auto archive = results / "retired" / intent.at("archive").get<std::string>();
  require(fs::is_directory(fs::symlink_status(archive)) &&
              fs::is_regular_file(
                  fs::symlink_status(archive / "archive-owner.json")) &&
              load(archive / "archive-owner.json") == intent,
          "Archive is not owned by this cleanup");
  validate_archive_entries(archive);
  for (const auto &name : source_names)
    archive_source(results, intent, name);
  for (const auto &name : source_names) {
    auto source = archive_source(results, intent, name);
    if (source == results / name) {
      fs::rename(source, archive / name);
      sync_directory(archive);
      sync_directory(results);
    }
  }
}
void reserve_cleanup(const fs::path &results, const Json &intent) {
  auto name = intent.at("archive").get<std::string>();
  require(!name.empty() &&
              name.find_first_not_of("0123456789-") == std::string::npos,
          "Invalid archive identity");
  auto pending = results / "teardown.json";
  auto archive = results / "retired" / name;
  real_path(archive, true);
  if (!fs::exists(pending))
    require(!fs::exists(archive), "Archive collision before cleanup intent");
  // The full reservation must survive before either archive mkdir or owner
  // publication, so every later cutpoint can resume the same identity.
  seal_json(pending, intent);
  fs::create_directories(archive.parent_path());
  if (!fs::exists(archive)) {
    require(::mkdir(archive.c_str(), 0700) == 0,
            "Cannot reserve private archive");
    sync_directory(archive.parent_path());
  }
  require(fs::is_directory(fs::symlink_status(archive)),
          "Invalid archive type");
  validate_archive_entries(archive);
  seal_json(archive / "archive-owner.json", intent);
}
void Lab::finish(const Json &intent) {
  validate_intent(intent);
  auto archive = results_ / "retired" / intent.at("archive").get<std::string>();
  archive_files(results_, intent);
  validate_intent(intent);
  Json report = {
      {"slatedb", "0.18.1"},
      {"shape", "single writer over one local SeaweedFS"},
      {"keys", 100},
      {"value_bytes", 1024},
      {"correctness", "all acknowledged bodies exactly verified"},
      {"benchmarked", false},
      {"cleaned", true},
      {"controller", "C++"},
      {"compose_project", project_},
      {"run", intent.at("run")},
      {"source_sha256", intent.at("proof")},
      {"workload_source_sha256", intent.at("workload_source_sha256")},
      {"workload_image", intent.at("workload_image")},
      {"evidence_archive", archive.lexically_relative(root_).string()}};
  report["resource_capture_observations"] =
      resource_summary(archive / "cases", intent.at("run").get<std::string>(),
                       intent.at("case_files"));
  report["resource_coverage"] = {
      {"scope",
       "Correctness-only smoke; holistic benchmark evidence incomplete"},
      {"retained_diagnostics",
       "Actual per-invocation cgroup capture presence/count and unavailable "
       "fields are recorded separately; available native snapshots and "
       "writer/read latencies are retained, never summed"},
      {"unmeasured",
       Args{"backend CPU/memory", "backend disk read/write bytes and IOPS",
            "backend disk usage", "network traffic", "data compression ratio"}},
      {"reason",
       "Minimal 100-key migration verification, not a performance campaign; "
       "configured limits and Lz4 settings are not measurements"}};
  seal_json(archive / "report.json", report);
  replace(results_ / "SMOKE.json", report.dump(2) + "\n");
  replace(results_ / "cleanup-complete.json", intent.dump(2) + "\n");
  if (fs::exists(results_ / "teardown.json")) {
    fs::remove(results_ / "teardown.json");
    sync_directory(results_);
  }
}
void Lab::destroy() {
  auto pending = results_ / "teardown.json";
  if (!fs::exists(pending) && fs::exists(results_ / "cleanup-complete.json")) {
    auto completed = load(results_ / "cleanup-complete.json");
    check_inventory(completed.at("ownership"), true);
    reject_collisions();
    finish(completed);
    return;
  }
  Json intent;
  if (fs::exists(pending))
    intent = load(pending);
  else {
    for (const auto &name : source_names)
      require(real_source(results_ / name, name),
              "Missing cleanup source: " + name);
    auto owned = owner();
    auto proof = verify();
    require(read(results_ / "verified-teardown") == proof,
            "Missing unchanged teardown witness");
    intent = {{"archive", unique()},
              {"proof", proof},
              {"ownership", owned},
              {"run", read(results_ / "case")},
              {"workload_source_sha256",
               file_hash(results_ / "workload-source.sha256")},
              {"case_files", tree_hashes(results_ / "cases")},
              {"workload_image", load(results_ / "workload-image.json")}};
  }
  reserve_cleanup(results_, intent);
  validate_intent(intent);
  auto owned = intent.at("ownership");
  check_inventory(owned, true);
  auto remaining = inventory();
  for (const auto &[role, id] : remaining["containers"].items()) {
    (void)role;
    check_inventory(owned, true);
    successful(docker({"container", "rm", "--force", id.get<std::string>()}));
  }
  for (const auto &[name, identity] : remaining["networks"].items()) {
    (void)name;
    check_inventory(owned, true);
    successful(docker({"network", "rm", identity.at("Id").get<std::string>()}));
  }
  for (const auto &[name, identity] : remaining["volumes"].items()) {
    (void)identity;
    check_inventory(owned, true);
    successful(docker({"volume", "rm", name}));
  }
  check_inventory(owned, true);
  reject_collisions();
  finish(intent);
}
void Lab::run(const std::string &action) {
  require(!fs::exists(results_ / "pending-tool.json"),
          "Ambiguous native task; inspect its receipt/task/journals before "
          "manual reconciliation");
  require(!fs::exists(results_ / "setup-pending.json"),
          "Interrupted initial setup requires manual ownership reconciliation");
  require(action == "docker-down" || !fs::exists(results_ / "teardown.json"),
          "Finish pending docker-down before any workload or setup");
  if (action == "docker-up")
    start();
  else if (action == "up")
    up();
  else if (action == "test")
    verify();
  else if (action == "down")
    seal(results_ / "verified-teardown", verify());
  else if (action == "docker-down")
    destroy();
  else if (action == "status") {
    owner();
    std::cout << compose({"ps", "--all"}) << '\n';
  } else
    throw std::runtime_error("Unknown lifecycle action");
}
} // namespace slate
