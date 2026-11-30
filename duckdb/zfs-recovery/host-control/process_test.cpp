#include "process.hpp"
#include <cerrno>
#include <csignal>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <functional>
#include <iostream>
#include <sstream>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <thread>
#include <unistd.h>
using namespace ducklab;
namespace {
void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
void rejects(const std::function<void()> &action) {
  bool rejected = false;
  try {
    action();
  } catch (const std::exception &) {
    rejected = true;
  }
  require(rejected, "invalid ownership/evidence was accepted");
}
struct Fixture {
  fs::path root;
  Fixture() {
    char name[] = "host-process-test-XXXXXX";
    auto created = mkdtemp(name);
    if (!created)
      throw std::runtime_error("fixture create failed");
    root = fs::absolute(created);
  }
  ~Fixture() {
    // Delete only fixture-owned exact files, never a recursive tree.
    for (auto role : {"success", "failure", "timeout", "missing", "early-exit",
                      "normal-exit", "failure-descendant", "environment",
                      "bad-endpoint", "interrupt-term", "interrupt-int",
                      "cli-remote", "interrupt-finalization"}) {
      for (auto name : {"invocation.json", "command-result.json", "stdout",
                        "stderr", "heartbeat", "leader.pid"}) {
        std::error_code ignored;
        fs::remove(root / role / name, ignored);
      }
      for (auto name : {"invocation.json", "command-result.json", "stdout",
                        "stderr", "heartbeat", "leader.pid"}) {
        std::error_code ignored;
        fs::remove(root / role / "inner" / name, ignored);
      }
      std::error_code ignored;
      fs::remove(root / role / "inner", ignored);
      fs::remove(root / role / "after", ignored);
      fs::remove(root / role / "docker-config", ignored);
      fs::remove(root / role / "child", ignored);
      fs::remove(root / role / "contacted", ignored);
      fs::remove(root / role / "bin/docker", ignored);
      fs::remove(root / role / "bin", ignored);
      fs::remove(root / role, ignored);
    }
    std::error_code ignored;
    fs::remove(root, ignored);
  }
  fs::path directory(const std::string &name) {
    auto path = root / name;
    fs::create_directory(path);
    return path;
  }
};
int helper(int argc, char **argv) {
  const std::string mode = argv[1];
  if (mode == "--success") {
    std::cout << argv[2];
    std::cerr << "fixture stderr";
    return 0;
  }
  if (mode == "--finalization-output") {
    {
      std::ofstream pid(argv[2]);
      pid << getpid() << '\n';
    }
    // Bounded capture keeps post-reap hashing observable without a production
    // hook. The output is written in small chunks, not held in memory.
    const std::string block(65536, 'x');
    for (int index = 0; index < 1024; ++index)
      std::cout.write(block.data(), block.size());
    return std::cout ? 0 : 14;
  }
  if (mode == "--finalization-controller") {
    const fs::path root = argv[2];
    fs::create_directory(root / "inner");
    const auto pid_file = root / "leader.pid";
    bool delivered_before_publication = false;
    std::jthread interrupt([&](std::stop_token stop) {
      const auto deadline =
          std::chrono::steady_clock::now() + std::chrono::seconds(5);
      while (!stop.stop_requested() &&
             std::chrono::steady_clock::now() < deadline) {
        pid_t pid = -1;
        {
          std::ifstream stream(pid_file);
          std::string line;
          if (std::getline(stream, line) && !stream.eof()) {
            std::istringstream fields(line);
            fields >> pid;
          }
        }
        if (pid > 0) {
          siginfo_t info{};
          const auto observed = ::waitid(P_PID, static_cast<id_t>(pid), &info,
                                         WEXITED | WNOHANG | WNOWAIT);
          if ((observed == 0 && info.si_pid == pid) ||
              (observed < 0 && errno == ECHILD)) {
            delivered_before_publication =
                !fs::exists(root / "inner/command-result.json");
            if (delivered_before_publication)
              ::raise(SIGTERM);
            return;
          }
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
      }
    });
    const auto result = command({fs::canonical(argv[0]).string(),
                                 "--finalization-output", pid_file.string()},
                                root / "inner");
    interrupt.request_stop();
    interrupt.join();
    require(delivered_before_publication && interrupted(),
            "post-exit signal control missed the publication boundary");
    require(result["exit_code"] == 0 && result["reaped"] == true &&
                result["captures_finalized"] == true &&
                result["group_fenced"] == true && result["timed_out"] == false,
            "finalization control did not complete the native child/captures");
    require(result["interrupted"] == true && result["succeeded"] == false,
            "post-exit interruption published success");
    require(load(root / "inner/command-result.json") == result,
            "published interruption result differs");
    return 0;
  }
  if (mode == "--failure")
    return 7;
  if (mode == "--environment") {
    json result = json::object();
    for (auto key :
         {"DOCKER_HOST", "DOCKER_CONFIG", "DOCKER_CONTEXT", "DOCKER_TLS_VERIFY",
          "DOCKER_CERT_PATH", "COMPOSE_FILE", "AWS_CONFIG_FILE",
          "AWS_SHARED_CREDENTIALS_FILE", "AWS_EC2_METADATA_DISABLED"}) {
      const auto *value = std::getenv(key);
      result[key] = value ? json(value) : json(nullptr);
    }
    std::cout << result.dump();
    return 0;
  }
  if (mode == "--interrupt-controller") {
    const fs::path root = argv[2];
    fs::create_directory(root / "inner");
    fs::create_directory(root / "after");
    const int signal = std::stoi(argv[3]);
    std::jthread interrupt([signal] {
      std::this_thread::sleep_for(std::chrono::milliseconds(300));
      ::raise(signal);
    });
    auto result =
        command({fs::canonical(argv[0]).string(), "--timeout",
                 (root / "heartbeat").string()},
                root / "inner",
                {std::chrono::seconds(10), std::chrono::milliseconds(100),
                 std::chrono::seconds(1)});
    interrupt.join();
    require(result["interrupted"] == true && result["timed_out"] == false &&
                result["succeeded"] == false && result["group_fenced"] == true,
            "parent interruption did not fence children");
    rejects([&] {
      command({fs::canonical(argv[0]).string(), "--failure"}, root / "after");
    });
    require(!fs::exists(root / "after/invocation.json"),
            "command started after interruption");
    return 0;
  }
  if (mode == "--timeout" || mode == "--early-exit" ||
      mode == "--normal-exit" || mode == "--failure-descendant") {
    if (argc != 3)
      return 10;
    std::signal(SIGTERM, SIG_IGN);
    const auto pid = fork();
    if (pid < 0)
      return 11;
    if (pid == 0) {
      std::ofstream stream(argv[2], std::ios::binary);
      if (!stream)
        _exit(12);
      for (;;) {
        stream << 'x' << std::flush;
        std::cout << 'x' << std::flush;
        std::this_thread::sleep_for(std::chrono::milliseconds(10));
      }
    }
    if (mode == "--normal-exit" || mode == "--failure-descendant") {
      for (int attempt = 0; attempt < 100; ++attempt) {
        if (fs::exists(argv[2]) && fs::file_size(argv[2]) > 0)
          return mode == "--normal-exit" ? 0 : 7;
        std::this_thread::sleep_for(std::chrono::milliseconds(10));
      }
      return 13;
    }
    if (mode == "--early-exit") {
      // Parent exits only after SIGTERM; descendant deliberately ignores it.
      std::signal(SIGTERM, [](int) { _exit(0); });
    }
    for (;;)
      std::this_thread::sleep_for(std::chrono::milliseconds(10));
  }
  return 9;
}
} // namespace
int main(int argc, char **argv) {
  if (fs::path(argv[0]).filename() == "docker") {
    const char *marker = std::getenv("DUCKLAB_FAKE_CONTACT");
    if (marker) {
      std::ofstream stream(marker);
      stream << "unexpected contact";
    }
    return 99;
  }
  if (argc > 1)
    return helper(argc, argv);
  try {
    Fixture f;
    const auto executable = fs::canonical(argv[0]).string();
    auto success = f.directory("success");
    const std::string literal = "$(touch should-not-exist);literal'\\\"";
    auto result = command({executable, "--success", literal}, success);
    require(result["succeeded"] == true && result["exit_code"] == 0 &&
                result["reaped"] == true,
            "successful child failed");
    std::ifstream out(success / "stdout");
    require(std::string(std::istreambuf_iterator<char>(out), {}) == literal,
            "arguments were interpreted as shell code");
    require(result["stderr_sha256"] == sha256("fixture stderr"),
            "stderr not preserved");
    require(result["direct_child_resources"].contains("peak_rss_bytes"),
            "direct child memory scope missing");
    rejects([&] { command({executable, "--failure"}, success); });
    require(load(success / "command-result.json")["succeeded"] == true,
            "earlier result overwritten");
    auto failure = command({executable, "--failure"}, f.directory("failure"));
    require(failure["succeeded"] == false && failure["exit_code"] == 7,
            "nonzero exit hidden");
    auto missing =
        command({(f.root / "does-not-exist").string()}, f.directory("missing"));
    require(missing["succeeded"] == false && missing["spawn_errno"] == ENOENT,
            "spawn failure hidden");
    for (auto mode : {"timeout", "early-exit"}) {
      auto directory = f.directory(mode);
      auto result = command({executable, std::string("--") + mode,
                             (directory / "heartbeat").string()},
                            directory,
                            {std::chrono::milliseconds(400),
                             std::chrono::milliseconds(100),
                             std::chrono::milliseconds(1000)});
      require(result["timed_out"] == true && result["succeeded"] == false &&
                  result["reaped"] == true,
              "timeout classified as known success");
      require(result["group_signals"] == json::array({"SIGTERM", "SIGKILL"}),
              "owned process group was not escalated");
      require(fs::is_regular_file(directory / "heartbeat") &&
                  fs::file_size(directory / "heartbeat") > 0,
              "fault helper never ran");
      const auto size = fs::file_size(directory / "heartbeat");
      std::this_thread::sleep_for(std::chrono::milliseconds(100));
      require(fs::file_size(directory / "heartbeat") == size,
              "descendant survived process group fencing");
      require(result["elapsed_ns"].get<std::int64_t>() < 3'000'000'000,
              "fixture supervision exceeded bounded diagnostic deadline");
    }
    for (auto mode : {"normal-exit", "failure-descendant"}) {
      auto directory = f.directory(mode);
      auto result = command({executable, std::string("--") + mode,
                             (directory / "heartbeat").string()},
                            directory);
      require(result["group_fenced"] == true &&
                  result["captures_finalized"] == true &&
                  result["exit_code"] ==
                      (std::string(mode) == "normal-exit" ? 0 : 7),
              "completed leader descendant was not fenced");
      auto bytes = fs::file_size(directory / "heartbeat");
      std::this_thread::sleep_for(std::chrono::milliseconds(100));
      require(bytes > 0 && fs::file_size(directory / "heartbeat") == bytes &&
                  result["stdout_sha256"] == sha256_file(directory / "stdout"),
              "descendant changed a finalized capture");
    }
    {
      auto directory = f.directory("bad-endpoint");
      for (auto endpoint :
           {"", "tcp://remote.invalid:2375", "ssh://remote.invalid",
            "unix://remote.invalid/docker.sock",
            "unix:///missing/fixture.sock"}) {
        rejects([&] {
          auto environment = local_docker_environment(directory, endpoint);
          command({executable, "--success", "contacted"}, directory, {},
                  environment);
        });
        require(!fs::exists(directory / "invocation.json"),
                "Docker command launched before local endpoint guard");
      }
#ifdef __APPLE__
      char socket_directory[] = "/private/tmp/ducklab-socket-XXXXXX";
#else
      char socket_directory[] = "/tmp/ducklab-socket-XXXXXX";
#endif
      require(mkdtemp(socket_directory), "socket fixture directory failed");
      auto socket_path = fs::path(socket_directory) / "docker.sock";
      const auto descriptor = ::socket(AF_UNIX, SOCK_STREAM, 0);
      require(descriptor >= 0, "socket fixture create failed");
      sockaddr_un address{};
      address.sun_family = AF_UNIX;
      require(socket_path.string().size() < sizeof(address.sun_path),
              "socket fixture path too long");
      std::strcpy(address.sun_path, socket_path.c_str());
      require(::bind(descriptor, reinterpret_cast<sockaddr *>(&address),
                     sizeof(address)) == 0,
              "socket fixture bind failed");
      auto environment_directory = f.directory("environment");
      const auto environment = local_docker_environment(
          environment_directory, "unix://" + socket_path.string());
      // Only synthetic Docker/nonsecret discovery settings are injected.
      setenv("DOCKER_CONTEXT", "remote-fixture", 1);
      setenv("DOCKER_HOST", "tcp://remote.invalid:2375", 1);
      setenv("DOCKER_TLS_VERIFY", "1", 1);
      setenv("COMPOSE_FILE", "foreign-fixture.yml", 1);
      const auto observed = command({executable, "--environment"},
                                    environment_directory, {}, environment);
      require(observed["succeeded"] == true, "environment fixture failed");
      const auto actual = load(environment_directory / "stdout");
      require(actual["DOCKER_HOST"] == environment.at("DOCKER_HOST") &&
                  actual["DOCKER_CONFIG"] == environment.at("DOCKER_CONFIG"),
              "explicit local Docker environment lost");
      require(actual["DOCKER_CONTEXT"].is_null() &&
                  actual["DOCKER_TLS_VERIFY"].is_null() &&
                  actual["DOCKER_CERT_PATH"].is_null() &&
                  actual["COMPOSE_FILE"].is_null(),
              "inherited Docker/Compose override survived");
      require(actual["AWS_CONFIG_FILE"] == "/dev/null" &&
                  actual["AWS_SHARED_CREDENTIALS_FILE"] == "/dev/null" &&
                  actual["AWS_EC2_METADATA_DISABLED"] == "true",
              "credential discovery not disabled");
      unsetenv("DOCKER_CONTEXT");
      unsetenv("DOCKER_HOST");
      unsetenv("DOCKER_TLS_VERIFY");
      unsetenv("COMPOSE_FILE");
      ::close(descriptor);
      fs::remove(socket_path);
      fs::remove(socket_directory);
    }
    {
      auto directory = f.directory("cli-remote");
      fs::create_directory(directory / "bin");
      fs::create_symlink(executable, directory / "bin/docker");
      const auto cli =
          (fs::path(executable).parent_path() / "ducklab-host").string();
      const auto result = command(
          {cli, "inspect", "primary", (directory / "child").string()},
          directory, {},
          {{"PATH", (directory / "bin").string()},
           {"DUCKLAB_DOCKER_HOST", "tcp://remote.invalid:2375"},
           {"DOCKER_HOST", "tcp://remote.invalid:2375"},
           {"DOCKER_CONTEXT", "remote-fixture"},
           {"DUCKLAB_FAKE_CONTACT", (directory / "contacted").string()}});
      require(result["succeeded"] == false && result["exit_code"] == 1,
              "CLI accepted remote Docker endpoint");
      require(!fs::exists(directory / "contacted") &&
                  !fs::exists(directory / "child/invocation.json"),
              "CLI invoked Docker before local guard");
    }
    for (const auto &[name, signal] : std::vector<std::pair<std::string, int>>{
             {"interrupt-term", SIGTERM}, {"interrupt-int", SIGINT}}) {
      auto directory = f.directory(name);
      auto result = command({executable, "--interrupt-controller",
                             directory.string(), std::to_string(signal)},
                            directory);
      require(result["succeeded"] == true,
              "interrupted controller fixture failed");
      const auto bytes = fs::file_size(directory / "heartbeat");
      std::this_thread::sleep_for(std::chrono::milliseconds(100));
      require(bytes > 0 && bytes == fs::file_size(directory / "heartbeat"),
              "parent interruption left a live descendant");
    }
    {
      auto directory = f.directory("interrupt-finalization");
      const auto result =
          command({executable, "--finalization-controller", directory.string()},
                  directory);
      require(result["succeeded"] == true,
              "post-exit finalization interruption fixture failed");
    }
    const auto example = fs::canonical(f.root);
    json inspection = json::array(
        {{{"Id", "owned-id"},
          {"Image", "pinned-image"},
          {"State", {{"Running", false}}},
          {"Config",
           {{"Labels",
             {{"com.docker.compose.project", "duckdb-zfs-recovery"},
              {"com.docker.compose.service", "primary"},
              {"com.docker.compose.project.working_dir", example.string()}}}}},
          {"HostConfig",
           {{"NanoCpus", 2000000000},
            {"Memory", 3ULL * 1024 * 1024 * 1024},
            {"MemorySwap", 3ULL * 1024 * 1024 * 1024}}}}});
    require(inspect_owned(example, "primary", inspection)["cpus"] == 2.0,
            "owned resource readback failed");
    rejects([&] { inspect_owned(example, "standby", inspection); });
    inspection[0]["Config"]["Labels"]["com.docker.compose.project"] =
        "other-project";
    rejects([&] { inspect_owned(example, "primary", inspection); });
    inspection[0]["Config"]["Labels"]["com.docker.compose.project"] =
        "duckdb-zfs-recovery";
    inspection[0]["Config"]["Labels"]
              ["com.docker.compose.project.working_dir"] =
                  example.parent_path().string();
    rejects([&] { inspect_owned(example, "primary", inspection); });
    rejects([&] { inspect_owned(example, "primary", json::array()); });
    std::cout << "host command supervision controls passed\n";
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
