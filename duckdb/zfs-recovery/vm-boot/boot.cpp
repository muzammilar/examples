#include "boot.hpp"
#include "journal.hpp"
#include "process.hpp"
#include <algorithm>
#include <cerrno>
#include <charconv>
#include <fcntl.h>
#include <fstream>
#include <regex>
#include <sys/file.h>
#include <sys/stat.h>
#include <system_error>
#include <unistd.h>
namespace ducklab::boot {
namespace {
constexpr std::uint64_t gib = 1024ULL * 1024 * 1024;
const std::vector<std::string> disks{"os.qcow2", "data0.qcow2", "data1.qcow2",
                                     "replacement.qcow2"};
const std::vector<std::string> state_files{
    "os.qcow2", "data0.qcow2", "data1.qcow2", "replacement.qcow2",
    "seed.img", "layout.json", "user-data",   "meta-data"};
[[noreturn]] void failed(const char *operation) {
  throw std::system_error(errno, std::generic_category(), operation);
}
void validate_path(const fs::path &path) {
  if (!path.is_absolute() || path.lexically_normal() != path)
    throw std::invalid_argument("absolute normalized path required");
}
void no_symlink_ancestors(const fs::path &path) {
  validate_path(path);
  fs::path current;
  for (const auto &component : path) {
    current /= component;
    if (fs::is_symlink(fs::symlink_status(current)))
      throw std::runtime_error("symlinked path rejected: " + current.string());
  }
}
void regular_file(const fs::path &path, bool owned) {
  struct stat info{};
  if (::lstat(path.c_str(), &info) != 0)
    failed("inspect regular VM artifact");
  if (!S_ISREG(info.st_mode) || info.st_nlink != 1 ||
      (owned && info.st_uid != geteuid()) || info.st_size <= 0)
    throw std::runtime_error("VM artifact must be a nonempty unlinked regular "
                             "file with expected ownership: " +
                             path.string());
}
void owned_directory(const fs::path &path) {
  no_symlink_ancestors(path);
  struct stat info{};
  if (::lstat(path.c_str(), &info) != 0)
    failed("inspect owned VM state");
  if (!S_ISDIR(info.st_mode) || info.st_uid != geteuid() ||
      (info.st_mode & (S_IWGRP | S_IWOTH)))
    throw std::runtime_error(
        "VM state must be owned by this uid and not writable by group/other");
}
std::string contents(const fs::path &path) {
  std::ifstream stream(path, std::ios::binary);
  if (!stream)
    throw std::runtime_error("cannot read VM artifact: " + path.string());
  std::string result(std::istreambuf_iterator<char>(stream), {});
  if (stream.bad())
    throw std::runtime_error("VM artifact read failed: " + path.string());
  return result;
}
std::string key_text(const Configuration &config) {
  no_symlink_ancestors(config.public_key);
  regular_file(config.public_key, false);
  auto key = contents(config.public_key);
  while (!key.empty() && (key.back() == '\n' || key.back() == '\r'))
    key.pop_back();
  if (!std::regex_match(
          key, std::regex("ssh-ed25519 [A-Za-z0-9+/]+={0,2}( [^\\r\\n]*)?")))
    throw std::runtime_error("expected one Ed25519 public key");
  return key;
}
void exclusive_text(const fs::path &path, const std::string &value) {
  const auto descriptor = ::open(
      path.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
  if (descriptor < 0)
    failed("exclusive VM metadata create");
  std::size_t offset = 0;
  while (offset < value.size()) {
    const auto count =
        ::write(descriptor, value.data() + offset, value.size() - offset);
    if (count < 0 && errno == EINTR)
      continue;
    if (count <= 0) {
      const auto error = errno;
      ::close(descriptor);
      throw std::system_error(error, std::generic_category(),
                              "write VM metadata");
    }
    offset += static_cast<std::size_t>(count);
  }
  const auto synced = ::fsync(descriptor), sync_error = errno;
  const auto closed = ::close(descriptor), close_error = errno;
  if (synced != 0)
    throw std::system_error(sync_error, std::generic_category(),
                            "sync VM metadata");
  if (closed != 0)
    throw std::system_error(close_error, std::generic_category(),
                            "close VM metadata");
}
void sync_artifact(const fs::path &path) {
  const auto descriptor =
      ::open(path.c_str(), O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
  if (descriptor < 0)
    failed("open VM artifact for sync");
  const auto synced = ::fsync(descriptor), sync_error = errno;
  const auto closed = ::close(descriptor), close_error = errno;
  if (synced != 0)
    throw std::system_error(sync_error, std::generic_category(),
                            "sync VM artifact");
  if (closed != 0)
    throw std::system_error(close_error, std::generic_category(),
                            "close VM artifact");
}
} // namespace
int disk_size(const std::string &value) {
  int result{};
  auto [end, error] =
      std::from_chars(value.data(), value.data() + value.size(), result);
  if (error != std::errc{} || end != value.data() + value.size() ||
      result < 8 || result > 64)
    throw std::invalid_argument("DISK_GIB must be 8..64");
  return result;
}
void validate(const Configuration &config) {
  if (config.node != "ducklab-primary" && config.node != "ducklab-standby")
    throw std::invalid_argument("unknown example VM node");
  if (config.disk_gib < 8 || config.disk_gib > 64)
    throw std::invalid_argument("DISK_GIB must be 8..64");
  for (const auto &path :
       {config.state, config.base, config.firmware, config.public_key}) {
    validate_path(path);
    if (path.string().find_first_of(",\r\n") != std::string::npos)
      throw std::invalid_argument("QEMU path delimiter rejected");
  }
}
std::vector<std::vector<std::string>>
disk_commands(const Configuration &config) {
  validate(config);
  std::vector<std::vector<std::string>> result{
      {"qemu-img", "create", "-f", "qcow2", "-F", "qcow2", "-b",
       config.base.string(), (config.state / "os.qcow2").string(), "12G"}};
  for (const auto &name : {"data0.qcow2", "data1.qcow2", "replacement.qcow2"})
    result.push_back({"qemu-img", "create", "-f", "qcow2",
                      (config.state / name).string(),
                      std::to_string(config.disk_gib) + "G"});
  return result;
}
std::vector<std::string> qemu_arguments(const Configuration &config) {
  validate(config);
  std::vector<std::string> args{
      "qemu-system-aarch64",
      "-machine",
      "virt",
      "-cpu",
      "max",
      "-accel",
      "tcg,thread=multi",
      "-smp",
      "2",
      "-m",
      "1536",
      "-nographic",
      "-bios",
      config.firmware.string(),
      "-drive",
      "file=" + (config.state / "os.qcow2").string() +
          ",if=virtio,format=qcow2,cache=none",
      "-drive",
      "file=" + (config.state / "seed.img").string() +
          ",if=virtio,format=raw,readonly=on",
      "-netdev",
      "user,id=n0,hostfwd=tcp:0.0.0.0:2222-:22,hostfwd=tcp:0.0.0.0:9494-:9494",
      "-device",
      "virtio-net-pci,netdev=n0,romfile=",
      "-qmp",
      "tcp:0.0.0.0:10099,server=on,wait=off"};
  for (const auto &[name, serial] :
       std::vector<std::pair<std::string, std::string>>{
           {"data0", "ducklab-a"},
           {"data1", "ducklab-b"},
           {"replacement", "ducklab-replacement"}}) {
    args.insert(args.end(),
                {"-drive",
                 "file=" + (config.state / (name + ".qcow2")).string() +
                     ",if=none,id=" + name + ",format=qcow2,cache=none",
                 "-device",
                 "virtio-blk-pci,drive=" + name + ",serial=" + serial});
  }
  return args;
}
json cloud_config(const Configuration &config, const std::string &key) {
  validate(config);
  if (!std::regex_match(
          key, std::regex("ssh-ed25519 [A-Za-z0-9+/]+={0,2}( [^\\r\\n]*)?")))
    throw std::invalid_argument("expected one Ed25519 public key");
  return {{"hostname", config.node},
          {"ssh_pwauth", false},
          {"bootcmd",
           json::array({json::array(
               {"bash", "-ec",
                "sed -i '/pam_motd[.]so/s/^/# ducklab: /' /etc/pam.d/sshd"})})},
          {"users", json::array({{{"name", "lab"},
                                  {"sudo", "ALL=(ALL) NOPASSWD:ALL"},
                                  {"shell", "/bin/bash"},
                                  {"ssh_authorized_keys", {key}}}})},
          {"runcmd",
           json::array({json::array(
               {"bash", "-ec", "modprobe zfs; touch /run/ducklab-ready"})})}};
}
json metadata(const Configuration &config) {
  validate(config);
  return {{"instance-id", config.node}, {"local-hostname", config.node}};
}
static json inspect_inventory(const Configuration &config,
                              const std::string *captured_key) {
  validate(config);
  owned_directory(config.state);
  std::size_t present = 0;
  for (const auto &name : state_files) {
    const auto path = config.state / name;
    if (fs::symlink_status(path).type() == fs::file_type::not_found)
      continue;
    regular_file(path, true);
    ++present;
  }
  if (present == 0)
    return {{"fresh", true}};
  if (present != state_files.size())
    throw std::runtime_error("partial retained VM state; preserve files and "
                             "diagnose, never recreate missing disks");
  const json expected{{"version", 2}, {"disk_gib", config.disk_gib}};
  if (load(config.state / "layout.json") != expected)
    throw std::runtime_error("retained disk layout changed or legacy; complete "
                             "clean lifecycle required");
  if (load(config.state / "meta-data") != metadata(config))
    throw std::runtime_error("retained VM node identity changed");
  auto cloud = contents(config.state / "user-data");
  const auto key = captured_key ? *captured_key : key_text(config);
  const std::string prefix = "#cloud-config\n";
  if (!cloud.starts_with(prefix) || json::parse(cloud.substr(prefix.size())) !=
                                        cloud_config(config, key))
    throw std::runtime_error("retained VM cloud configuration/key changed");
  json sizes = json::object();
  for (const auto &name : state_files)
    sizes[name] = fs::file_size(config.state / name);
  return {{"fresh", false}, {"layout", expected}, {"artifact_bytes", sizes}};
}
json inventory(const Configuration &config) {
  return inspect_inventory(config, nullptr);
}
void verify_image(const Configuration &config, const std::string &name,
                  const json &info) {
  validate(config);
  if (std::find(disks.begin(), disks.end(), name) == disks.end())
    throw std::invalid_argument("unknown example disk");
  const auto bytes =
      (name == "os.qcow2" ? 12ULL
                          : static_cast<std::uint64_t>(config.disk_gib)) *
      gib;
  if (info.at("format") != "qcow2" || info.at("virtual-size") != bytes)
    throw std::runtime_error("native image format/virtual size changed");
  if (name == "os.qcow2") {
    if (info.at("backing-filename") != config.base.string() ||
        info.at("backing-filename-format") != "qcow2" ||
        (info.contains("full-backing-filename") &&
         info.at("full-backing-filename") != config.base.string()))
      throw std::runtime_error("OS overlay backing artifact changed");
  } else if (info.contains("backing-filename"))
    throw std::runtime_error("data disk must have no backing chain");
}
Ownership::Ownership(const fs::path &state) {
  owned_directory(state);
  descriptor_ = ::open((state / ".vm-owner.lock").c_str(),
                       O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC, 0600);
  if (descriptor_ < 0)
    failed("open VM ownership lock");
  struct stat info{};
  const auto inspected = ::fstat(descriptor_, &info);
  const auto inspection_error = errno;
  const bool valid = inspected == 0 && S_ISREG(info.st_mode) &&
                     info.st_nlink == 1 && info.st_uid == geteuid();
  const auto locked = valid ? ::flock(descriptor_, LOCK_EX | LOCK_NB) : -1;
  if (!valid || locked != 0) {
    const auto error =
        inspected != 0 ? inspection_error : (valid ? errno : EINVAL);
    ::close(descriptor_);
    descriptor_ = -1;
    throw std::system_error(error ? error : EINVAL, std::generic_category(),
                            "exclusive VM ownership required");
  }
}
Ownership::~Ownership() {
  if (descriptor_ >= 0)
    ::close(descriptor_);
}
int run(const Configuration &config) {
#ifndef __linux__
  throw std::runtime_error("VM boot execution requires a Linux Docker build; "
                           "host binaries are offline controls only");
#endif
  validate(config);
  Ownership owner(config.state);
  const auto token =
      std::to_string(getpid()) + "-" +
      std::to_string(
          std::chrono::steady_clock::now().time_since_epoch().count());
  const auto evidence = config.state / ("native-boot-" + token);
  if (!fs::create_directory(evidence))
    throw std::runtime_error("fresh native boot evidence required");
  try {
    no_symlink_ancestors(config.base);
    no_symlink_ancestors(config.firmware);
    regular_file(config.base, false);
    regular_file(config.firmware, false);
    const auto key = key_text(config);
    const auto before = inspect_inventory(config, &key);
    save(evidence / "before.json", before);
    auto invoke = [&](const std::vector<std::string> &arguments,
                      const std::string &name) {
      const auto directory = evidence / name;
      if (!fs::create_directory(directory))
        throw std::runtime_error("duplicate boot command evidence");
      auto result = command(arguments, directory,
                            {std::chrono::seconds(120), std::chrono::seconds(2),
                             std::chrono::seconds(2)}, {}, GroupStop::required);
      if (result.at("succeeded") != true)
        throw std::runtime_error(
            "boot command failed; all state/evidence retained: " + name);
      return directory;
    };
    const auto key_path = evidence / "guest-key.pub";
    exclusive_text(key_path, key + "\n");
    invoke({"ssh-keygen", "-l", "-f", key_path.string()}, "validate-key");
    if (before.at("fresh") == true) {
      const auto cloud = cloud_config(config, key);
      const auto commands = disk_commands(config);
      for (std::size_t index = 0; index < commands.size(); ++index)
        invoke(commands[index], "create-" + std::to_string(index));
      exclusive_text(config.state / "user-data",
                     "#cloud-config\n" + cloud.dump() + "\n");
      exclusive_text(config.state / "meta-data",
                     metadata(config).dump() + "\n");
      invoke({"cloud-localds", (config.state / "seed.img").string(),
              (config.state / "user-data").string(),
              (config.state / "meta-data").string()},
             "cloud-init");
      for (const auto &name :
           {"os.qcow2", "data0.qcow2", "data1.qcow2", "replacement.qcow2",
            "seed.img", "user-data", "meta-data"}) {
        regular_file(config.state / name, true);
        sync_artifact(config.state / name);
      }
      // Publish the original layout schema last, after every native artifact
      // exists.
      save(config.state / "layout.json",
           {{"version", 2}, {"disk_gib", config.disk_gib}});
    }
    for (const auto &name : disks) {
      auto output = invoke(
          {"qemu-img", "info", "--output=json", (config.state / name).string()},
          "info-" + name);
      verify_image(config, name, load(output / "stdout"));
    }
    save(evidence / "prepared.json",
         {{"inventory", inspect_inventory(config, &key)},
          {"argv", qemu_arguments(config)},
          {"scope", "Native owned-file and image metadata checks; no proof of "
                    "ZFS/guest database correctness or physical durability."}});
    const auto result = supervise_console(qemu_arguments(config),
                                          std::chrono::seconds(10));
    save(evidence / "vm-exit.json",
         {{"supervisor_exit_status", result},
          {"direct_child_reaped", true},
          {"scope", "Supervision result after owned process-group stop and "
                    "direct-child reap; excludes a later controller interruption "
                    "or guest/database recovery outcome."}});
    return interrupted() ? 130 : result;
  } catch (const std::exception &error) {
    const auto original = std::current_exception();
    try {
      save(evidence / "failure.json",
           {{"passed", false},
            {"error", error.what()},
            {"scope", "Boot failure; state and all command artifacts retained, "
                      "no implicit reset."}});
    } catch (...) {
    }
    std::rethrow_exception(original);
  }
}
} // namespace ducklab::boot
