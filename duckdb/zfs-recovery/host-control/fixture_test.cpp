#include "fixture.hpp"
#include <algorithm>
#include <cstdlib>
#include <fstream>
#include <functional>
#include <iostream>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
using namespace ducklab;
namespace {
void require(bool ok, const char *message) {
  if (!ok)
    throw std::runtime_error(message);
}
void rejects(const std::function<void()> &action) {
  bool rejected = false;
  try {
    action();
  } catch (const std::exception &) {
    rejected = true;
  }
  require(rejected, "invalid fixture identity accepted");
}
json snapshot(const fs::path &example) {
  json result{{"daemon",
               {{"ID", "retained-daemon-id"},
                {"DockerRootDir", "/var/lib/docker"},
                {"OSType", "linux"}}},
              {"volumes", json::array()},
              {"containers", json::array()}};
  for (const auto &role : {std::string("primary"), std::string("standby")}) {
    const auto name = "duckdb-zfs-recovery_" + role;
    const auto mount = "/var/lib/docker/volumes/" + name + "/_data";
    result["volumes"].push_back(
        {{"Name", name},
         {"CreatedAt", "2026-11-22T00:00:00Z"},
         {"Mountpoint", mount},
         {"Driver", "local"},
         {"Scope", "local"},
         {"Options", nullptr},
         {"Labels",
          {{"com.docker.compose.project", "duckdb-zfs-recovery"},
           {"com.docker.compose.volume", role}}}});
    result["containers"].push_back(
        {{"Id", role + "-container-id"},
         {"Name", "/duckdb-zfs-recovery-" + role + "-1"},
         {"Image", "pinned-image"},
         {"State", {{"Running", false}}},
         {"HostConfig",
          {{"NanoCpus", 2000000000},
           {"Memory", 3221225472LL},
           {"MemorySwap", 3221225472LL}}},
         {"Config",
          {{"Labels",
            {{"com.docker.compose.project", "duckdb-zfs-recovery"},
             {"com.docker.compose.service", role},
             {"com.docker.compose.project.working_dir", example.string()}}}}},
         {"Mounts", json::array({{{"Type", "volume"},
                                  {"Name", name},
                                  {"Source", mount},
                                  {"Driver", "local"},
                                  {"Destination", "/state"},
                                  {"RW", true}}})}});
  }
  return result;
}
int fake_docker(int argc, char **argv) {
  if (argc < 6 || std::string(argv[1]) != "--host" ||
      std::string(argv[3]) != "--config" || std::getenv("DOCKER_CONTEXT"))
    return 80;
  const char *input = std::getenv("DUCKLAB_FIXTURE_INPUT");
  if (!input)
    return 81;
  const fs::path path = input;
  int counter = 0;
  {
    std::ifstream stream(path.string() + ".counter");
    stream >> counter;
  }
  {
    std::ofstream stream(path.string() + ".counter");
    stream << counter + 1;
  }
  const auto data = load(path);
  const auto &value = data.at(counter < 3 ? "before" : "after");
  if (!std::getenv("DOCKER_HOST") || !std::getenv("DOCKER_CONFIG") ||
      std::string(argv[2]) != std::getenv("DOCKER_HOST") ||
      std::string(argv[4]) != std::getenv("DOCKER_CONFIG"))
    return 83;
  const std::string action = argv[5];
  if (action == "info")
    std::cout << value.at("daemon");
  else if (action == "volume" && argc == 9 &&
           std::string(argv[6]) == "inspect" &&
           std::string(argv[7]) == "duckdb-zfs-recovery_primary" &&
           std::string(argv[8]) == "duckdb-zfs-recovery_standby")
    std::cout << value.at("volumes");
  else if (action == "inspect" && argc == 8 &&
           std::string(argv[6]) == "duckdb-zfs-recovery-primary-1" &&
           std::string(argv[7]) == "duckdb-zfs-recovery-standby-1")
    std::cout << value.at("containers");
  else
    return 82;
  return 0;
}
void fixture_test(const fs::path &executable) {
  char name[] = "fixture-identity-test-XXXXXX";
  const auto created = mkdtemp(name);
  require(created, "cannot create owned fixture");
  const auto root = fs::canonical(created);
  const auto example = fs::canonical(DUCKLAB_ROOT);
  auto original = snapshot(example);
  auto proof = fixture_identity(example, original, original);
  require(proof["volumes"].size() == 2 &&
              proof["volumes"]["primary"].size() == 3,
          "legacy volume identity shape changed");
  for (const auto &mutate : std::vector<std::function<void(json &)>>{
           [](json &v) { v["daemon"]["ID"] = "another-daemon"; },
           [](json &v) { v["volumes"][0]["CreatedAt"] = "replacement"; },
           [](json &v) { v["containers"][0]["Id"] = "replacement"; },
           [](json &v) { v["volumes"].push_back(v["volumes"][0]); },
           [](json &v) { v["volumes"][1] = v["volumes"][0]; },
           [](json &v) { v["volumes"][0]["Name"] = "foreign"; },
           [](json &v) {
             v["volumes"][0]["Options"] = {{"device", "/foreign"}};
           },
           [](json &v) { v["volumes"][0]["Mountpoint"] = "/foreign"; },
           [](json &v) {
             v["containers"][0]["Config"]["Labels"]
              ["com.docker.compose.project.working_dir"] = "/";
           },
           [](json &v) {
             v["containers"][0]["Mounts"][0]["Name"] =
                 "duckdb-zfs-recovery_standby";
           },
           [](json &v) { v["containers"][0]["Mounts"][0]["RW"] = false; },
           [](json &v) {
             v["containers"][0]["Mounts"].push_back(
                 v["containers"][0]["Mounts"][0]);
           }}) {
    auto changed = original;
    mutate(changed);
    rejects([&] { fixture_identity(example, original, changed); });
  }
  // The actual CLI is exercised with a fake Docker executable and an owned
  // Unix socket node. No server accepts connections and no Docker client runs.
  fs::create_directory(root / "bin");
  fs::create_symlink(executable, root / "bin/docker");
  const auto input = root / "snapshots.json";
  {
    std::ofstream stream(input);
    stream << json{{"before", original}, {"after", original}};
  }
#ifdef __APPLE__
  char socket_name[] = "/private/tmp/ducklab-fixture-XXXXXX";
#else
  char socket_name[] = "/tmp/ducklab-fixture-XXXXXX";
#endif
  require(mkdtemp(socket_name), "cannot create socket fixture");
  const auto socket_path = fs::path(socket_name) / "docker.sock";
  const auto descriptor = ::socket(AF_UNIX, SOCK_STREAM, 0);
  require(descriptor >= 0, "cannot create local socket node");
  sockaddr_un address{};
  address.sun_family = AF_UNIX;
  const auto path = socket_path.string();
  require(path.size() < sizeof(address.sun_path), "socket path too long");
  std::copy(path.begin(), path.end(), address.sun_path);
  require(::bind(descriptor, reinterpret_cast<sockaddr *>(&address),
                 sizeof(address)) == 0,
          "cannot bind fixture socket");
  const auto cli = executable.parent_path() / "ducklab-host";
  const auto evidence = root / "evidence";
  fs::create_directory(root / "launcher");
  const auto result =
      command({cli.string(), "fixture-identity", evidence.string()},
              root / "launcher", {},
              {{"PATH", (root / "bin").string()},
               {"DUCKLAB_DOCKER_HOST", "unix://" + socket_path.string()},
               {"DUCKLAB_FIXTURE_INPUT", input.string()},
               {"DOCKER_CONTEXT", "remote-context-must-be-scrubbed"}});
  require(result["succeeded"] == true, "native fixture CLI failed");
  const auto observed = load(root / "launcher/stdout");
  require(observed["volumes"] == proof["volumes"] &&
              observed["daemon"] == proof["daemon"],
          "CLI identity differs from independent volume shape");
  require(load(evidence / "fixture-identity.json") == observed,
          "published identity differs from CLI response");
  int calls = 0;
  {
    std::ifstream stream(input.string() + ".counter");
    stream >> calls;
  }
  require(calls == 6, "expected exactly six read-only observations");
  auto changed = original;
  changed["daemon"]["ID"] = "replacement-daemon";
  const auto changed_input = root / "changed-snapshots.json";
  {
    std::ofstream stream(changed_input);
    stream << json{{"before", original}, {"after", changed}};
  }
  fs::create_directory(root / "changed-launcher");
  const auto changed_result = command(
      {cli.string(), "fixture-identity", (root / "changed-evidence").string()},
      root / "changed-launcher", {},
      {{"PATH", (root / "bin").string()},
       {"DUCKLAB_DOCKER_HOST", "unix://" + socket_path.string()},
       {"DUCKLAB_FIXTURE_INPUT", changed_input.string()}});
  require(changed_result["succeeded"] == false &&
              !fs::exists(root / "changed-evidence/fixture-identity.json"),
          "daemon replacement published a fixture proof");
  fs::create_directory(root / ".build");
  fs::create_directory_symlink(root, root / ".build/alias");
  rejects(
      [&] { fresh_host_evidence(root, root / ".build/alias/new-evidence"); });
  rejects([&] { fresh_host_evidence(example, root / "launcher"); });
  rejects([&] {
    fresh_host_evidence(example, socket_path.parent_path() / "outside");
  });
  ::close(descriptor);
  fs::remove(socket_path);
  fs::remove(socket_name);
  // Retain raw fake responses/CLI evidence under this example's ignored build.
  std::cout << "fixture identity controls passed; retained " << root << '\n';
}
} // namespace
int main(int argc, char **argv) {
  if (fs::path(argv[0]).filename() == "docker")
    return fake_docker(argc, argv);
  try {
    fixture_test(fs::canonical(argv[0]));
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
