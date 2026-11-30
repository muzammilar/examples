#include "boot.hpp"
#include "process.hpp"
#include <algorithm>
#include <cerrno>
#include <csignal>
#include <fstream>
#include <functional>
#include <iostream>
#include <sys/stat.h>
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
  require(rejected, "unsafe VM state accepted");
}
struct Fixture {
  boot::Configuration config{"ducklab-primary", 16};
  const std::string key =
      "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample fixture";
  Fixture() {
    char path[] = "vm-boot-test-XXXXXX";
    auto created = mkdtemp(path);
    if (!created)
      throw std::runtime_error("create fixture failed");
    config.state = fs::canonical(created);
    config.public_key = config.state / "public-key";
    config.base = config.state / "base.qcow2";
    config.firmware = config.state / "firmware";
    write("public-key", key + "\n");
    write("base.qcow2", "base");
    write("firmware", "firmware");
  }
  ~Fixture() {
    for (auto name :
         {"os.qcow2", "data0.qcow2", "data1.qcow2", "replacement.qcow2",
          "seed.img", "layout.json", "user-data", "meta-data", "public-key",
          "base.qcow2", "firmware", ".vm-owner.lock", "hardlink", "alias",
          "heartbeat", "invocation.json", "command-result.json", "stdout",
          "stderr"}) {
      std::error_code ignored;
      fs::remove(config.state / name, ignored);
    }
    std::error_code ignored;
    fs::remove(config.state, ignored);
  }
  void write(const std::string &name, const std::string &value) {
    std::ofstream out(config.state / name, std::ios::binary);
    out << value;
    if (!out)
      throw std::runtime_error("fixture write failed");
  }
  void retained() {
    for (auto name : {"os.qcow2", "data0.qcow2", "data1.qcow2",
                      "replacement.qcow2", "seed.img"})
      write(name, "fixture-artifact");
    write("layout.json",
          json{{"version", 2}, {"disk_gib", config.disk_gib}}.dump());
    write("meta-data", boot::metadata(config).dump());
    write("user-data",
          "#cloud-config\n" + boot::cloud_config(config, key).dump());
  }
};
volatile sig_atomic_t sent = 0;
void stop_helper(int) { sent = 1; }
int helper(const fs::path &heartbeat, int exit_code = -1) {
  // Leader stops during SIGTERM; descendant intentionally ignores termination.
  std::signal(SIGTERM, stop_helper);
  const auto child = fork();
  if (child < 0)
    return 9;
  if (child == 0) {
    std::signal(SIGTERM, SIG_IGN);
    std::ofstream out(heartbeat, std::ios::binary);
    // Bound a broken-supervisor regression's orphan lifetime too.
    for (int index = 0; index < 500; ++index) {
      out << 'x' << std::flush;
      std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
    _exit(0);
  }
  // Prove the descendant started before allowing a normal/nonzero leader exit.
  while (!fs::exists(heartbeat) || fs::file_size(heartbeat) == 0)
    std::this_thread::sleep_for(std::chrono::milliseconds(10));
  if (exit_code >= 0)
    return exit_code;
  while (!sent)
    std::this_thread::sleep_for(std::chrono::milliseconds(10));
  return 0;
}
void isolated(const std::function<void()> &test) {
  const auto child = fork();
  if (child < 0)
    throw std::runtime_error("fork isolated signal control");
  if (child == 0) {
    try {
      test();
      _exit(0);
    } catch (const std::exception &error) {
      std::cerr << error.what() << '\n';
      _exit(1);
    }
  }
  int status;
  pid_t reaped;
  do {
    reaped = waitpid(child, &status, 0);
  } while (reaped < 0 && errno == EINTR);
  require(reaped == child && WIFEXITED(status) && WEXITSTATUS(status) == 0,
          "isolated console supervision control failed");
}
} // namespace
int main(int argc, char **argv) {
  if (argc == 3) {
    const std::string mode = argv[1];
    if (mode == "--helper")
      return helper(argv[2]);
    if (mode == "--helper-exit0" || mode == "--helper-exit7")
      return helper(argv[2], mode == "--helper-exit0" ? 0 : 7);
    if (mode == "--touch") {
      std::ofstream marker(argv[2]);
      marker << "started";
      return marker ? 0 : 1;
    }
  }
  try {
    require(boot::disk_size("8") == 8 && boot::disk_size("64") == 64,
            "disk size boundary mismatch");
    for (auto size :
         {"0", "7", "65", "-1", "16x", "16 ", "", "999999999999999999999999"})
      rejects([&] { boot::disk_size(size); });
    boot::Configuration default_config{"ducklab-primary", 16};
    rejects([&] {
      boot::cloud_config(default_config, "ssh-ed25519 AAAA\ninjected");
    });
    auto commands = boot::disk_commands(default_config);
    require(commands.size() == 4 &&
                commands[0] ==
                    std::vector<std::string>{
                        "qemu-img", "create", "-f", "qcow2", "-F", "qcow2",
                        "-b", "/opt/base.qcow2", "/state/os.qcow2", "12G"},
            "OS image argv changed");
    require(commands[3] ==
                std::vector<std::string>{"qemu-img", "create", "-f", "qcow2",
                                         "/state/replacement.qcow2", "16G"},
            "replacement size/argv changed");
    auto qemu = boot::qemu_arguments(default_config);
    require(qemu[0] == "qemu-system-aarch64" && qemu[6] == "tcg,thread=multi",
            "emulated QEMU topology changed");
    require(std::find(qemu.begin(), qemu.end(),
                      "file=/state/"
                      "data0.qcow2,if=none,id=data0,format=qcow2,cache=none") !=
                qemu.end(),
            "owned disk/cache argv missing");
    require(
        std::find(
            qemu.begin(), qemu.end(),
            "virtio-blk-pci,drive=replacement,serial=ducklab-replacement") !=
            qemu.end(),
        "stable disk serial changed");
    auto bad = default_config;
    bad.node = "foreign-node";
    rejects([&] { boot::validate(bad); });
    bad = default_config;
    bad.state = "/dev/sda,format=raw";
    rejects([&] { boot::validate(bad); });
    bad = default_config;
    bad.state = "relative";
    rejects([&] { boot::validate(bad); });
    bad = default_config;
    bad.state = "/state/../other";
    rejects([&] { boot::validate(bad); });
    {
      Fixture f;
      require(boot::inventory(f.config)["fresh"] == true,
              "fresh fixture not recognized");
      {
        boot::Ownership first(f.config.state);
        rejects([&] { boot::Ownership second(f.config.state); });
      }
      {
        boot::Ownership reacquired(f.config.state);
      }
      f.write("os.qcow2", "partial-creation");
      rejects([&] { boot::inventory(f.config); });
      require(fs::file_size(f.config.state / "os.qcow2") == 16,
              "partial evidence was changed");
    }
    {
      Fixture f;
      f.retained();
      require(boot::inventory(f.config)["fresh"] == false,
              "retained fixture not recognized");
      auto wrong_size = f.config;
      wrong_size.disk_gib = 32;
      rejects([&] { boot::inventory(wrong_size); });
      auto wrong_role = f.config;
      wrong_role.node = "ducklab-standby";
      rejects([&] { boot::inventory(wrong_role); });
      f.write("public-key", "ssh-ed25519 AAAA changed\n");
      rejects([&] { boot::inventory(f.config); });
      f.write("public-key", f.key + "\n");
      fs::create_hard_link(f.config.state / "data0.qcow2",
                           f.config.state / "hardlink");
      rejects([&] { boot::inventory(f.config); });
      fs::remove(f.config.state / "hardlink");
      fs::remove(f.config.state / "data0.qcow2");
      fs::create_symlink(f.config.base, f.config.state / "data0.qcow2");
      rejects([&] { boot::inventory(f.config); });
      fs::remove(f.config.state / "data0.qcow2");
      fs::create_symlink("/dev/null", f.config.state / "data0.qcow2");
      rejects([&] { boot::inventory(f.config); });
      fs::remove(f.config.state / "data0.qcow2");
      f.write("data0.qcow2", "fixture-artifact");
      require(boot::inventory(f.config)["fresh"] == false,
              "fixture must be valid before testing alias rejection");
      fs::create_directory_symlink(f.config.state, f.config.state / "alias");
      auto aliased = f.config;
      aliased.state = f.config.state / "alias";
      require(boot::disk_commands(aliased).at(0).at(8) ==
                  (aliased.state / "os.qcow2").string(),
              "planning should leave the configured path unchanged");
      rejects([&] { boot::inventory(aliased); });
    }
#ifdef __linux__
    {
      Fixture f;
      f.write("public-key", "invalid key\n");
      rejects([&] { boot::run(f.config); });
      require(!fs::exists(f.config.state / "os.qcow2"),
              "VM disk creation preceded public-key validation");
      bool key_failure = false;
      for (const auto &entry : fs::directory_iterator(f.config.state)) {
        if (!entry.path().filename().string().starts_with("native-boot-"))
          continue;
        const auto failure_path = entry.path() / "failure.json";
        const auto failure = load(failure_path);
        key_failure = failure.at("error") == "expected one Ed25519 public key";
        require(!fs::exists(entry.path() / "create-0"),
                "invalid VM public key launched disk creation");
        fs::remove(failure_path);
        fs::remove(entry.path() / "before.json");
        fs::remove(entry.path());
      }
      require(key_failure, "invalid VM public key left no failure evidence");
    }
    {
      Fixture f;
      f.write("public-key", "ssh-ed25519 AAAA malformed wire encoding\n");
      rejects([&] { boot::run(f.config); });
      require(!fs::exists(f.config.state / "os.qcow2"),
              "wire-invalid VM public key reached disk creation");
      bool failed_validation = false;
      for (const auto &entry : fs::directory_iterator(f.config.state)) {
        if (!entry.path().filename().string().starts_with("native-boot-"))
          continue;
        const auto proof = load(entry.path() / "validate-key/command-result.json");
        failed_validation = proof.at("exit_code") == 255 &&
                            proof.at("succeeded") == false;
        require(!fs::exists(entry.path() / "create-0"),
                "wire-invalid VM public key launched disk creation");
        fs::remove_all(entry.path());
      }
      require(failed_validation, "OpenSSH did not reject malformed key bytes");
    }
#endif
    {
      Fixture f;
      const auto image = json{{"format", "qcow2"},
                              {"virtual-size", 16ULL * 1024 * 1024 * 1024}};
      boot::verify_image(f.config, "data0.qcow2", image);
      auto bad = image;
      bad["format"] = "raw";
      rejects([&] { boot::verify_image(f.config, "data0.qcow2", bad); });
      bad = image;
      bad["virtual-size"] = 123;
      rejects([&] { boot::verify_image(f.config, "data0.qcow2", bad); });
      bad = image;
      bad["backing-filename"] = "/foreign";
      rejects([&] { boot::verify_image(f.config, "data0.qcow2", bad); });
      auto os = json{{"format", "qcow2"},
                     {"virtual-size", 12ULL * 1024 * 1024 * 1024},
                     {"backing-filename", f.config.base.string()},
                     {"backing-filename-format", "qcow2"}};
      boot::verify_image(f.config, "os.qcow2", os);
      os["backing-filename"] = "/foreign";
      rejects([&] { boot::verify_image(f.config, "os.qcow2", os); });
      rejects([&] { boot::verify_image(f.config, "foreign.qcow2", image); });
      chmod(f.config.state.c_str(), 0777);
      rejects([&] { boot::Ownership owner(f.config.state); });
      chmod(f.config.state.c_str(), 0700);
    }
    const auto executable = fs::canonical(argv[0]).string();
    for (const auto code : {0, 7}) {
      isolated([&] {
        Fixture f;
        boot::Ownership owner(f.config.state);
        const auto heartbeat = f.config.state / "heartbeat";
        const auto result = supervise_console(
            {executable, code == 0 ? "--helper-exit0" : "--helper-exit7",
             heartbeat.string()}, std::chrono::milliseconds(100));
        require(result == code, "normal/nonzero console exit changed");
        rejects([&] { boot::Ownership second(f.config.state); });
        const auto bytes = fs::file_size(heartbeat);
        require(bytes > 0, "descendant did not run");
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
        require(fs::file_size(heartbeat) == bytes,
                "descendant survived normal/nonzero leader exit");
      });
    }
    isolated([&] {
      Fixture f;
      boot::Ownership owner(f.config.state);
      const auto heartbeat = f.config.state / "heartbeat";
      const auto result = command(
          {executable, "--helper-exit0", heartbeat.string()}, f.config.state,
          {std::chrono::seconds(2), std::chrono::milliseconds(100),
           std::chrono::milliseconds(1)}, {}, GroupStop::required);
      require(result.at("group_fenced") == true && result.at("reaped") == true,
              "owned preparation returned without group-stop proof");
      require(result.at("succeeded") == true,
              "owned preparation helper failed");
      rejects([&] { boot::Ownership second(f.config.state); });
      const auto bytes = fs::file_size(heartbeat);
      require(bytes > 0, "preparation descendant did not start");
      std::this_thread::sleep_for(std::chrono::milliseconds(100));
      require(fs::file_size(heartbeat) == bytes,
              "preparation descendant survived ownership-critical return");
    });
    for (const auto signal : {SIGTERM, SIGINT}) {
      isolated([&] {
        Fixture f;
        boot::Ownership owner(f.config.state);
        const auto heartbeat = f.config.state / "heartbeat";
        std::thread interrupt([&] {
          while (!fs::exists(heartbeat) || fs::file_size(heartbeat) == 0)
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
          ::kill(getpid(), signal);
        });
        const auto result = supervise_console(
            {executable, "--helper", heartbeat.string()},
            std::chrono::milliseconds(100));
        interrupt.join();
        require(result == 130, "interrupted console reported success");
        rejects([&] { boot::Ownership second(f.config.state); });
        const auto bytes = fs::file_size(heartbeat);
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
        require(fs::file_size(heartbeat) == bytes,
                "descendant survived interruption fencing");
      });
      isolated([&] {
        Fixture f;
        boot::Ownership owner(f.config.state);
        const auto heartbeat = f.config.state / "heartbeat";
        bool lock_blocked = false;
        std::thread interrupt([&] {
          while (!fs::exists(heartbeat) || fs::file_size(heartbeat) == 0)
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
          try {
            boot::Ownership second(f.config.state);
          } catch (const std::exception &) {
            lock_blocked = true;
          }
          ::kill(getpid(), signal);
        });
        const auto result = command(
            {executable, "--helper", heartbeat.string()}, f.config.state,
            {std::chrono::seconds(2), std::chrono::milliseconds(100),
             std::chrono::milliseconds(1)}, {}, GroupStop::required);
        interrupt.join();
        require(lock_blocked, "preparation released ownership while child ran");
        require(result.at("interrupted") == true &&
                    result.at("succeeded") == false &&
                    result.at("group_fenced") == true &&
                    result.at("reaped") == true,
                "interrupted preparation returned without stop proof");
        const auto bytes = fs::file_size(heartbeat);
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
        require(fs::file_size(heartbeat) == bytes,
                "interrupted preparation descendant survived");
      });
      isolated([&] {
        Fixture f;
        // Same observer installed by preparation commands; its pending request
        // must survive the handoff without spawning even a harmless helper.
        observe_signals();
        ::raise(signal);
        rejects([&] {
          supervise_console(
              {executable, "--touch", (f.config.state / "heartbeat").string()},
              std::chrono::milliseconds(100));
        });
        require(!fs::exists(f.config.state / "heartbeat"),
                "preparation interruption was lost before console spawn");
      });
    }
    std::cout
        << "VM boot offline controls passed; no QEMU or Docker executed\n";
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
