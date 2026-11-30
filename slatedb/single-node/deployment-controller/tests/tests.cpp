#include "controller.hpp"
#include <csignal>
#include <fstream>
#include <functional>
#include <iostream>
#include <sstream>
#include <thread>
#include <unistd.h>
namespace {
slate::Json fixture_ownership(const slate::fs::path &root) {
  using namespace slate;
  auto project = project_name(root);
  Json labels = {{"com.docker.compose.project", project}};
  Json volume = {{"Name", project + "_objects"},
                 {"CreatedAt", "original"},
                 {"Driver", "local"},
                 {"Mountpoint", "/owned"},
                 {"Labels", labels},
                 {"Options", nullptr}};
  Json network = {{"Name", project + "_lab"}, {"Id", std::string(64, 'b')},
                  {"Created", "original"},    {"Driver", "bridge"},
                  {"Internal", true},         {"Labels", labels},
                  {"IPAM", Json::object()}};
  return {{"containers", {{"object-store", std::string(64, 'a')}}},
          {"volumes", {{project + "_objects", volume}}},
          {"networks", {{project + "_lab", network}}}};
}
int fake_network_docker(const slate::fs::path &root, const slate::Args &args,
                        bool duplicate = true, bool absent = false) {
  using namespace slate;
  std::ofstream(root / "calls", std::ios::app) << Json(args).dump() << '\n';
  auto owned = fixture_ownership(root);
  auto project = project_name(root);
  if (args[0] == "context") {
    std::cout << "unix:///unused\n";
    return 0;
  }
  if (absent)
    return 0;
  if (args[0] == "image" && args[1] == "inspect") {
    auto expected = immutable_image(load(root / "results/workload-image.json"));
    if (args[2] != expected) {
      std::cout << "sha256:" << std::string(64, 'f') << '\n';
      return 0;
    }
    std::cout << expected << '\n';
    return 0;
  }
  if (args[0] == "compose") {
    auto expected = immutable_image(load(root / "results/workload-image.json"));
    if (!std::getenv("LAB_WORKLOAD_IMAGE") ||
        std::string(std::getenv("LAB_WORKLOAD_IMAGE")) != expected)
      return 91;
    replace(root / "used-image", expected);
    auto dir = root / "results/cases/run-1";
    Json result = {
        {"passed", true},         {"acknowledged", 100},
        {"stored_keys", 100},     {"logical_ack_value_bytes", 102400},
        {"ambiguous_present", 0}, {"missing_ack_sample", Json::array()}};
    seal_json(dir / ("verify-" + unique() + ".json"), result);
    seal_json(dir / ("cgroup-verify-" + unique() + ".json"),
              {{"cpu.stat", "usage_usec 10\n"},
               {"memory.peak", "1024"},
               {"memory.events", "oom 0\n"},
               {"io.stat", ""}});
    std::cout << result.dump() << '\n';
    return 0;
  }
  if (args[0] == "container" && args[1] == "ls" &&
      std::any_of(args.begin(), args.end(), [](const std::string &value) {
        return value.starts_with("name=");
      }))
    return 0;
  bool filtered = std::find(args.begin(), args.end(), "--filter") != args.end();
  if (args[1] == "ls") {
    if (args[0] == "container") {
      if (filtered)
        std::cout << owned["containers"]["object-store"].get<std::string>()
                  << '\n';
      else
        std::cout << Json::array({owned["containers"]["object-store"],
                                  project + "-object-store-1"})
                         .dump()
                  << '\n';
    } else if (args[0] == "volume")
      std::cout << project << "_objects\n";
    else if (args[0] == "network") {
      if (filtered)
        std::cout << std::string(64, 'b') << '\n';
      else {
        std::cout
            << Json::array({std::string(64, 'b'), project + "_lab"}).dump()
            << '\n';
        if (duplicate)
          std::cout
              << Json::array({std::string(64, 'c'), project + "_lab"}).dump()
              << '\n';
      }
    }
    return 0;
  }
  if (args[1] == "inspect") {
    Json value;
    if (args[0] == "container")
      value = {{"Id", std::string(64, 'a')},
               {"Config",
                {{"Labels",
                  {{"com.docker.compose.project", project},
                   {"com.docker.compose.service", "object-store"},
                   {"com.docker.compose.project.working_dir",
                    fs::canonical(root).string()}}}}}};
    else
      value = owned[args[0] + "s"][args[0] == "volume" ? project + "_objects"
                                                       : project + "_lab"];
    std::cout << Json::array({value}).dump() << '\n';
    return 0;
  }
  return 90;
}
void rejects(const std::function<void()> &action) {
  bool failed = false;
  try {
    action();
  } catch (const std::exception &) {
    failed = true;
  }
  slate::require(failed, "Expected rejection");
}
} // namespace
int main(int argc, char **argv) {
  using namespace slate;
  if (argc >= 4 && (std::string(argv[1]) == "--docker-network-fixture" ||
                    std::string(argv[1]) == "--docker-workload-fixture" ||
                    std::string(argv[1]) == "--docker-cleanup-fixture"))
    return fake_network_docker(
        fs::path(argv[2]), Args(argv + 3, argv + argc),
        std::string(argv[1]) == "--docker-network-fixture",
        std::string(argv[1]) == "--docker-cleanup-fixture");
  if (argc == 3 && std::string(argv[1]) == "--signal-fixture") {
    auto dir = fs::path(argv[2]);
    Process::observe_signals();
    Lock lock(dir / "lock");
    seal(dir / "controller-pid", std::to_string(getpid()));
    try {
      Process(dir).run(
          {"sh", "-c", "touch native-ready; (sleep 0.5; touch escaped) & wait"},
          std::chrono::seconds(20));
      return 3;
    } catch (const std::exception &) {
      seal(dir / "cancelled", "group fenced");
      return 0;
    }
  }
  try {
    require(
        sha256("abc") ==
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "SHA256 reference vector");
    Json fixture = {{"run", "run-1"},
                    {"rows", 100},
                    {"payload_bytes", 1024},
                    {"batch_size", 10}},
         done = {{"acknowledged_keys", 100}};
    complete("run-1", fixture, done);
    for (int count : {0, 1, 99, 101}) {
      auto wrong = done;
      wrong["acknowledged_keys"] = count;
      rejects([&] { complete("run-1", fixture, wrong); });
    }
    rejects([&] { complete("run-2", fixture, done); });
    for (const auto &field : Args{"rows", "payload_bytes", "batch_size"}) {
      auto wrong = fixture;
      wrong[field] = 1;
      rejects([&] { complete("run-1", wrong, done); });
    }
    for (const auto &name : Args{"../run-1", "run-", "run-abc", "run-1/../2"})
      rejects([&] { run_name(name); });
    Json observed = {
        {"passed", true},         {"acknowledged", 100},
        {"stored_keys", 100},     {"logical_ack_value_bytes", 102400},
        {"ambiguous_present", 0}, {"missing_ack_sample", Json::array()}};
    exact(observed);
    for (const auto &field :
         Args{"acknowledged", "stored_keys", "logical_ack_value_bytes",
              "ambiguous_present"}) {
      auto wrong = observed;
      wrong[field] = 1;
      rejects([&] { exact(wrong); });
    }
    auto wrong = observed;
    wrong["missing_ack_sample"] = Json::array({"missing"});
    rejects([&] { exact(wrong); });
    auto root = fs::canonical(fs::temp_directory_path()) /
                ("slate-controller-" + unique());
    require(fs::create_directory(root), "Temporary fixture already exists");
    auto foreign = root / "foreign";
    fs::create_directory(foreign);
    seal(foreign / "sentinel", "preserve");
    auto linked = root / "linked";
    fs::create_directory_symlink(foreign, linked);
    rejects([&] { Lock escaped(linked / "results"); });
    rejects([&] { seal(linked / "receipt", "new"); });
    rejects([&] { replace(linked / "report", "new"); });
    rejects([&] { read(linked / "sentinel"); });
    require(std::distance(fs::directory_iterator(foreign),
                          fs::directory_iterator{}) == 1 &&
                read(foreign / "sentinel") == "preserve",
            "Linked ancestor changed foreign state");
    for (int cutpoint = 0; cutpoint != 4; ++cutpoint) {
      auto results = root / ("reservation-" + std::to_string(cutpoint));
      fs::create_directory(results);
      Json intent = {{"archive", "1-2-3"}, {"proof", "original"}};
      auto archive = results / "retired/1-2-3";
      if (cutpoint >= 1)
        seal_json(results / "teardown.json", intent);
      if (cutpoint >= 2)
        fs::create_directories(archive);
      if (cutpoint >= 3)
        seal_json(archive / "archive-owner.json", intent);
      reserve_cleanup(results, intent);
      reserve_cleanup(results, intent);
      require(
          load(results / "teardown.json") == intent &&
              load(archive / "archive-owner.json") == intent,
          "Cleanup reservation cutpoint did not resume the original intent");
    }
    auto reservation_collision = root / "reservation-collision";
    fs::create_directories(reservation_collision / "retired/1-2-3");
    Json reserved = {{"archive", "1-2-3"}, {"proof", "original"}};
    rejects([&] { reserve_cleanup(reservation_collision, reserved); });
    require(!fs::exists(reservation_collision / "teardown.json"),
            "Unowned archive collision acquired a cleanup intent");
    fs::remove_all(reservation_collision / "retired");
    fs::create_directory_symlink(foreign, reservation_collision / "retired");
    rejects([&] { reserve_cleanup(reservation_collision, reserved); });
    require(!fs::exists(foreign / "1-2-3") &&
                !fs::exists(reservation_collision / "teardown.json"),
            "Linked archive parent acquired external state");
    {
      Lock first(root);
      rejects([&] { Lock second(root); });
    }
    {
      Lock released(root);
    }
    seal(root / "proof", "first");
    seal(root / "proof", "first");
    rejects([&] { seal(root / "proof", "replacement"); });
    replace(root / "report", "old");
    replace(root / "report", "complete-new");
    replace(root / "report", "complete-new");
    require(read(root / "report") == "complete-new", "Atomic report repeat");
    auto corpus = root / "case";
    fs::create_directory(corpus);
    seal_json(corpus / "fixture.json", fixture);
    seal_json(corpus / "done-a.json", done);
    seal(corpus / "a.jsonl", "ACK");
    auto proof = witness(corpus);
    replace(corpus / "a.jsonl", "ACK changed");
    require(witness(corpus) != proof, "Changed ACK witness accepted");
    Process process(root);
    auto guard = fs::path(__FILE__).parent_path().parent_path() /
                 "scripts/build-guard.sh";
    require(process.run({"sh", guard.string(), (linked / "build").string()},
                        std::chrono::seconds(2))
                    .code != 0,
            "Build guard accepted a linked ancestor");
    auto output =
        process.run({"sh", "-c", "printf out; printf err >&2; exit 7"},
                    std::chrono::seconds(2));
    require(output.code == 7 && output.out == "out" && output.err == "err",
            "Native capture failed");
    rejects([&] {
      process.run({"sh", "-c", "printf started; sleep 20"},
                  std::chrono::milliseconds(50));
    });
    auto escaped = root / "escaped";
    process.run({"sh", "-c",
                 "(sleep 0.2; touch \"$1\") >/dev/null 2>&1 & exit 0", "test",
                 escaped.string()},
                std::chrono::seconds(2));
    std::this_thread::sleep_for(std::chrono::milliseconds(350));
    require(!fs::exists(escaped), "Native descendant escaped fencing");
    // A retained cleanup can resume at every evidence-move boundary.
    const Args names{"cases",
                     "case",
                     "owner.json",
                     "workload-source.sha256",
                     "workload-image.json",
                     "verified-teardown"};
    for (std::size_t moved = 0; moved <= names.size(); ++moved) {
      auto results = root / ("archive-" + std::to_string(moved));
      auto archive = results / "retired/123";
      fs::create_directories(archive);
      Json intent = {{"archive", "123"}, {"proof", "immutable"}};
      seal_json(archive / "archive-owner.json", intent);
      for (const auto &name : names) {
        if (name == "cases") {
          fs::create_directory(results / name);
          seal(results / name / "original", "data");
        } else
          seal(results / name, "original " + name);
      }
      for (std::size_t i = 0; i < moved; ++i)
        fs::rename(results / names[i], archive / names[i]);
      archive_files(results, intent);
      archive_files(results, intent);
      for (const auto &name : names)
        require(!fs::exists(results / name) && fs::exists(archive / name),
                "Interrupted archive lost evidence");
      auto wrong = intent;
      wrong["proof"] = "foreign";
      rejects([&] { archive_files(results, wrong); });
    }
    auto example = root / "slatedb/single-node",
         source = root / "slatedb/writer-fencing/kv-workload";
    fs::create_directories(example);
    fs::create_directories(source / "src");
    fs::create_directories(source / "target");
    for (const auto &name : Args{"Cargo.toml", "Cargo.lock", "Dockerfile",
                                 ".dockerignore", "src/main.rs"})
      seal(source / name, "original");
    seal(source / "target/ignored-large", "excluded");
    fs::create_symlink("../writer-fencing/kv-workload",
                       example / "kv-workload");
    auto manifest = materialize(example);
    require(manifest == read(example / ".build/source.sha256"),
            "Source manifest publication");
    require(!fs::exists(example / ".build/kv-workload/target"),
            "Build artifact was materialized");
    replace(source / "src/main.rs", "changed");
    require(materialize(example) != manifest,
            "Cached image source invalidation");
    seal(source / "src/unhashed.json", "untracked compile input");
    rejects([&] { materialize(example); });
    fs::remove(source / "src/unhashed.json");
    fs::create_directory_symlink(root, source / "external");
    rejects([&] { materialize(example); });
    fs::remove(source / "external");
    auto original_source = tree_hashes(source);
    fs::remove_all(example / ".build");
    fs::create_directory_symlink("../writer-fencing", example / ".build");
    rejects([&] { materialize(example); });
    require(tree_hashes(source) == original_source,
            "Symlinked build parent damaged tracked source fixture");
    fs::remove(example / ".build");
    materialize(example);
    fs::remove_all(example / ".build/kv-workload");
    fs::create_directory_symlink(source, example / ".build/kv-workload");
    rejects([&] { materialize(example); });
    require(tree_hashes(source) == original_source,
            "Symlinked context damaged tracked source fixture");
    fs::create_directory_symlink(corpus, root / "case-link");
    rejects([&] { tree_hashes(root / "case-link"); });
    fs::create_directory(root / "case-parent");
    fs::create_directory_symlink(corpus, root / "case-parent/run-1");
    rejects([&] { tree_hashes(root / "case-parent"); });
    auto pinned = std::string("sha256:") + std::string(64, 'a');
    require(immutable_image({{"id", pinned}}) == pinned,
            "Immutable image receipt changed");
    rejects([&] { immutable_image({{"id", "workload:local"}}); });
    Json networks = {{"owned", {{"Id", "original"}}}};
    check_network_names(networks,
                        Json::array({Json::array({"original", "owned"})}));
    rejects([&] {
      check_network_names(networks,
                          Json::array({Json::array({"original", "owned"}),
                                       Json::array({"foreign", "owned"})}));
    });
    rejects([&] {
      check_network_names(networks,
                          Json::array({Json::array({"foreign", "owned"})}));
    });
    auto observations = root / "resource-observations";
    fs::create_directory(observations);
    require(resource_observation(observations, {},
                                 "cgroup-verify-")["complete"] == false,
            "Missing native counter capture was reported measured");
    seal_json(observations / "cgroup-verify-1.json",
              {{"cpu.stat", "usage_usec 10\n"},
               {"memory.peak", "1024"},
               {"memory.events", {{"unavailable", "not exposed"}}},
               {"io.stat", ""}});
    auto captured = resource_observation(observations, {}, "cgroup-verify-");
    require(
        captured["complete"] == true &&
            captured["observed_new_captures"] == 1 &&
            captured["captures"]["cgroup-verify-1.json"]["unavailable_fields"]
                    .size() == 2,
        "Native resource capture availability was fabricated");
    require(resource_observation(observations, {"cgroup-verify-1.json"},
                                 "cgroup-verify-")["complete"] == false,
            "Old resource capture reused as a fresh one");

    auto summary_cases = root / "summary-cases";
    auto summary_dir = summary_cases / "run-1";
    fs::create_directories(summary_dir);
    fs::copy_file(observations / "cgroup-verify-1.json",
                  summary_dir / "cgroup-verify-1.json");
    auto original_observation =
        resource_observation(summary_dir, {}, "cgroup-verify-");
    seal_json(summary_dir / "resources-1.json", original_observation);
    auto retained_summary =
        resource_summary(summary_cases, "run-1", tree_hashes(summary_cases));
    require(retained_summary["single_retained_capture_invocations"] == 1 &&
                retained_summary["available_fields"] == 2 &&
                retained_summary["unavailable_fields"] == 2,
            "Actual retained resource coverage was lost");
    fs::remove(summary_dir / "cgroup-verify-1.json");
    auto missing_summary =
        resource_summary(summary_cases, "run-1", tree_hashes(summary_cases));
    require(missing_summary["single_retained_capture_invocations"] == 0 &&
                missing_summary["available_fields"] == 0 &&
                missing_summary["unavailable_fields"] == 4,
            "Missing invocation capture was credited from stale observation");
    seal_json(summary_dir / "cgroup-verify-1.json", {{"cpu.stat", "changed"}});
    auto changed_summary =
        resource_summary(summary_cases, "run-1", tree_hashes(summary_cases));
    require(changed_summary["single_retained_capture_invocations"] == 0 &&
                changed_summary["available_fields"] == 0 &&
                changed_summary["unavailable_fields"] == 4,
            "Changed invocation capture was credited from stale observation");
    // Exercise fresh resource preflight through the public lifecycle with a
    // fake native executable. No Docker daemon is contacted.
    auto collision = root / "collision";
    require(fs::create_directory(collision), "Collision fixture exists");
    fs::create_directories(collision / "results");
    fs::create_directory(collision / "bin");
    auto fake = collision / "bin/docker";
    auto script =
        std::string("#!/bin/sh\n") + "printf '%s\\n' \"$*\" >> \"" +
        (collision / "calls").string() + "\"\n" +
        "if [ \"$1\" = context ]; then printf 'unix:///unused\\n'; exit 0; "
        "fi\n" +
        "case \"$*\" in *label=*) exit 0;; esac\n" +
        "if [ \"$1\" = volume ] && [ \"$2\" = ls ]; then printf '%s\\n' \"" +
        project_name(collision) + "_objects\"; exit 0; fi\nexit 0\n";
    seal(fake, script);
    fs::permissions(fake, fs::perms::owner_all);
    auto previous_path = std::string(std::getenv("PATH"));
    auto fake_path = (collision / "bin").string() + ":" + previous_path;
    require(::setenv("PATH", fake_path.c_str(), 1) == 0,
            "Cannot set fixture executable path");
    rejects([&] { Lab(collision).run("docker-up"); });
    require(::setenv("PATH", previous_path.c_str(), 1) == 0,
            "Cannot restore fixture executable path");
    auto calls = read(collision / "calls");
    require(calls.find("pull") == std::string::npos &&
                calls.find("create") == std::string::npos &&
                calls.find(" rm ") == std::string::npos,
            "Fresh preflight mutated colliding resources");
    auto network_root = root / "network-collision";
    fs::create_directories(network_root / "results/cases/run-1");
    fs::create_directory(network_root / "bin");
    auto native_owner = fixture_ownership(network_root);
    auto native_case = network_root / "results/cases/run-1";
    seal_json(native_case / "fixture.json", fixture);
    seal_json(native_case / "done-a.json", done);
    seal(native_case / "a.jsonl", "original ACKs");
    seal(network_root / "results/case", "run-1");
    seal_json(network_root / "results/owner.json", native_owner);
    seal(network_root / "results/workload-source.sha256", "source manifest");
    Json image = {{"id", pinned},
                  {"manifest_sha256", sha256("source manifest")}};
    seal_json(network_root / "results/workload-image.json", image);
    auto native_proof = witness(native_case);
    seal(network_root / "results/verified-teardown", native_proof);
    Json intent = {{"archive", "123"},
                   {"run", "run-1"},
                   {"proof", native_proof},
                   {"ownership", native_owner},
                   {"workload_image", image},
                   {"workload_source_sha256", sha256("source manifest")},
                   {"case_files", tree_hashes(network_root / "results/cases")}};
    fs::create_directories(network_root / "results/retired/123");
    seal_json(network_root / "results/retired/123/archive-owner.json", intent);
    seal_json(network_root / "results/teardown.json", intent);
    auto network_fake = network_root / "bin/docker";
    seal(network_fake, "#!/bin/sh\nexec \"" + fs::canonical(argv[0]).string() +
                           "\" --docker-network-fixture \"" +
                           network_root.string() + "\" \"$@\"\n");
    fs::permissions(network_fake, fs::perms::owner_all);
    auto network_path = (network_root / "bin").string() + ":" + previous_path;
    ::setenv("PATH", network_path.c_str(), 1);
    std::string failure;
    try {
      Lab(network_root).run("docker-down");
    } catch (const std::exception &error) {
      failure = error.what();
    }
    ::setenv("PATH", previous_path.c_str(), 1);
    require(failure.find("Duplicate or replaced global owned network name") !=
                std::string::npos,
            "Fake duplicate-network case did not reach the intended ownership "
            "gate: " +
                failure);
    std::istringstream native_calls(read(network_root / "calls"));
    std::string native_line;
    while (std::getline(native_calls, native_line)) {
      auto call = Json::parse(native_line).get<Args>();
      require(std::find(call.begin(), call.end(), "rm") == call.end(),
              "Cleanup removed resources before detecting duplicate global "
              "network name");
    }
    // Matching contents do not turn external symlinks into owned sources.
    for (const auto &name : Args{"case", "owner.json", "workload-source.sha256",
                                 "workload-image.json", "verified-teardown"}) {
      auto active = network_root / "results" / name;
      auto bytes = read(active);
      auto external = root / ("external-" + name);
      seal(external, bytes);
      fs::remove(active);
      fs::create_symlink(external, active);
      ::setenv("PATH", network_path.c_str(), 1);
      std::string reason;
      try {
        Lab(network_root).run("docker-down");
      } catch (const std::exception &error) {
        reason = error.what();
      }
      ::setenv("PATH", previous_path.c_str(), 1);
      require(reason.find("real owned type") != std::string::npos,
              "Cleanup followed external top-level source link: " + name + " " +
                  reason);
      require(read(external) == bytes, "External source sentinel changed");
      fs::remove(active);
      seal(active, bytes);
    }
    auto external_cases = root / "external-cases";
    fs::rename(network_root / "results/cases", external_cases);
    fs::create_directory_symlink(external_cases,
                                 network_root / "results/cases");
    ::setenv("PATH", network_path.c_str(), 1);
    std::string directory_reason;
    try {
      Lab(network_root).run("docker-down");
    } catch (const std::exception &error) {
      directory_reason = error.what();
    }
    ::setenv("PATH", previous_path.c_str(), 1);
    require(directory_reason.find("real owned type") != std::string::npos,
            "Cleanup followed external top-level cases directory");
    fs::remove(network_root / "results/cases");
    fs::rename(external_cases, network_root / "results/cases");
    auto case_bytes = read(network_root / "results/case");
    fs::remove(network_root / "results/case");
    fs::create_symlink(root / "missing-external",
                       network_root / "results/case");
    ::setenv("PATH", network_path.c_str(), 1);
    std::string broken_reason;
    try {
      Lab(network_root).run("docker-down");
    } catch (const std::exception &error) {
      broken_reason = error.what();
    }
    ::setenv("PATH", previous_path.c_str(), 1);
    require(broken_reason.find("real owned type") != std::string::npos,
            "Broken source link was treated as absent");
    fs::remove(network_root / "results/case");
    seal(network_root / "results/case", case_bytes);
    std::istringstream linked_calls(read(network_root / "calls"));
    while (std::getline(linked_calls, native_line)) {
      auto call = Json::parse(native_line).get<Args>();
      require(std::find(call.begin(), call.end(), "rm") == call.end(),
              "Source-link rejection occurred after native deletion");
    }
    // Simulate a retagged local image: only the sealed ID is allowed by the
    // fake engine. An old tag-based task would fail this public test() path.
    fs::remove(network_root / "results/teardown.json");
    replace(network_fake, "#!/bin/sh\nexec \"" +
                              fs::canonical(argv[0]).string() +
                              "\" --docker-workload-fixture \"" +
                              network_root.string() + "\" \"$@\"\n");
    fs::permissions(network_fake, fs::perms::owner_all);
    ::setenv("PATH", network_path.c_str(), 1);
    std::exception_ptr workload_error;
    try {
      Lab(network_root).run("test");
    } catch (...) {
      workload_error = std::current_exception();
    }
    ::setenv("PATH", previous_path.c_str(), 1);
    if (workload_error)
      std::rethrow_exception(workload_error);
    require(read(network_root / "used-image") == pinned,
            "Writer/verifier used a mutable image tag instead of sealed ID");
    // A crash before report publication leaves a private partial temporary in
    // the owned archive. Retry must ignore its bytes and publish fresh
    // evidence.
    auto retry_intent = intent;
    retry_intent["archive"] = "456";
    retry_intent["case_files"] = tree_hashes(network_root / "results/cases");
    auto retry_archive = network_root / "results/retired/456";
    fs::create_directory(retry_archive);
    seal_json(retry_archive / "archive-owner.json", retry_intent);
    seal_json(network_root / "results/teardown.json", retry_intent);
    fs::create_directory(network_root / "reports");
    seal(network_root / "reports/SMOKE.json", "historical measured report");
    seal(retry_archive / ".controller-123-456-0",
         "partial private publisher bytes");
    replace(network_fake, "#!/bin/sh\nexec \"" +
                              fs::canonical(argv[0]).string() +
                              "\" --docker-cleanup-fixture \"" +
                              network_root.string() + "\" \"$@\"\n");
    fs::permissions(network_fake, fs::perms::owner_all);
    auto expect_archive_rejected = [&](const std::string &fragment) {
      ::setenv("PATH", network_path.c_str(), 1);
      std::string reason;
      try {
        Lab(network_root).run("docker-down");
      } catch (const std::exception &error) {
        reason = error.what();
      }
      ::setenv("PATH", previous_path.c_str(), 1);
      require(reason.find(fragment) != std::string::npos,
              "Archive type/staging gate not reached: " + reason);
    };
    auto external_report = root / "external-report";
    seal(external_report, "matching output sentinel");
    fs::create_symlink(external_report, retry_archive / "report.json");
    expect_archive_rejected("real owned type");
    fs::remove(retry_archive / "report.json");
    fs::create_symlink(external_report,
                       retry_archive / ".controller-123-456-1");
    expect_archive_rejected("real owned type");
    fs::remove(retry_archive / ".controller-123-456-1");
    fs::create_directory(retry_archive / ".controller-123-456-2");
    expect_archive_rejected("real owned type");
    fs::remove(retry_archive / ".controller-123-456-2");
    seal(retry_archive / ".controller-unknown", "unrelated");
    expect_archive_rejected("Foreign archive");
    fs::remove(retry_archive / ".controller-unknown");
    require(read(external_report) == "matching output sentinel",
            "Archive gate changed external output sentinel");
    ::setenv("PATH", network_path.c_str(), 1);
    std::exception_ptr retry_error;
    try {
      Lab(network_root).run("docker-down");
      Lab(network_root).run("docker-down");
    } catch (...) {
      retry_error = std::current_exception();
    }
    ::setenv("PATH", previous_path.c_str(), 1);
    if (retry_error)
      std::rethrow_exception(retry_error);
    require(read(retry_archive / ".controller-123-456-0") ==
                "partial private publisher bytes",
            "Retry consumed private partial bytes");
    require(load(network_root / "results/SMOKE.json").at("source_sha256") ==
                    native_proof &&
                !fs::exists(network_root / "results/teardown.json"),
            "Publication retry did not finish verified cleanup");
    require(read(network_root / "reports/SMOKE.json") ==
                "historical measured report",
            "Repeated cleanup replaced tracked historical measurements");
    for (int signal : {SIGINT, SIGTERM}) {
      auto dir = root / ("signal-" + std::to_string(signal));
      require(fs::create_directory(dir), "Signal fixture collision");
      std::exception_ptr error;
      std::thread fixture_process([&] {
        try {
          auto result = process.run({fs::canonical(argv[0]).string(),
                                     "--signal-fixture", dir.string()},
                                    std::chrono::seconds(5));
          require(result.code == 0, "Signal fixture failed");
        } catch (...) {
          error = std::current_exception();
        }
      });
      auto deadline =
          std::chrono::steady_clock::now() + std::chrono::seconds(3);
      while (!fs::exists(dir / "native-ready") &&
             std::chrono::steady_clock::now() < deadline)
        std::this_thread::sleep_for(std::chrono::milliseconds(10));
      if (fs::exists(dir / "native-ready"))
        ::kill(std::stoi(read(dir / "controller-pid")), signal);
      fixture_process.join();
      if (error)
        std::rethrow_exception(error);
      require(fs::exists(dir / "cancelled"),
              "Signal did not complete controlled cancellation");
      std::this_thread::sleep_for(std::chrono::milliseconds(550));
      require(!fs::exists(dir / "escaped"), "Signal released native writer");
      {
        Lock released(dir / "lock");
      }
    }
    fs::remove_all(root);
    std::cout << "Completion, exact readback, immutable evidence, lock, "
                 "process deadline and descendant tests passed\n";
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
