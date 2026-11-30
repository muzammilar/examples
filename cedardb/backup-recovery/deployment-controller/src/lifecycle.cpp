#include "cedar.hpp"
#include "ownership.hpp"
#include <algorithm>
#include <iostream>
#include <sstream>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <unistd.h>
namespace cedar {
static Json frozen_files(const fs::path &root) {
  require(fs::is_directory(fs::symlink_status(root)),
          "Evidence case must be a real directory");
  Json files = Json::object();
  for (const auto &entry : fs::recursive_directory_iterator(root)) {
    auto status = entry.symlink_status();
    require(fs::is_directory(status) || fs::is_regular_file(status),
            "Evidence tree contains non-regular entry");
    if (fs::is_regular_file(status))
      files[entry.path().lexically_relative(root).generic_string()] =
          file_hash(entry.path());
  }
  return files;
}
Json build_inputs(const fs::path &root) {
  Json hashes = Json::object();
  for (const auto &name :
       Args{"Dockerfile", "go.mod", "go.sum", "main.go", "analytics.go",
            "mutable.go", "analytics_test.go", "mutable_test.go",
            "process_test.go"})
    regular_file(root / "orders-workload" / name);
  regular_file(root / "postgres-initdb/10-backup-auth.sh");
  for (const auto &tree : Args{"orders-workload", "postgres-initdb"}) {
    auto files = frozen_files(root / tree);
    for (const auto &[name, hash] : files.items())
      hashes[(fs::path(tree) / name).generic_string()] = hash;
  }
  hashes["docker-compose.yml"] = file_hash(root / "docker-compose.yml");
  return hashes;
}
void Lab::destructive_cleanup() {
  auto pending = results / "teardown-intent.json";
  Json intent;
  if (fs::exists(pending))
    intent = load(pending);
  else {
    guard_ready();
    auto owner = load(results / "ownership.json");
    auto lab = load(results / "lab.json");
    require(lab.at("phase") == "ready",
            "Only a reconciled ready fixture may be destroyed");
    for (const auto &backend : backends) {
      auto item = container(backend);
      require(item.at("State").at("Running") == false &&
                  item.at("State").at("ExitCode") == 0,
              "Run make down to verify and cleanly stop databases first");
    }
    require(fs::exists(results / "pre-down-proof.json"),
            "Missing full pre-shutdown verification");
    auto proof = load(results / "pre-down-proof.json");
    require(proof.at("generation") == lab.at("generation"),
            "Shutdown proof generation differs");
    auto files = proof.at("files");
    files["pre-down-proof.json"] = file_hash(results / "pre-down-proof.json");
    for (const auto &[name, hash] : files.items())
      require(file_hash(results / name) == hash.get<std::string>(),
              "Witness changed after shutdown verification");
    mutable_workload::verify_archives(*this);
    auto resources = inventory();
    ensure_inventory(owner.at("resources"), false);
    auto archive =
        results / "archives" / owner.at("identity").get<std::string>();
    directory(archive.parent_path());
    require(fs::symlink_status(archive).type() == fs::file_type::not_found,
            "Archive name already exists; never adopt an unrelated directory");
    auto identity = unique();
    intent = {{"identity", identity},
              {"root", root.string()},
              {"project", project},
              {"endpoint", endpoint},
              {"owner", owner},
              {"lab", lab},
              {"resources", resources},
              {"files", files},
              {"archive", archive.string()}};
    seal(pending, intent.dump(2) + "\n");
  }
  require(intent.at("root") == root.string() &&
              intent.at("project") == project &&
              intent.at("endpoint") == endpoint,
          "Teardown intent belongs elsewhere");
  // Older controllers could seal a successful shutdown proof despite an
  // actor mismatch. Unchanged witness hashes do not make that proof correct.
  // Recheck the offline history on every cleanup attempt, including retries.
  const auto current_lab = load(results / "lab.json");
  require(current_lab.at("generation") == intent.at("lab").at("generation") &&
              current_lab.at("rows") == intent.at("lab").at("rows"),
          "Cleanup history contract differs from reserved generation");
  for (const auto &backend : backends) {
    histories(backend);
    read_history(backend);
  }
  auto archive = fs::path(intent.at("archive").get<std::string>());
  require(archive.parent_path() == results / "archives" &&
              archive.filename() ==
                  intent.at("owner").at("identity").get<std::string>(),
          "Invalid reserved archive destination");
  directory(archive.parent_path());
  // The durable intent reserves an absent name before this first archive
  // mutation. An interrupted mkdir/seal resumes only this private, finite
  // expected shape.
  if (::mkdir(archive.c_str(), 0700) == 0)
    sync_directory(archive.parent_path());
  else
    require(errno == EEXIST, "Cannot initialize reserved archive");
  struct stat archive_stat{};
  require(::lstat(archive.c_str(), &archive_stat) == 0 &&
              S_ISDIR(archive_stat.st_mode) &&
              archive_stat.st_uid == ::getuid() &&
              (archive_stat.st_mode & 0777) == 0700,
          "Reserved archive must be a private real owned directory");
  const std::set<std::string> archive_names{
      "archive-owner.json", "original-lab.json", "ownership.json",
      "completed.json", "teardown-intent.json"};
  for (const auto &entry : fs::directory_iterator(archive)) {
    auto name = entry.path().filename().string();
    const std::string prefix = ".controller-";
    bool staging = name.starts_with(prefix) &&
                   name.size() == prefix.size() + 32 &&
                   name.find_first_not_of("0123456789abcdef", prefix.size()) ==
                       std::string::npos;
    require(fs::is_regular_file(entry.symlink_status()) &&
                (archive_names.contains(name) || staging),
            "Archive contains unrelated/non-regular evidence");
    if (staging) {
      struct stat state{};
      require(::lstat(entry.path().c_str(), &state) == 0 &&
                  state.st_uid == ::getuid() && (state.st_mode & 0777) == 0600,
              "Archive staging ownership differs");
    }
  }
  seal(archive / "archive-owner.json",
       Json({{"identity", intent.at("identity")},
             {"root", root.string()},
             {"project", project}})
               .dump(2) +
           "\n");
  seal(archive / "original-lab.json", intent.at("lab").dump(2) + "\n");
  seal(archive / "ownership.json", intent.at("owner").dump(2) + "\n");
  for (const auto &[name, hash] : intent.at("files").items()) {
    auto relative = fs::path(name);
    require(
        !relative.is_absolute() && relative.lexically_normal() == relative &&
            std::find(relative.begin(), relative.end(), "..") == relative.end(),
        "Teardown witness path escaped owned results");
    require(file_hash(results / name) == hash.get<std::string>(),
            "Reserved witness missing/changed before deletion: " + name);
  }
  ensure_inventory(intent.at("resources"), true);
  for (const auto &item : intent.at("resources").at("containers")) {
    auto id = item.at("Id").get<std::string>();
    auto answer = process.run({"docker", "container", "inspect", id},
                              std::chrono::seconds(15));
    if (answer.code == 0) {
      auto current = inspect(id);
      require(current.at("State").at("Running") == false,
              "Cannot delete a running resource");
      run({"docker", "container", "rm", id}, {}, 30);
    } else
      require(absent("container", id), "Cannot prove container absent");
  }
  for (const auto &item : intent.at("resources").at("volumes")) {
    auto name = item.at("Name").get<std::string>();
    auto answer = process.run({"docker", "volume", "inspect", name},
                              std::chrono::seconds(15));
    if (answer.code == 0) {
      require(volume_identity(Json::parse(answer.out)[0]) ==
                  volume_identity(item),
              "Refuse replacement volume");
      run({"docker", "volume", "rm", name}, {}, 30);
    } else
      require(absent("volume", name), "Cannot prove volume absent");
  }
  for (const auto &item : intent.at("resources").at("networks")) {
    auto id = item.at("Id").get<std::string>();
    auto answer = process.run({"docker", "network", "inspect", id},
                              std::chrono::seconds(15));
    if (answer.code == 0)
      run({"docker", "network", "rm", id}, {}, 30);
    else
      require(absent("network", id), "Cannot prove network absent");
  }
  ensure_inventory(intent.at("resources"), true);
  auto remaining = inventory();
  for (const auto &items : remaining)
    require(items.empty(), "Owned resources remain after destruction");
  auto state = intent.at("lab");
  state["phase"] = "destroyed";
  save(results / "lab.json", state);
  save(archive / "completed.json", {{"intent_sha256", file_hash(pending)},
                                    {"completed_ns", now_ns()},
                                    {"resources_absent", true}});
  seal(archive / "teardown-intent.json", read(pending));
  if (fs::exists(results / "ownership.json")) {
    require(load(results / "ownership.json") == intent.at("owner"),
            "Ownership changed during finalization");
    fs::remove(results / "ownership.json");
  }
  fs::remove(pending);
  sync_directory(results);
}
void Lab::action(const std::string &action) {
  directory(results / "tasks");
  if (action == "status") {
    auto value = inventory();
    value["pending_teardown"] = fs::exists(results / "teardown-intent.json");
    std::cout << value.dump(2) << '\n';
    return;
  }
  if (action == "docker-down") {
    if (!fs::exists(results / "ownership.json") &&
        !fs::exists(results / "teardown-intent.json")) {
      auto items = inventory();
      for (const auto &value : items)
        require(value.empty(), "Unreceipted resources exist");
      require(fs::exists(results / "lab.json") &&
                  load(results / "lab.json").value("phase", "") == "destroyed",
              "No completed lifecycle receipt");
      return;
    }
    destructive_cleanup();
    return;
  }
  require(!fs::exists(results / "teardown-intent.json"),
          "Cleanup pending; only cleanup/status/report permitted");
  if (action == "docker-up") {
    if (fs::exists(results / "ownership.json")) {
      guard_ready();
      auto owner = load(results / "ownership.json");
      require(owner.at("build_inputs") == build_inputs(root),
              "Application/deployment inputs changed from built immutable "
              "image; finish owned lifecycle first");
      compose({"up", "--detach", "--wait", "cedar", "postgres"});
      return;
    }
    require(
        !fs::exists(results / "bootstrap-intent.json"),
        "Interrupted infrastructure creation: inspect original intent/names "
        "and resources manually; no automatic adoption or replay");
    auto before = inventory();
    for (const auto &items : before)
      require(items.empty(), "Unknown resources already use this project");
    for (const auto &name :
         {project + "_cedar-data", project + "_postgres-data",
          project + "_backups"}) {
      auto probe = process.run({"docker", "volume", "inspect", name},
                               std::chrono::seconds(15));
      require(probe.code != 0 && absent("volume", name),
              "Fresh-start volume name collision");
    }
    auto networks =
        run({"docker", "network", "ls", "--filter",
             "name=^" + project + "_default$", "--format", "{{json .}}"},
            {}, 15);
    require(networks.empty(), "Fresh-start network name collision");
    for (const auto &service : backends) {
      auto probe = process.run(
          {"docker", "container", "inspect", project + "-" + service + "-1"},
          std::chrono::seconds(15));
      require(probe.code != 0 &&
                  absent("container", project + "-" + service + "-1"),
              "Fresh-start container name collision");
    }
    auto inputs = build_inputs(root);
    seal(results / "bootstrap-intent.json", Json({{"project", project},
                                                  {"root", root.string()},
                                                  {"endpoint", endpoint},
                                                  {"build_inputs", inputs}})
                                                    .dump(2) +
                                                "\n");
    compose({"build", "orders-workload", "postgres-backup"}, {}, 600);
    require(inputs == build_inputs(root),
            "Build inputs changed during image build");
    auto image = Json::parse(run(
        {"docker", "image", "inspect", project + "-orders:dev"}))[0]
                     .at("Id");
    auto backup = Json::parse(run(
        {"docker", "image", "inspect", project + "-backup:dev"}))[0]
                      .at("Id");
    Env images = {{"CEDAR_LAB_WORKLOAD_IMAGE", image},
                  {"CEDAR_LAB_BACKUP_IMAGE", backup}};
    compose({"up", "--detach", "--wait", "cedar", "postgres"}, images);
    Json owner = {{"identity", unique()},
                  {"project", project},
                  {"root", root.string()},
                  {"endpoint", endpoint},
                  {"resources", inventory()},
                  {"workload_image", image},
                  {"backup_image", backup},
                  {"build_inputs", inputs},
                  {"source_sha256", source_hashes(root)}};
    seal(results / "ownership.json", owner.dump(2) + "\n");
    Json header = {
        {"created_ns", now_ns()},
        {"contract", load(root / "config/contract.json")},
        {"contract_sha256", file_hash(root / "config/contract.json")},
        {"docker_info",
         Json::parse(run({"docker", "info", "--format", "{{json .}}"}))},
        {"source_sha256", source_hashes(root)},
        {"project", project},
        {"endpoint", endpoint},
        {"workload_image", image},
        {"backup_image", backup},
        {"client_rate", bounded_setting("RATE", 50, 1, 1000)},
        {"disk_class", "Docker Desktop virtual block storage; physical "
                       "cache/IOPS not independently qualified"},
        {"topology", "One Docker VM. DB4CPU/6GiB; each actor1CPU/512MiB. No "
                     "independent-host durability claim."}};
    struct utsname host{};
    require(::uname(&host) == 0, "Cannot capture host identity");
    header["host"] = Json::array({host.sysname, host.nodename, host.release,
                                  host.version, host.machine});
    header["source_revision"] =
        "unavailable; content-addressed source manifest is authoritative";
    header["kubernetes"] = "not applicable";
    auto co_tenancy = json_lines(run(
        {"docker", "ps", "--format",
         R"({"id":{{json .ID}},"name":{{json .Names}},"image":{{json .Image}},"status":{{json .Status}}})"},
        {}, 15));
    header["co_tenancy"] = Json::array();
    for (const auto &container : co_tenancy)
      if (!container.at("name").get<std::string>().starts_with(project + "-"))
        header["co_tenancy"].push_back(container);
    header["timing_scope"] = "Shared-VM functional/recovery diagnostics; no "
                             "uncontended performance ranking.";
    header["effective_compose"] =
        Json::parse(compose({"config", "--format", "json"}));
    require(header["effective_compose"]
                    .at("networks")
                    .at("default")
                    .at("internal") == true,
            "Effective runtime network must be internal");
    for (const auto &backend : backends) {
      header["versions"][backend] = app(backend, {"sql", "SELECT version()"});
      header["images_and_limits"][backend] = container(backend);
      const auto &limits =
          header["images_and_limits"][backend].at("HostConfig");
      require(limits.at("NanoCpus") == 4000000000LL &&
                  limits.at("Memory") == 6LL * 1024 * 1024 * 1024 &&
                  limits.at("MemorySwap") == 6LL * 1024 * 1024 * 1024,
              "Effective database resource budget differs");
    }
    save(results / ("environment-" + unique() + ".json"), header);
    seal(results / ("bootstrap-completed-" +
                    owner.at("identity").get<std::string>() + ".json"),
         read(results / "bootstrap-intent.json"));
    fs::remove(results / "bootstrap-intent.json");
    sync_directory(results);
    return;
  }
  guard_ready();
  if (action == "up") {
    setup();
    return;
  }
  if (action == "test") {
    for (const auto &backend : backends)
      std::cout << backend << ' ' << reconcile(backend).dump() << '\n';
    driver_checks();
    return;
  }
  if (action == "down") {
    Json proof = Json::object();
    for (const auto &backend : backends)
      proof[backend] = reconcile(backend);
    mutable_workload::verify_archives(*this);
    auto lab = load(results / "lab.json");
    Json files = Json::object();
    auto generation = lab.at("generation").get<std::string>();
    if (fs::exists(results / "histories"))
      for (const auto &entry : fs::directory_iterator(results / "histories")) {
        auto meta = entry.path() / "meta.json";
        if (fs::exists(meta) &&
            load(meta).value("generation", "initial") == generation) {
          auto hashes = frozen_files(entry.path());
          for (const auto &[name, hash] : hashes.items())
            files[(entry.path().lexically_relative(results) / name)
                      .generic_string()] = hash;
        }
      }
    if (fs::exists(results / "mutable"))
      for (const auto &entry : fs::directory_iterator(results / "mutable")) {
        auto config = entry.path() / "config.json";
        if (fs::exists(config) && load(config).at("generation") == generation) {
          auto hashes = frozen_files(entry.path());
          for (const auto &[name, hash] : hashes.items())
            files[(entry.path().lexically_relative(results) / name)
                      .generic_string()] = hash;
        }
      }
    save(results / "pre-down-proof.json", {{"generation", generation},
                                           {"verified", proof},
                                           {"files", files},
                                           {"created_ns", now_ns()}});
    for (const auto &backend : backends) {
      auto item = container(backend);
      if (item.at("State").at("Running") == true)
        run({"docker", "stop", "--time", "60", item.at("Id")}, {}, 75);
      auto stopped = container(backend);
      require(stopped.at("State").at("Running") == false &&
                  stopped.at("State").at("ExitCode") == 0,
              "Owned DB did not stop cleanly");
    }
    return;
  }
  if (action == "cli") {
    std::cout
        << app("cedar", {"sql", setting("SQL", "SELECT version()")}).dump(2)
        << '\n';
    return;
  }
  if (action == "graceful" || action == "crash" || action == "backup" ||
      action == "test-production") {
    Args actions = action == "test-production"
                       ? Args{"graceful", "crash", "backup"}
                       : Args{action};
    for (const auto &a : actions)
      for (const auto &backend : backends)
        exercise(backend, a);
    return;
  }
  throw std::runtime_error("Unknown lifecycle action: " + action);
}
} // namespace cedar
