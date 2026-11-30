#include "cedar.hpp"
#include <algorithm>
#include <sstream>
namespace cedar {
std::pair<Ids, Ids> Lab::histories(const std::string &backend, bool active) {
  Ids attempted, ack;
  auto generation = load(results / "lab.json").value("generation", "initial");
  if (!fs::exists(results / "histories"))
    return {attempted, ack};
  for (const auto &entry : fs::directory_iterator(results / "histories")) {
    require(fs::is_directory(entry.symlink_status()),
            "History case must be a real directory");
    auto meta = entry.path() / "meta.json";
    if (!fs::exists(meta))
      continue;
    auto info = load(meta);
    if (info.at("backend") != backend ||
        info.value("generation", "initial") != generation)
      continue;
    if (info.value("action", "") == "htap-alone")
      continue;
    require(active || fs::exists(entry.path() / "writer.jsonl"),
            "Missing final writer witness: " + entry.path().string());
    for (const auto &e : journal(entry.path() / "writer.jsonl", active)) {
      require(e.at("kind") != "mismatch",
              "Historical writer observed incorrect data: " +
                  entry.path().string());
      if (e.at("kind") == "intent")
        require(attempted.insert(e.at("id").get<int64_t>()).second,
                "Historical operation ID reused");
      else if (e.at("kind") == "ok")
        require(ack.insert(e.at("id").get<int64_t>()).second,
                "Duplicate ACK witness");
    }
  }
  require(
      std::includes(attempted.begin(), attempted.end(), ack.begin(), ack.end()),
      "ACK without durable intent");
  return {attempted, ack};
}
Json Lab::read_history(const std::string &backend) {
  auto lab = load(results / "lab.json");
  Json writes = Json::array(), reads = Json::array();
  if (fs::exists(results / "histories"))
    for (const auto &entry : fs::directory_iterator(results / "histories")) {
      require(fs::is_directory(entry.symlink_status()),
              "History case must be a real directory");
      auto path = entry.path() / "meta.json";
      if (!fs::exists(path))
        continue;
      auto meta = load(path);
      if (meta.at("backend") == backend &&
          meta.value("generation", "initial") ==
              lab.value("generation", "initial") &&
          meta.value("action", "") != "htap-alone") {
        require(fs::exists(entry.path() / "writer.jsonl") &&
                    fs::exists(entry.path() / "reader.jsonl"),
                "Missing final actor witness");
        for (const auto &e : journal(entry.path() / "writer.jsonl"))
          writes.push_back(e);
        for (const auto &e : journal(entry.path() / "reader.jsonl"))
          reads.push_back(e);
      }
    }
  return check_read_history(writes, reads, lab.at("rows"));
}
Json Lab::reconcile(const std::string &backend, const std::string &target,
                    const Ids *required, bool active) {
  auto config = load(results / "lab.json");
  auto [attempted, ack] = histories(backend, active);
  // Historical correctness failures remain failures even after current data
  // recovers. Check before launching another export or authorizing teardown.
  Json reads = active ? Json() : read_history(backend);
  auto id = unique();
  auto path = results / "exports" / (id + ".csv");
  directory(path.parent_path());
  auto metrics = app(target.empty() ? backend : target,
                     {"export", "/results/exports/" + path.filename().string()},
                     {}, !target.empty());
  auto proof = verify_export(path, config.at("rows"), attempted, ack, required);
  if (!active)
    proof["read_history"] = reads;
  proof["export_process"] = metrics;
  save(path.parent_path() / (id + ".json"), proof);
  require(fs::is_regular_file(fs::symlink_status(path)),
          "Export identity changed");
  fs::remove(path);
  sync_directory(path.parent_path());
  return proof;
}
Json Lab::sample_disk(const std::string &role, const std::string &id) {
  if (role != "cedar" && role != "postgres" && role != "cedar-restore" &&
      role != "postgres-restore")
    return nullptr;
  auto state = inspect(id);
  require(state.at("State").at("Running") == true,
          "Database stopped; disk sampling unavailable");
  auto path = role.starts_with("cedar") ? "/var/lib/cedardb/data/database"
                                        : "/var/lib/postgresql/data";
  Args paths{path};
  if (role == "cedar")
    paths.push_back("/backups");
  std::string command;
  for (const auto &p : paths)
    command += "du -sb " + p + "; du -s --block-size=1 " + p + "; ";
  command += "echo __NATIVE_IO; cat /sys/fs/cgroup/io.stat";
  auto raw = run({"docker", "exec", id, "/bin/sh", "-ec", command}, {}, 10);
  auto after = inspect(id);
  require(state.at("State").at("StartedAt") ==
              after.at("State").at("StartedAt"),
          "Process epoch changed during disk probe");
  auto marker = raw.find("__NATIVE_IO\n");
  require(marker != std::string::npos, "Incomplete native disk/I/O counters");
  std::istringstream lines(raw.substr(0, marker));
  Json sizes = Json::object();
  for (const auto &p : paths) {
    uint64_t logical, allocated;
    std::string label;
    require(bool(lines >> logical >> label >> allocated >> label),
            "Incomplete native disk counters");
    sizes[p] = {{"logical_bytes", logical}, {"allocated_bytes", allocated}};
  }
  return {{"captured_ns", now_ns()},
          {"paths", sizes},
          {"epoch", after.at("State").at("StartedAt")},
          {"native_io", parse_native_io(raw.substr(marker + 12))},
          {"native_io_captured_ns", now_ns()},
          {"scope", "Database directories plus shared backup volume counted "
                    "once through cedar; native I/O is per-device cgroup "
                    "accounting, not physical host traffic."}};
}
Json Lab::native_snapshot(const std::string &backend) {
  auto item = container(backend);
  require(item.at("State").at("Running") == true,
          "Snapshot requested from stopped database");
  std::string data = backend.starts_with("cedar")
                         ? "/var/lib/cedardb/data/database"
                         : "/var/lib/postgresql/data";
  auto raw =
      run({"docker", "exec", item.at("Id"), "/bin/sh", "-ec",
           "for name in memory.peak cpu.stat io.stat memory.events; do echo "
           "__$name; cat /sys/fs/cgroup/$name; done; echo __DISK; du -sb " +
               data + "; du -s --block-size=1 " + data +
               "; echo __FILESYSTEM; df -PB1 " + data +
               "; echo __PROCESS; cat /proc/1/status"},
          {}, 15);
  auto sql =
      backend.starts_with("cedar")
          ? "SELECT "
            "attributename,encoding,generalcompression,uncompressedsize,"
            "encodedsize,compressedsize FROM cedardb_compression_info WHERE "
            "tablename='orders'"
          : "SELECT "
            "pg_column_compression(payload),count(*),SUM(pg_column_size("
            "payload)) FROM orders GROUP BY pg_column_compression(payload)";
  Json compression = {
      {"available", true},
      {"query", sql},
      {"scope",
       backend.starts_with("cedar")
           ? "Native cold-column data statistics only; empty rows do not "
             "establish absence of compression."
           : "Native payload compression; tuple/index/WAL bytes separate."}};
  try {
    compression["records"] = app(backend, {"sql", sql});
  } catch (const NativeError &error) {
    compression["available"] = false;
    compression["error"] = error.what();
    compression["stderr"] = error.result.err;
    compression["stdout"] = error.result.out;
  }
  auto after = container(backend);
  require(after.at("State").at("StartedAt") == item.at("State").at("StartedAt"),
          "Snapshot spans a database restart");
  return {{"container", item},
          {"native_counters_disk_and_main_process", raw},
          {"native_compression", compression}};
}
static bool rows_present(const Json &records) {
  return std::any_of(records.begin(), records.end(),
                     [](const auto &r) { return r.is_array(); });
}
void Lab::ensure_roles() {
  if (!rows_present(
          app("cedar",
              {"sql", "SELECT 1 FROM pg_user WHERE usename='orders_owner'"})))
    app("cedar",
        {"sql", "CREATE USER orders_owner WITH PASSWORD 'Orders-Lab-1'"});
  app("cedar", {"sql", "ALTER TABLE orders OWNER TO orders_owner"});
  for (const auto &role : {"orders_writer", "orders_reader"}) {
    if (!rows_present(
            app("postgres", {"sql", "SELECT 1 FROM pg_user WHERE usename='" +
                                        std::string(role) + "'"})))
      app("postgres", {"sql", "CREATE USER " + std::string(role) +
                                  " WITH PASSWORD 'Orders-Lab-1'"});
    app("postgres", {"sql", "GRANT " +
                                std::string(std::string(role) == "orders_writer"
                                                ? "SELECT, INSERT"
                                                : "SELECT") +
                                " ON orders TO " + role});
  }
  if (!rows_present(
          app("postgres",
              {"sql", "SELECT 1 FROM pg_roles WHERE rolname='backup_agent'"})))
    app("postgres", {"sql", "CREATE ROLE backup_agent WITH LOGIN REPLICATION "
                            "PASSWORD 'Backup-Lab-1'"});
  auto target = container("postgres");
  run({"docker", "exec", "-i", target.at("Id"), "/bin/sh", "-eu"}, {}, 30,
      read(root / "postgres-initdb/10-backup-auth.sh"));
  app("postgres", {"sql", "SELECT pg_reload_conf()"});
  auto records =
      app("postgres",
          {"sql",
           "SELECT count(*) FROM pg_hba_file_rules WHERE type='host' AND "
           "database=ARRAY['replication'] AND user_name=ARRAY['backup_agent'] "
           "AND auth_method='scram-sha-256' AND error IS NULL"});
  Json rows = Json::array();
  for (const auto &r : records)
    if (r.is_array())
      rows.push_back(r);
  require(rows == Json::array({Json::array({1})}),
          "Replication authentication differs");
}
void Lab::setup() {
  guard_ready();
  auto state = results / "lab.json";
  auto rows = bounded_setting("ROWS", 1000000, 10000, 5000000);
  Json previous = fs::exists(state) ? load(state) : Json::object();
  if (!previous.empty() && previous.value("phase", "ready") != "destroyed") {
    require(previous.at("rows") == rows, "ROWS differs from retained fixture");
    if (previous.value("phase", "") == "initializing")
      for (const auto &backend : backends)
        require(fs::exists(results / "generations" /
                           previous.at("generation").get<std::string>() /
                           (backend + "-seed.json")),
                "Incomplete seed; inspect exact native state/receipts, never "
                "replay blindly");
    ensure_roles();
    for (const auto &backend : backends)
      reconcile(backend);
    previous["phase"] = "ready";
    save(state, previous);
    return;
  }
  Json lab = {{"rows", rows},
              {"next_id", previous.value("next_id", int64_t(1000000000))},
              {"created_ns", now_ns()},
              {"generation", unique()},
              {"phase", "initializing"}};
  save(state, lab);
  auto folder =
      results / "generations" / lab.at("generation").get<std::string>();
  directory(folder);
  std::vector<std::pair<std::string, std::string>> targets;
  for (const auto &backend : backends)
    targets.emplace_back(backend, container(backend).at("Id"));
  Recorder recorder(*this, folder / "setup-resources.jsonl", targets);
  std::this_thread::sleep_for(std::chrono::seconds(1));
  Json before = Json::object();
  for (const auto &backend : backends)
    before[backend] = native_snapshot(backend);
  save(folder / "before-load.json", before);
  for (const auto &backend : backends) {
    recorder.phase(backend + "-seed");
    auto metrics = app(backend, {"seed"});
    save(folder / (backend + "-seed.json"),
         {{"rows", rows}, {"process", metrics}});
  }
  recorder.phase("roles-and-full-verification");
  ensure_roles();
  for (const auto &backend : backends)
    reconcile(backend);
  Json after = Json::object();
  for (const auto &backend : backends)
    after[backend] = native_snapshot(backend);
  save(folder / "after-load.json", after);
  recorder.close();
  save(folder / "setup-resource-summary.json",
       summarize(folder / "setup-resources.jsonl"));
  lab["phase"] = "ready";
  save(state, lab);
}
void Lab::driver_checks() {
  guard_ready();
  Json checks = Json::object();
  for (const auto &backend : backends) {
    Json rejected = nullptr;
    try {
      app(backend, {"sql", "INSERT INTO orders VALUES (0,0,0,'duplicate must "
                           "not replace old body')"});
    } catch (const NativeError &error) {
      rejected = {{"stdout", error.result.out},
                  {"stderr", error.result.err},
                  {"returncode", error.result.code}};
    }
    require(!rejected.is_null() &&
                rejected.at("stderr").get<std::string>().find("23505") !=
                    std::string::npos,
            "Duplicate primary key not rejected with SQLSTATE23505");
    auto missing = app(backend, {"sql", "SELECT id FROM orders WHERE id=-1"});
    require(!rows_present(missing), "Missing-key query returned a row");
    checks[backend] = {{"duplicate_rejected", rejected},
                       {"missing_key", missing},
                       {"unchanged_full_body", reconcile(backend)}};
  }
  save(results / "driver-controls" / (unique() + ".json"),
       {{"passed", true},
        {"generation", load(results / "lab.json").at("generation")},
        {"systems", checks}});
}
LiveCase::LiveCase(Lab &l, std::string b, std::string a)
    : lab(l), backend(std::move(b)), action(std::move(a)), identity(unique()),
      root(l.results / "histories" / identity) {
  directory(root);
  auto state = load(lab.results / "lab.json");
  first = state.at("next_id");
  state["next_id"] = first + 1000000;
  save(lab.results / "lab.json", state);
  save(root / "meta.json",
       {{"backend", backend},
        {"action", action},
        {"first_id", first},
        {"rows", state.at("rows")},
        {"generation", state.at("generation")},
        {"rate_per_actor", bounded_setting("RATE", 50, 1, 1000)},
        {"created_ns", now_ns()}});
}
void LiveCase::start() {
  for (const auto &role : {"writer", "reader"}) {
    auto name = lab.project + "-" + identity + "-" + role;
    Env env = {{"CEDAR_LAB_DB_HOST", backend},
               {"CEDAR_LAB_ENGINE", backend},
               {"FIRST_ID", std::to_string(first)},
               {"CEDAR_LAB_USER", backend == "cedar"
                                      ? "orders_owner"
                                      : "orders_" + std::string(role)},
               {"CEDAR_LAB_PASSWORD", "Orders-Lab-1"},
               {"CEDAR_LAB_READ_ONLY", "0"}};
    actors[role] = lab.start_actor(
        name, {role, "/results/histories/" + identity + "/" + role + ".jsonl"},
        env, root);
    save(root / "actors.json", actors);
  }
}
Json LiveCase::events(const std::string &role) {
  return journal(root / (role + ".jsonl"), true);
}
void LiveCase::assert_running() {
  require(!Process::interrupted(), "Controller interrupted");
  for (const auto &[role, id] : actors)
    require(lab.inspect(id).at("State").at("Running") == true,
            "Live " + role + " exited");
}
Json LiveCase::progress(Json before, int timeout) {
  auto end = std::chrono::steady_clock::now() + std::chrono::seconds(timeout);
  while (std::chrono::steady_clock::now() < end) {
    assert_running();
    Json counts = Json::object();
    bool okay = true;
    for (const auto &[role, id] : actors) {
      (void)id;
      unsigned count = 0;
      for (const auto &e : events(role))
        count += e.at("kind") == "ok";
      counts[role] = count;
      okay &= count >= before.value(role, 0U) + 5;
    }
    if (okay)
      return counts;
    std::this_thread::sleep_for(std::chrono::milliseconds(200));
  }
  throw std::runtime_error("Independent read/write progress did not recover");
}
void LiveCase::hold(Recorder &recorder, const std::string &name, int seconds) {
  recorder.phase(name);
  auto start = now_ns();
  auto end = std::chrono::steady_clock::now() + std::chrono::seconds(seconds);
  while (std::chrono::steady_clock::now() < end) {
    assert_running();
    std::this_thread::sleep_for(std::chrono::milliseconds(250));
  }
  phases.push_back(
      {{"name", name}, {"started_ns", start}, {"ended_ns", now_ns()}});
  save(root / "phases.json", phases);
}
void LiveCase::close() {
  std::string errors;
  for (const auto &[role, id] : actors)
    if (!cleaned_.contains(id)) {
      try {
        lab.stop_actor(id, root, role);
        cleaned_.insert(id);
        require(fs::exists(root / (role + ".jsonl")),
                "Missing stopped actor journal");
        journal(root / (role + ".jsonl"));
      } catch (const std::exception &error) {
        errors += role + ": " + error.what() + "; ";
      }
    }
  require(errors.empty(), errors);
}
static void backup_restore(LiveCase &c, Recorder &recorder) {
  auto &lab = c.lab;
  auto [attempted, required] = lab.histories(c.backend, true);
  (void)attempted;
  save(c.root / "backup-required-acks.json", required);
  auto destination = "/backups/" + c.backend + "/" + c.identity;
  lab.maintenance(c.root, "backup-tools",
                  "test ! -L /backups/" + c.backend + "; mkdir -p /backups/" +
                      c.backend + "; chown 999:999 /backups/" + c.backend);
  auto free = lab.maintenance(c.root, "backup-tools", "df -PB1 /backups")
                  .get<std::string>();
  std::istringstream lines(free);
  std::string line, last;
  while (std::getline(lines, line))
    if (!line.empty())
      last = line;
  std::istringstream fields(last);
  std::string filesystem;
  uint64_t total, used, available;
  require(bool(fields >> filesystem >> total >> used >> available) &&
              available >= 5ULL * 1024 * 1024 * 1024,
          "Less than5GiB backup headroom");
  save(c.root / "backup-space.json",
       {{"available_bytes", available},
        {"minimum_free_bytes", 5ULL * 1024 * 1024 * 1024},
        {"raw", free}});
  recorder.phase("backup");
  auto start = now_ns();
  Json backup;
  if (c.backend == "cedar")
    backup = lab.app(c.backend, {"sql", "BACKUP ALL TO '" + destination + "'"});
  else {
    auto name = lab.project + "-backup-" + unique();
    auto receipt = lab.results / "tasks" / (name + ".json");
    seal(receipt, Json({{"name", name},
                        {"state", "launching"},
                        {"case", c.root.string()},
                        {"service", "postgres-backup"}})
                          .dump(2) +
                      "\n");
    auto id = lab.compose({"run", "--detach", "--no-deps", "--name", name,
                           "postgres-backup", "pg-backup", destination});
    auto task = load(receipt);
    task["container"] = lab.inspect(id);
    task["state"] = "running";
    save(receipt, task);
    backup = lab.wait_actor(id, c.root, 300, "backup-client");
  }
  c.phases.push_back(
      {{"name", "backup"}, {"started_ns", start}, {"ended_ns", now_ns()}});
  save(c.root / "native-backup.json",
       {{"destination", destination}, {"result", backup}});
  c.hold(recorder, "post-backup-tail");
  Env extra = {{"CEDAR_LAB_RESTORE_ID", c.identity}};
  auto target =
      "/restore/" + c.backend + (c.backend == "cedar" ? "/database" : "");
  std::string command =
      "test -d " + destination + "; test ! -L " + target + "; ";
  command += c.backend == "cedar"
                 ? "test ! -e " + target + "; mkdir " + target + "; "
                 : "test -z \"$(ls -A " + target + ")\"; ";
  command += "cp -a " + destination + "/. " + target +
             "/; chown -R 999:999 /restore/" + c.backend;
  // Capture all newly created restore resources before any later deletion.
  seal(c.root / "restore-intent.json", Json({{"project", lab.project},
                                             {"identity", c.identity},
                                             {"backend", c.backend},
                                             {"source", destination}})
                                               .dump(2) +
                                           "\n");
  lab.maintenance(c.root, "restore-tools", command, extra);
  auto restored = c.backend + "-restore";
  lab.compose({"up", "--detach", "--wait", restored}, extra);
  auto restored_state = lab.container(restored);
  save(c.root / "restore-inspect.json", restored_state);
  recorder.target(restored, restored_state.at("Id"));
  bool denied = false;
  try {
    lab.app(restored,
            {"sql", "INSERT INTO orders VALUES (" +
                        std::to_string(c.first + 999999) +
                        ",0,0,'must-be-rejected')"},
            {}, true);
  } catch (const NativeError &error) {
    save(c.root / "restore-write-rejected.json",
         {{"returncode", error.result.code},
          {"stdout", error.result.out},
          {"stderr", error.result.err}});
    denied = error.result.err.find("42501") != std::string::npos ||
             error.result.err.find("25006") != std::string::npos;
  }
  require(denied,
          "Read-only restore did not reject mutation with expected SQLSTATE");
  save(c.root / "restored-data.json",
       lab.reconcile(c.backend, restored, &required, true));
  save(c.root / "restored-native.json", lab.native_snapshot(restored));
  c.hold(recorder, "after-restore");
  Json volumes = Json::array();
  for (const auto &system : backends) {
    auto name = lab.project + "-restore-" + c.identity + "-" + system;
    auto item = Json::parse(lab.run({"docker", "volume", "inspect", name}))[0];
    require(item.at("Labels").value("com.docker.compose.project", "") ==
                lab.project,
            "Restore volume ownership mismatch");
    volumes.push_back(item);
  }
  save(c.root / "restore-volumes.json", volumes);
  lab.run({"docker", "stop", "--time", "60", restored_state.at("Id")});
  auto stopped = lab.inspect(restored_state.at("Id"));
  save(c.root / "restore-stopped.json", stopped);
  require(stopped.at("State").at("Running") == false &&
              stopped.at("State").at("ExitCode") == 0,
          "Restore did not stop cleanly");
  seal(c.root / "restore-cleanup-intent.json",
       Json({{"container", restored_state},
             {"volumes", volumes},
             {"proof_sha256", file_hash(c.root / "restored-data.json")}})
               .dump(2) +
           "\n");
  lab.run({"docker", "rm", stopped.at("Id")});
  for (const auto &old : volumes) {
    auto name = old.at("Name").get<std::string>();
    auto current =
        Json::parse(lab.run({"docker", "volume", "inspect", name}))[0];
    require(current.at("CreatedAt") == old.at("CreatedAt") &&
                current.at("Mountpoint") == old.at("Mountpoint") &&
                current.at("Labels") == old.at("Labels"),
            "Restore volume replaced");
    lab.run({"docker", "volume", "rm", name});
  }
  save(c.root / "restore-cleanup.json",
       {{"complete", true},
        {"proof_sha256", file_hash(c.root / "restored-data.json")}});
}
void Lab::exercise(const std::string &backend, const std::string &action) {
  guard_ready();
  LiveCase c(*this, backend, action);
  Json before = Json::object();
  for (const auto &name : backends)
    before[name] = native_snapshot(name);
  save(c.root / "before.json", before);
  try {
    c.start();
    std::vector<std::pair<std::string, std::string>> targets;
    for (const auto &name : backends)
      targets.emplace_back(name, before[name]["container"]["Id"]);
    for (const auto &actor : c.actors)
      targets.push_back(actor);
    Recorder recorder(*this, c.root / "resources.jsonl", targets);
    c.progress();
    c.hold(recorder, "baseline");
    Json progress = Json::object();
    for (const auto &[role, id] : c.actors) {
      (void)id;
      unsigned count = 0;
      for (const auto &e : c.events(role))
        count += e.at("kind") == "ok";
      progress[role] = count;
    }
    if (action == "backup")
      backup_restore(c, recorder);
    else {
      auto original = container(backend);
      recorder.phase("inject");
      run(action == "crash"
              ? Args{"docker", "kill", "--signal", "KILL", original.at("Id")}
              : Args{"docker", "stop", "--time", "60", original.at("Id")});
      auto stopped = inspect(original.at("Id"));
      save(c.root / "stopped.json", stopped);
      require(stopped.at("State").at("Running") == false &&
                  stopped.at("State").at("ExitCode") ==
                      (action == "crash" ? 137 : 0),
              "Native fault did not occur");
      c.hold(recorder, "outage");
      recorder.phase("restart");
      compose({"up", "--detach", "--wait", backend});
      auto returned = container(backend);
      require(returned.at("State").at("StartedAt") !=
                  original.at("State").at("StartedAt"),
              "Database did not restart");
      save(c.root / "restarted.json", returned);
    }
    c.progress(progress);
    c.hold(recorder, "recovered");
    recorder.phase("final-verification");
    c.close();
    auto proof = reconcile(backend);
    Json restore_summary = nullptr;
    if (action == "backup") {
      auto restored = load(c.root / "restored-data.json");
      auto [attempted, ack] = histories(backend);
      (void)attempted;
      Ids observed = restored.at("observed_live_ids").get<Ids>();
      unsigned excluded = 0;
      for (auto id : ack)
        excluded += !observed.contains(id);
      restore_summary = {
          {"final_source_acks", ack.size()},
          {"snapshot_excluded_acks_at_case_end", excluded},
          {"required_pre_backup_acks", restored.at("required_acks")},
          {"missing_required_acks", restored.at("missing_required_acks")},
          {"scope", "Later excluded writes are snapshot RPO, not acknowledged "
                    "loss from the source."}};
    }
    Json after = Json::object();
    for (const auto &name : backends)
      after[name] = native_snapshot(name);
    auto other = backend == "cedar" ? "postgres" : "cedar";
    require(after[other]["container"]["State"]["StartedAt"] ==
                before[other]["container"]["State"]["StartedAt"],
            "Unrelated database restarted");
    save(c.root / "after.json", after);
    recorder.close();
    Json phases = Json::object(), gaps = Json::object();
    for (const auto &[role, id] : c.actors) {
      (void)id;
      auto events = journal(c.root / (role + ".jsonl"));
      for (const auto &p : c.phases)
        phases[role][p.at("name").get<std::string>()] =
            phase_summary(events, p.at("started_ns"), p.at("ended_ns"));
      for (const auto &name : {"baseline", "recovered"}) {
        auto metrics = phases[role][name];
        unsigned total = 0;
        for (const auto &m : metrics)
          total += m.at("count").get<unsigned>();
        auto okay = metrics["ok"]["count"].get<unsigned>();
        require(okay >= 5 && double(okay) / double(std::max(total, 1U)) >= .95,
                "Healthy phase missed95% success gate");
      }
      if (action != "backup")
        require(phases[role]["outage"]["fail"]["count"].get<unsigned>() +
                        phases[role]["outage"]["ambiguous"]["count"]
                            .get<unsigned>() >
                    0,
                "Actor did not observe stopped database");
      int64_t prior = 0;
      double gap = 0;
      for (const auto &e : events)
        if (e.at("kind") == "ok") {
          auto ended = e.at("ended_ns").get<int64_t>();
          if (prior)
            gap = std::max(gap, double(ended - prior) / 1e9);
          prior = ended;
        }
      gaps[role] = gap;
    }
    save(c.root / "result.json",
         {{"passed", true},
          {"backend", backend},
          {"action", action},
          {"verification", proof},
          {"restore_summary", restore_summary},
          {"phases", phases},
          {"longest_success_gap_seconds", gaps},
          {"gap_scope", "Same-VM timestamps include pacing/reconnect; not a "
                        "precise physical failure timestamp."},
          {"resources", summarize(c.root / "resources.jsonl")}});
  } catch (const std::exception &error) {
    save(c.root / "failure.json", {{"passed", false}, {"error", error.what()}});
    if (!Process::interrupted())
      try {
        compose({"up", "--detach", "--wait", backend});
        c.close();
      } catch (const std::exception &cleanup) {
        save(c.root / "cleanup-failure.json", {{"error", cleanup.what()}});
      }
    throw;
  }
}
} // namespace cedar
