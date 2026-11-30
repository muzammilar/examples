#include "cedar.hpp"
#include "ownership.hpp"
#include <atomic>
#include <csignal>
#include <cstring>
#include <fstream>
#include <iostream>
#include <random>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>
using namespace cedar;
static void rejects(const std::function<void()> &call) {
  bool failed = false;
  try {
    call();
  } catch (const std::exception &) {
    failed = true;
  }
  require(failed, "Negative control unexpectedly passed");
}
static void analytics_spool(const fs::path &fixture) {
  const auto spool = fixture / "analytics-spool";
  directory(spool);
  const auto source = spool / "sample.jsonl";
  const auto published = spool / "analytics.log";
  const std::string line = "{}" + std::string(8189, ' ') + '\n';
  constexpr int lines = 4096;
  std::ofstream out(source, std::ios::binary);
  for (int i = 0; i < lines; ++i)
    out << line;
  out.close();
  require(bool(out), "Cannot generate analytics capture fixture");
  Process child(spool);
  const Args print_log{"/bin/cat", source.string()};
  const auto timeout = std::chrono::seconds(10);
  rejects([&] { child.run(print_log, timeout); });
  auto capture = child.capture(print_log, timeout, analytics_capture_limit);
  require(capture.code == 0 && fs::file_size(capture.out) == line.size() * lines,
          "Analytics capture must preserve the complete 32 MiB spool");
  publish_capture(capture.out, published);
  require(file_hash(source) == file_hash(published) &&
              fs::status(published).permissions() ==
                  (fs::perms::owner_read | fs::perms::owner_write) &&
              journal(published, false, analytics_capture_limit).size() == lines,
          "Analytics spool publication or streamed parsing lost records");
  fs::remove_all(spool);
}

static int fake_docker(int argc, char **argv) {
  auto home = fs::path(setting("CEDAR_FAKE_ROOT"));
  Args args;
  for (int i = 1; i < argc; ++i)
    args.emplace_back(argv[i]);
  std::ofstream log(home / "calls.jsonl", std::ios::app);
  log << Json(args).dump() << '\n';
  log.close();
  auto answers = load(home / "answers.json");
  auto key = Json(args).dump();
  if (answers.contains(key)) {
    auto value = answers.at(key);
    std::cout << value.value("out", "");
    std::cerr << value.value("err", "");
    return value.value("code", 0);
  }
  if (args.size() > 1 && args[1] == "ls")
    return 0;
  if (args.size() == 3 && args[1] == "inspect") {
    std::cout << "[]\n";
    if (args[0] == "volume")
      std::cerr << "Error response from daemon: get " << args[2]
                << ": no such volume\n";
    else if (args[0] == "network")
      std::cerr << "Error response from daemon: network " << args[2]
                << " not found\n";
    else if (args[0] == "container")
      std::cerr << "Error: No such container: " << args[2] << '\n';
    else
      return 2;
    return 1;
  }
  std::cerr << "Unsupported fake command\n";
  return 2;
}
class EnvGuard {
  std::string key_;
  const char *prior_;
  std::string saved_;

public:
  EnvGuard(std::string key, const std::string &value)
      : key_(std::move(key)), prior_(std::getenv(key_.c_str())),
        saved_(prior_ ? prior_ : "") {
    require(setenv(key_.c_str(), value.c_str(), 1) == 0, "Test env setup");
  }
  ~EnvGuard() {
    if (prior_)
      setenv(key_.c_str(), saved_.c_str(), 1);
    else
      unsetenv(key_.c_str());
  }
};
static void native_guards(const fs::path &fixture, const fs::path &executable) {
  auto home = fixture / "fake-daemon";
  directory(home / "bin");
  fs::create_symlink(executable, home / "bin/docker");
  save(home / "answers.json", Json::object());
  {
    EnvGuard remote("DOCKER_HOST", "tcp://remote.invalid:2375");
    rejects([&] { Lab lab(home); });
    require(!fs::exists(home / "calls.jsonl"),
            "Remote endpoint rejected before native call");
  }
  {
    EnvGuard rate("RATE", "1001");
    rejects([&] { Lab lab(home, false); });
    require(!fs::exists(home / "calls.jsonl"),
            "Native workload bounds rejected before any daemon call");
  }
  Lab lab(home, false);
  lab.endpoint = "unix:///isolated-test-double";
  lab.process.environment["DOCKER_HOST"] = lab.endpoint;
  lab.process.environment["PATH"] =
      (home / "bin").string() + ":" + setting("PATH");
  lab.process.environment["CEDAR_FAKE_ROOT"] = home.string();
  directory(lab.results / "tasks");
  directory(home / "orders-workload");
  for (const auto &name :
       Args{"Dockerfile", "go.mod", "go.sum", "main.go", "analytics.go",
            "mutable.go", "analytics_test.go", "mutable_test.go",
            "process_test.go"})
    replace(home / "orders-workload" / name, "fixture build input\n");
  replace(home / "postgres-initdb/10-backup-auth.sh", "fixture initializer\n");
  replace(home / "docker-compose.yml", "services: {}\n");
  {
    EnvGuard compose_file("COMPOSE_FILE", "/not-this-example.yml");
    EnvGuard workload_image("CEDAR_LAB_WORKLOAD_IMAGE", "foreign:tag");
    Process isolated(home);
    require(!isolated.environment.contains("COMPOSE_FILE") &&
                !isolated.environment.contains("CEDAR_LAB_WORKLOAD_IMAGE"),
            "Inherited Compose and lab controls are removed");
  }
  Args compose_args{"compose",
                    "--file",
                    (home / "docker-compose.yml").string(),
                    "--project-directory",
                    home.string(),
                    "--env-file",
                    "/dev/null",
                    "--project-name",
                    lab.project,
                    "ps"};
  save(home / "answers.json", Json{{Json(compose_args).dump(), {{"out", ""}}}});
  lab.compose({"ps"});
  require(
      journal(home / "calls.jsonl").back() == Json(compose_args),
      "Compose deployment, project directory and dotenv are explicitly pinned");
  rejects([&] { lab.compose({"ps"}, {{"COMPOSE_FILE", "foreign"}}); });
  save(home / "answers.json", Json::object());
  // These are actual Docker absence wordings, not one artificial shared error.
  for (const auto &kind : Args{"volume", "container", "network"}) {
    auto name = lab.project + "-missing";
    auto probe = lab.process.run({"docker", kind, "inspect", name},
                                 std::chrono::seconds(15));
    require(probe.code == 1 && probe.out == "[]\n",
            "Realistic native inspect failure fixture");
    require(probe.err.find(kind == "volume" ? ": no such volume"
                           : kind == "network"
                               ? " not found"
                               : "No such container:") != std::string::npos,
            "Resource-specific native failure wording is preserved");
    require(lab.absent(kind, name),
            "Successful exact enumeration proves absence after failed inspect");
  }
  const std::string container_format =
      R"({"id":{{json .ID}},"name":{{json .Names}}})";
  Args container_list{"container",  "ls",       "--all",
                      "--no-trunc", "--format", container_format};
  const std::string network_format =
      R"({"id":{{json .ID}},"name":{{json .Name}}})";
  Args network_list{"network", "ls", "--no-trunc", "--format", network_format};
  Args volume_list{"volume", "ls", "--format", R"({"name":{{json .Name}}})"};
  auto target = lab.project + "-target";
  const std::string full_id(64, 'a');
  Json enumeration = Json::object();
  enumeration[Json(volume_list).dump()] = {
      {"out", Json({{"name", target}}).dump() + "\n"}};
  enumeration[Json(container_list).dump()] = {
      {"out", Json({{"id", full_id}, {"name", target}}).dump() + "\n"}};
  enumeration[Json(network_list).dump()] = {
      {"out", Json({{"id", full_id}, {"name", target}}).dump() + "\n"}};
  save(home / "answers.json", enumeration);
  require(!lab.absent("volume", target) && !lab.absent("container", target) &&
              !lab.absent("container", "/" + target) &&
              !lab.absent("container", full_id) &&
              !lab.absent("network", target) && !lab.absent("network", full_id),
          "An unlabelled matching name or full ID is never absent");
  require(lab.absent("volume", target + "-different"),
          "Enumeration uses exact names, not substrings");
  for (const auto &bad_id : Args{"", "aaaaaaaaaaaa", std::string(64, 'z')}) {
    enumeration[Json(network_list).dump()] = {
        {"out", Json({{"id", bad_id}, {"name", "unrelated"}}).dump() + "\n"}};
    save(home / "answers.json", enumeration);
    rejects([&] { lab.absent("network", target); });
  }
  auto duplicated =
      Json({{"id", full_id}, {"name", "unrelated"}}).dump() + "\n";
  enumeration[Json(network_list).dump()] = {{"out", duplicated + duplicated}};
  save(home / "answers.json", enumeration);
  rejects([&] { lab.absent("network", target); });
  enumeration[Json(volume_list).dump()] = {
      {"out", "{\"name\":\"unrelated\"}\n{\"name\":\"unrelated\"}\n"}};
  save(home / "answers.json", enumeration);
  rejects([&] { lab.absent("volume", target); });
  enumeration[Json(network_list).dump()] = {
      {"out",
       duplicated +
           Json({{"id", std::string(64, 'b')}, {"name", "unrelated"}}).dump() +
           "\n"}};
  save(home / "answers.json", enumeration);
  require(
      lab.absent("network", target),
      "Unrelated duplicate network names with distinct native IDs are valid");
  for (const auto &error :
       Args{"permission denied while trying to connect to the Docker daemon "
            "socket",
            "Cannot connect to the Docker daemon",
            "Error response from daemon: authorization denied"}) {
    enumeration[Json(volume_list).dump()] = {
        {"code", 1}, {"out", ""}, {"err", error}};
    save(home / "answers.json", enumeration);
    rejects([&] { lab.absent("volume", target); });
  }
  for (const auto &bad : Args{"not-json\n", "{}\n", "[]\n"}) {
    enumeration[Json(volume_list).dump()] = {{"out", bad}};
    save(home / "answers.json", enumeration);
    rejects([&] { lab.absent("volume", target); });
  }
  save(home / "answers.json", Json::object());
  Json resources = {{"containers", Json::array()},
                    {"volumes", Json::array()},
                    {"networks", Json::array()}};
  Json owner = {{"identity", unique()},
                {"project", lab.project},
                {"root", lab.root.string()},
                {"endpoint", lab.endpoint},
                {"resources", resources},
                {"workload_image", "sha256:test"},
                {"backup_image", "sha256:backup"},
                {"build_inputs", build_inputs(home)}};
  save(lab.results / "ownership.json", owner);
  save(lab.results / "bootstrap-intent.json", {{"project", lab.project}});
  auto incomplete_bootstrap_calls = journal(home / "calls.jsonl").size();
  rejects([&] { lab.guard_ready(); });
  rejects([&] { lab.action("docker-up"); });
  require(journal(home / "calls.jsonl").size() == incomplete_bootstrap_calls,
          "Owner receipt cannot bypass unfinished bootstrap provenance");
  fs::remove(lab.results / "bootstrap-intent.json");
  auto before_initializer_check = journal(home / "calls.jsonl").size();
  replace(home / "postgres-initdb/10-backup-auth.sh", "changed initializer\n");
  rejects([&] { lab.guard_ready(); });
  require(journal(home / "calls.jsonl").size() == before_initializer_check,
          "Changed initializer source is rejected before native operations");
  replace(home / "postgres-initdb/10-backup-auth.sh", "fixture initializer\n");
  Json volume = {{"Name", lab.project + "_data"},
                 {"CreatedAt", "original"},
                 {"Mountpoint", "/owned"},
                 {"Driver", "local"},
                 {"Labels", {{"com.docker.compose.project", lab.project}}},
                 {"Options", nullptr}};
  owner["resources"]["volumes"].push_back(volume);
  save(lab.results / "ownership.json", owner);
  auto replacement = volume;
  replacement["CreatedAt"] = "replacement";
  replacement["Labels"] = Json::object();
  Json answers = Json::object();
  answers[Json(Args{"volume", "inspect", volume.at("Name")}).dump()] = {
      {"out", Json::array({replacement}).dump()}};
  save(home / "answers.json", answers);
  rejects([&] { lab.guard_ready(); });
  for (const auto &call : journal(home / "calls.jsonl"))
    for (const auto &word : call)
      require(word != "rm", "Replacement refusal before any delete");
  owner["resources"] = resources;
  save(lab.results / "ownership.json", owner);
  save(home / "answers.json", Json::object());
  auto casepath = lab.results / "case";
  directory(casepath);
  replace(casepath / "actor.log", "{\"kind\":\"resources\"}\n");
  replace(casepath / "actor.stderr", "");
  Json task = {{"name", lab.project + "-task"},
               {"case", casepath.string()},
               {"state", "removal-pending"},
               {"role", "actor"},
               {"container", {{"Id", "deadbeef"}, {"Image", "sha256:test"}}},
               {"final", {{"State", {{"ExitCode", 0}, {"Running", false}}}}},
               {"logs_sha256", file_hash(casepath / "actor.log")}};
  auto receipt = lab.results / "tasks/task.json";
  save(receipt, task);
  lab.guard_ready();
  require(load(receipt).at("state") == "completed",
          "Interrupted removal resumes after proven absence");
  task["state"] = "running";
  save(receipt, task);
  auto calls_before = journal(home / "calls.jsonl").size();
  rejects([&] { lab.guard_ready(); });
  require(
      journal(home / "calls.jsonl").size() == calls_before,
      "A previous daemon task blocks the next operation before native calls");
  task["state"] = "completed";
  save(receipt, task);
  // Missing expected journals are not an empty acknowledged population.
  save(lab.results / "lab.json",
       {{"generation", "gen"}, {"rows", 3}, {"phase", "ready"}});
  auto history = lab.results / "histories/case";
  directory(history);
  save(history / "meta.json",
       {{"backend", "cedar"}, {"generation", "gen"}, {"action", "crash"}});
  rejects([&] { lab.histories("cedar"); });
  rejects([&] { lab.read_history("cedar"); });
  auto external = fixture / "foreign-case";
  directory(external);
  replace(external / "sentinel", "must remain unchanged");
  save(external / "meta.json",
       {{"backend", "cedar"}, {"generation", "gen"}, {"action", "crash"}});
  directory(fixture / "aliased-history");
  Lab aliased(fixture / "aliased-history", false);
  save(aliased.results / "lab.json", {{"generation", "gen"}, {"rows", 3}});
  directory(aliased.results / "histories");
  fs::create_directory_symlink(external, aliased.results / "histories/case");
  rejects([&] { aliased.histories("cedar"); });
  rejects([&] { aliased.read_history("cedar"); });
  require(read(external / "sentinel") == "must remain unchanged",
          "Symlink-root refusal preserved unrelated source");
  // A completed failed actor must not disappear from later reconciliation or
  // cleanup merely because the database has recovered its current bodies.
  for (const auto &role : Args{"writer", "reader"}) {
    replace(history / "writer.jsonl", "");
    replace(history / "reader.jsonl", "");
    replace(history / (role + ".jsonl"), "{\"kind\":\"mismatch\",\"id\":3}\n");
    const auto witness = read(history / (role + ".jsonl"));
    if (role == "writer")
      rejects([&] { lab.histories("cedar"); });
    rejects([&] { lab.read_history("cedar"); });
    const auto before = journal(home / "calls.jsonl").size();
    rejects([&] { lab.reconcile("cedar"); });
    require(journal(home / "calls.jsonl").size() == before,
            "Historical mismatch rejected before launching an export");
    rejects([&] { lab.action("down"); });
    auto calls = journal(home / "calls.jsonl");
    for (std::size_t i = before; i < calls.size(); ++i)
      for (const auto &word : calls[i])
        require(word != "run" && word != "stop" && word != "rm",
                "Historical mismatch blocks teardown before native mutation");
    require(!fs::exists(lab.results / "pre-down-proof.json") &&
                read(history / (role + ".jsonl")) == witness,
            "Failed history remains preserved without a shutdown proof");
  }
  // A legacy controller could have accepted these exact mismatch-bearing
  // witnesses. Their hashes still match its successful proof and pending
  // cleanup intent; the new offline audit must reject without deleting state.
  for (const auto &role : Args{"writer", "reader"}) {
    replace(history / "writer.jsonl", "");
    replace(history / "reader.jsonl", "");
    replace(history / (role + ".jsonl"), "{\"kind\":\"mismatch\",\"id\":3}\n");
    Json files = Json::object();
    for (const auto &name : Args{"writer.jsonl", "reader.jsonl"})
      files[(history / name).lexically_relative(lab.results).generic_string()] =
          file_hash(history / name);
    save(lab.results / "pre-down-proof.json", {{"generation", "gen"},
                                               {"verified", {{"passed", true}}},
                                               {"files", files}});
    files["pre-down-proof.json"] =
        file_hash(lab.results / "pre-down-proof.json");
    const auto reserved =
        lab.results / "archives" / owner.at("identity").get<std::string>();
    Json old_intent = {{"identity", unique()},
                       {"root", lab.root.string()},
                       {"project", lab.project},
                       {"endpoint", lab.endpoint},
                       {"archive", reserved.string()},
                       {"owner", owner},
                       {"lab", load(lab.results / "lab.json")},
                       {"resources", resources},
                       {"files", files}};
    save(lab.results / "teardown-intent.json", old_intent);
    const auto before = journal(home / "calls.jsonl").size();
    const auto witness = read(history / (role + ".jsonl"));
    rejects([&] { lab.action("docker-down"); });
    require(journal(home / "calls.jsonl").size() == before &&
                !fs::exists(reserved) &&
                read(history / (role + ".jsonl")) == witness &&
                load(lab.results / "teardown-intent.json") == old_intent,
            "Legacy mismatch proof blocks cleanup before any native operation");
    fs::remove(lab.results / "teardown-intent.json");
    fs::remove(lab.results / "pre-down-proof.json");
  }
  replace(history / "writer.jsonl", "");
  replace(history / "reader.jsonl", "");
  // Retry must validate every reserved witness before any remaining native
  // deletion.
  fs::path archive;
  auto state = load(lab.results / "lab.json");
  // Materialize every crash cutpoint: durable intent only, mkdir, owner seal,
  // original source seal, and the complete archive before deletion.
  for (int boundary = 0; boundary <= 4; ++boundary) {
    owner["identity"] = unique();
    save(lab.results / "ownership.json", owner);
    archive =
        lab.results / "archives" / owner.at("identity").get<std::string>();
    directory(archive.parent_path());
    Json intent = {
        {"identity", unique()},
        {"root", lab.root.string()},
        {"project", lab.project},
        {"endpoint", lab.endpoint},
        {"archive", archive.string()},
        {"owner", owner},
        {"lab", state},
        {"resources", resources},
        {"files",
         {{"mutable-reserved/rows.csv", sha256("exact captured rows")}}}};
    save(lab.results / "teardown-intent.json", intent);
    if (boundary >= 1)
      require(::mkdir(archive.c_str(), 0700) == 0, "Private archive fixture");
    if (boundary >= 2)
      seal(archive / "archive-owner.json",
           Json({{"identity", intent.at("identity")},
                 {"root", lab.root.string()},
                 {"project", lab.project}})
                   .dump(2) +
               "\n");
    if (boundary >= 3)
      seal(archive / "original-lab.json", state.dump(2) + "\n");
    if (boundary >= 4) {
      seal(archive / "ownership.json", owner.dump(2) + "\n");
      seal(archive / (".controller-" + unique()),
           "partially written private staging");
    }
    calls_before = journal(home / "calls.jsonl").size();
    rejects([&] { lab.action("docker-down"); });
    require(journal(home / "calls.jsonl").size() == calls_before &&
                load(archive / "ownership.json") == owner &&
                load(archive / "original-lab.json") == state &&
                read(external / "sentinel") == "must remain unchanged",
            "Every archive initialization cutpoint resumes before refusing a "
            "missing reserved witness");
  }
  replace(lab.results / "mutable-reserved/rows.csv", "exact captured rows");
  replace(archive / "unrelated", "foreign archive content");
  rejects([&] { lab.action("docker-down"); });
  require(read(archive / "unrelated") == "foreign archive content",
          "Archive collision preserved");
  fs::remove(archive / "unrelated");
  lab.action("docker-down");
  require(load(lab.results / "lab.json").at("phase") == "destroyed" &&
              !fs::exists(lab.results / "ownership.json") &&
              !fs::exists(lab.results / "teardown-intent.json"),
          "Interrupted cleanup resumes to completed archived state");
  auto completed = read(archive / "completed.json");
  lab.action("docker-down");
  require(read(archive / "completed.json") == completed,
          "Repeated completed cleanup is idempotent");
}
static int signal_child(const fs::path &fixture) {
  Process::observe_signals();
  Process process(fixture);
  process.environment["SENTINEL"] =
      (fixture / "interrupted-descendant").string();
  std::thread signaler([] {
    std::this_thread::sleep_for(std::chrono::milliseconds(200));
    ::raise(SIGTERM);
  });
  bool refused = false;
  try {
    process.run({"/bin/sh", "-c", "(sleep 1; touch \"$SENTINEL\") & sleep 20"},
                std::chrono::seconds(10));
  } catch (const std::exception &) {
    refused = true;
  }
  signaler.join();
  std::this_thread::sleep_for(std::chrono::milliseconds(1200));
  require(refused && !fs::exists(fixture / "interrupted-descendant"),
          "Signal fences command group before lock release");
  return 0;
}
static void recovery_parity(const fs::path &root) {
  auto report = root / "reports/VERIFIED_RESULTS.json";
  if (!fs::exists(report))
    return;
  auto historical = load(report);
  for (const auto &cell : historical.at("cases")) {
    auto path =
        root / "results/histories" / cell.at("history").get<std::string>();
    if (!fs::exists(path / "resources.jsonl")) {
      std::cout << "Historical recovery raw evidence unavailable; stored "
                   "qualification is unchanged\n";
      return;
    }
  }
  for (const auto &cell : historical.at("cases")) {
    auto path =
        root / "results/histories" / cell.at("history").get<std::string>();
    require(summarize(path / "resources.jsonl") == cell.at("resources"),
            "Historical recovery resource arithmetic changed");
    for (const auto &phase : Args{"before", "after"}) {
      auto snapshots = load(path / (phase + ".json"));
      for (const auto &[backend, value] : snapshots.items()) {
        auto recomputed = native_values(value);
        for (const auto &[name, expected] :
             cell.at("native_" + phase).at(backend).items())
          require(recomputed.contains(name) && recomputed.at(name) == expected,
                  "Historical native snapshot interpretation changed: " + name);
        require(
            recomputed.at("pid1_status").get<std::string>() ==
                value.at("native_counters_disk_and_main_process")
                    .get<std::string>()
                    .substr(value.at("native_counters_disk_and_main_process")
                                .get<std::string>()
                                .find("__PROCESS\n") +
                            10),
            "Added PID1 detail must come from retained raw evidence");
      }
    }
    for (const auto &role : Args{"writer", "reader"}) {
      require(fs::exists(path / (role + ".jsonl")),
              "Missing historical witness");
      auto events = journal(path / (role + ".jsonl"));
      for (const auto &kind :
           Args{"intent", "ok", "fail", "ambiguous", "mismatch"}) {
        unsigned count = 0;
        for (const auto &event : events)
          count += event.at("kind") == kind;
        require(cell.at("operation_totals").at(role).at(kind) == count,
                "Historical operation classification changed");
      }
    }
  }
  std::cout << "Recovery raw replay: six historical native/resource/witness "
               "summaries preserved; "
               "epochs and source attribution remain historical/unverified\n";
}
static void compression_thread_scope(const fs::path &fixture) {
  std::mt19937 random(42);
  std::string bytes(16 * 1024 * 1024, '\0');
  for (char &byte : bytes)
    byte = char(random() & 255);
  auto path = fixture / "compression-scope.bin";
  replace(path, bytes);
  std::atomic<bool> stop{false};
  std::atomic<uint64_t> iterations{0};
  std::thread busy([&] {
    while (!stop.load(std::memory_order_relaxed))
      iterations.fetch_add(1, std::memory_order_relaxed);
  });
  auto thread_cpu = [] {
    timespec value{};
    require(::clock_gettime(CLOCK_THREAD_CPUTIME_ID, &value) == 0,
            "Native thread CPU clock");
    return double(value.tv_sec) + double(value.tv_nsec) / 1e9;
  };
  Json result;
  auto before = thread_cpu();
  try {
    result = compression(path);
  } catch (...) {
    stop.store(true, std::memory_order_relaxed);
    busy.join();
    throw;
  }
  auto elapsed = thread_cpu() - before;
  stop.store(true, std::memory_order_relaxed);
  busy.join();
  require(iterations.load() > 0, "Concurrent observer control ran");
  require(result.at("compression_cpu_seconds").get<double>() <= elapsed + .01 &&
              result.at("compression_library").at("cpu_clock") ==
                  "CLOCK_THREAD_CPUTIME_ID",
          "Gzip-only CPU excludes competing controller threads");
  regular_file(path);
  fs::remove(path);
}
static void csv_chunk_boundary(const fs::path &fixture) {
  auto empty = fixture / "header-only.csv";
  replace(empty, "id,payload\n");
  uint64_t count = 0;
  csv_rows(empty, {"id", "payload"}, [&](const auto &) { ++count; });
  require(count == 0, "Header-only CSV has no fabricated data row");
  const std::string payload = std::string(240, 'x') + ",\"quoted\"\nnext";
  const std::string encoded =
      "\"" + std::string(240, 'x') + ",\"\"quoted\"\"\nnext\"";
  auto path = fixture / "csv-multiple-chunks.csv";
  std::string data = "id,payload\n";
  constexpr uint64_t expected = 80000;
  for (uint64_t i = 0; i < expected; ++i)
    data += std::to_string(i) + "," + encoded + "\n";
  require(data.size() > 20000000,
          "Fixture crosses two native parser chunk boundaries");
  replace(path, data);
  csv_rows(path, {"id", "payload"}, [&](const auto &fields) {
    require(fields[0] == std::to_string(count) && fields[1] == payload,
            "Chunked parser preserves every quoted multiline field and row "
            "identity");
    ++count;
  });
  require(count == expected, "Chunked CSV row count");
  regular_file(path);
  fs::remove(path);
}
int main(int argc, char **argv) {
  if (fs::path(argv[0]).filename() == "docker")
    return fake_docker(argc, argv);
  if (argc == 3 && std::string(argv[1]) == "--signal-child")
    return signal_child(fs::canonical(argv[2]));
  try {
    require(argc == 2, "Expected example root");
    auto root = fs::canonical(argv[1]);
    auto fixture = root / ".build" / ("controller-tests-" + unique());
    directory(fixture);
    auto source_copy = fixture / "source-copy";
    auto actual_sources = source_hashes(root);
    for (const auto &[name, hash] : actual_sources.items()) {
      (void)hash;
      replace(source_copy / name, read(root / name));
    }
    require(
        source_hashes(source_copy) == actual_sources,
        "Exact compiled source inventory accepts unchanged complete inputs");
    replace(source_copy / "deployment-controller/src/uncompiled.cpp",
            "#error This file was never compiled\n");
    rejects([&] { source_hashes(source_copy); });
    require(
        sha256("abc") ==
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "SHA256 oracle");
    require(unique().size() == 32, "Go run ID format");
    seal(fixture / "receipt.json", "{}\n");
    seal(fixture / "receipt.json", "{}\n");
    rejects([&] { seal(fixture / "receipt.json", "different"); });
    fs::create_directory_symlink(root / "orders-workload",
                                 fixture / "source-link");
    rejects([&] { directory(fixture / "source-link" / "generated"); });
    fs::create_symlink(fixture / "receipt.json", fixture / "receipt-link");
    rejects([&] { load(fixture / "receipt-link"); });
    replace(fixture / "partial.jsonl", "{\"kind\":\"ok\"}\n{\"partial\":");
    require(journal(fixture / "partial.jsonl", true).size() == 1,
            "Active partial tail");
    rejects([&] { journal(fixture / "partial.jsonl"); });
    auto analytics_log = fixture / "analytics.log";
    replace(analytics_log, "{}\n{}\n");
    require(journal(analytics_log, false, 6).size() == 2,
            "Capture limit must include complete raw records");
    rejects([&] { journal(analytics_log, false, 5); });
    analytics_spool(fixture);
    replace(fixture / "quoted.csv",
            "first,second\r\n\"comma,quote\"\"\",\"line1\nline2\"\r\n");
    unsigned csv_count = 0;
    csv_rows(fixture / "quoted.csv", {"first", "second"},
             [&](const auto &fields) {
               require(fields == std::vector<std::string>{"comma,quote\"",
                                                          "line1\nline2"},
                       "Quoted multiline CSV");
               ++csv_count;
             });
    require(csv_count == 1, "CSV row count");
    replace(fixture / "short.csv", "a,b\n1\n");
    rejects([&] {
      csv_rows(fixture / "short.csv", {"a", "b"}, [](const auto &) {});
    });
    auto file = fixture / "orders.csv";
    std::string rows = "id,customer,amount,payload\n";
    for (int64_t i = 0; i < 3; ++i)
      rows += std::to_string(i) + "," + std::to_string(i) + "," +
              std::to_string(i * 17) + "," + body(i) + "\n";
    replace(file, rows);
    auto verified = verify_export(file, 3, {}, {});
    require(verified.at("seed_rows") == 3 && verified.at("live_rows") == 0,
            "Full body oracle");
    rows.replace(rows.find(body(1)), 256, std::string(256, 'x'));
    replace(file, rows);
    rejects([&] { verify_export(file, 3, {}, {}); });
    Json sample = {
        {"role", "db"},
        {"container", "id"},
        {"epoch", "first"},
        {"ended_ns", 1000000000LL},
        {"stats",
         {{"cpu_stats", {{"cpu_usage", {{"total_usage", uint64_t(1) << 54}}}}},
          {"memory_stats", {{"usage", 1024}}}}}};
    Json second = sample;
    second["ended_ns"] = 2000000000LL;
    second["stats"]["cpu_stats"]["cpu_usage"]["total_usage"] =
        (uint64_t(1) << 54) + 3;
    auto summary = summarize_records(Json::array({sample, second}));
    require(summary["db"]["observed_cpu_core_seconds"] == 3e-9,
            "Integer CPU delta");
    second["epoch"] = "second";
    auto reset = summarize_records(Json::array({sample, second}));
    require(reset["db"]["observed_cpu_core_seconds"].is_null() &&
                reset["db"]["observed_counter_resets"] == 1,
            "Increasing counter restart exclusion");
    second["epoch"] = "first";
    second["ended_ns"] = sample.at("ended_ns");
    require(summarize_records(Json::array(
                {sample, second}))["db"]["observed_cpu_core_seconds"]
                .is_null(),
            "Zero-duration CPU interval cannot add observed CPU");
    auto io = parse_native_io("8:0 rbytes=10 wbytes=20 rios=1 wios=2\n");
    require(io["8:0"]["wbytes"] == 20, "Native I/O parse");
    rejects([&] { parse_native_io("8:0 rbytes=1 rbytes=2\n"); });
    Process process(fixture);
    process.environment["SENTINEL"] = (fixture / "escaped").string();
    successful(process.run(
        {"/bin/sh", "-c", "(sleep 1; touch \"$SENTINEL\") & exit 0"},
        std::chrono::seconds(3)));
    std::this_thread::sleep_for(std::chrono::milliseconds(1200));
    require(!fs::exists(fixture / "escaped"), "Normal-exit descendants fenced");
    rejects([&] {
      process.run(
          {"/bin/sh", "-c", "(sleep 2; touch \"$SENTINEL\") & sleep 20"},
          std::chrono::seconds(1));
    });
    std::this_thread::sleep_for(std::chrono::milliseconds(1200));
    require(!fs::exists(fixture / "escaped"), "Timeout descendants fenced");
    auto executable = fs::canonical(argv[0]);
    successful(
        process.run({executable.string(), "--signal-child", fixture.string()},
                    std::chrono::seconds(5)));
    native_guards(fixture, executable);
    csv_chunk_boundary(fixture);
    compression_thread_scope(fixture);
    recovery_parity(root);
    analytical::offline_tests(root);
    mutable_workload::offline_tests(root);
    std::cout << "Core and project offline controls passed; artifacts "
              << fixture << '\n';
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
