#include "process.hpp"
#include "journal.hpp"
#include <atomic>
#include <cerrno>
#include <csignal>
#include <fcntl.h>
#include <fstream>
#include <mutex>
#include <spawn.h>
#include <sstream>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <system_error>
#include <thread>
#include <unistd.h>
#ifdef __APPLE__
#include <libproc.h>
#include <sys/proc.h>
#endif
extern char **environ;
namespace ducklab {
namespace {
using Clock = std::chrono::steady_clock;
std::atomic<bool> termination_requested{false};
static_assert(std::atomic<bool>::is_always_lock_free);
void signal_received(int) {
  termination_requested.store(true, std::memory_order_relaxed);
}
[[noreturn]] void failed(const char *operation) {
  throw std::system_error(errno, std::generic_category(), operation);
}
std::int64_t now_ns() {
  return std::chrono::duration_cast<std::chrono::nanoseconds>(
             Clock::now().time_since_epoch())
      .count();
}
class Output {
  int descriptor_;

public:
  explicit Output(const fs::path &path)
      : descriptor_(::open(path.c_str(),
                           O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0666)) {
    if (descriptor_ < 0)
      failed("exclusive command output create");
  }
  ~Output() {
    if (descriptor_ >= 0)
      ::close(descriptor_);
  }
  Output(const Output &) = delete;
  Output &operator=(const Output &) = delete;
  int get() const { return descriptor_; }
  void finish() {
    if (::fsync(descriptor_) != 0)
      failed("fsync command output");
    const auto descriptor = descriptor_;
    descriptor_ = -1;
    if (::close(descriptor) != 0)
      failed("close command output");
  }
};
class Spawn {
public:
  posix_spawn_file_actions_t files;
  posix_spawnattr_t attributes;
  Spawn() {
    auto error = posix_spawn_file_actions_init(&files);
    if (error)
      throw std::system_error(error, std::generic_category(),
                              "spawn file actions init");
    error = posix_spawnattr_init(&attributes);
    if (error) {
      posix_spawn_file_actions_destroy(&files);
      throw std::system_error(error, std::generic_category(),
                              "spawn attributes init");
    }
  }
  ~Spawn() {
    posix_spawnattr_destroy(&attributes);
    posix_spawn_file_actions_destroy(&files);
  }
  Spawn(const Spawn &) = delete;
  Spawn &operator=(const Spawn &) = delete;
};
void checked(int error, const char *operation) {
  if (error)
    throw std::system_error(error, std::generic_category(), operation);
}
// Keep the exact direct child's identity reserved until group signaling is
// over. WNOWAIT avoids reaping/reusing its PID between observation and killpg.
bool exited(pid_t pid) {
  siginfo_t info{};
  if (::waitid(P_PID, static_cast<id_t>(pid), &info,
               WEXITED | WNOHANG | WNOWAIT) != 0) {
    if (errno == EINTR)
      return false;
    failed("observe command child");
  }
  return info.si_pid == pid;
}
bool wait_until(pid_t pid, Clock::time_point end,
                bool stop_on_interrupt = false) {
  do {
    if (exited(pid))
      return true;
    if (stop_on_interrupt &&
        termination_requested.load(std::memory_order_relaxed))
      return false;
    std::this_thread::sleep_for(std::chrono::milliseconds(10));
  } while (Clock::now() < end);
  return exited(pid);
}
// Match the corrected CedarDB runner's WNOWAIT/Darwin zombie handling.
// Only this reserved process group is inspected; no command lines/environments.
bool no_live_group(pid_t leader) {
#ifdef __APPLE__
  int pids[1024]{};
  errno = 0;
  const int count = proc_listpgrppids(leader, pids, sizeof(pids));
  if (count < 0 || count >= 1024 || (count == 0 && errno != 0))
    return false;
  for (int index = 0; index < count; ++index) {
    if (pids[index] == leader)
      continue;
    proc_bsdinfo info{};
    errno = 0;
    const int size =
        proc_pidinfo(pids[index], PROC_PIDTBSDINFO, 0, &info, sizeof(info));
    if (size == 0 && errno == ESRCH)
      continue;
    if (size != sizeof(info) ||
        (info.pbi_pgid == unsigned(leader) && info.pbi_status != SZOMB))
      return false;
  }
  return true;
#else
  try {
    for (const auto &entry : fs::directory_iterator("/proc")) {
      const auto name = entry.path().filename().string();
      if (name.empty() ||
          name.find_first_not_of("0123456789") != std::string::npos ||
          name == std::to_string(leader))
        continue;
      const auto path = entry.path() / "stat";
      std::ifstream stream(path);
      if (!stream) {
        if (!fs::exists(path))
          continue;
        return false;
      }
      std::string line;
      std::getline(stream, line);
      const auto end = line.rfind(") ");
      if (end == std::string::npos)
        return false;
      std::istringstream fields(line.substr(end + 2));
      char state;
      pid_t parent, group;
      if (!(fields >> state >> parent >> group))
        return false;
      if (group == leader && state != 'Z' && state != 'X')
        return false;
    }
    return true;
  } catch (...) {
    return false;
  }
#endif
}
void signal_group(pid_t pid, int signal) {
  if (::kill(-pid, signal) != 0 && errno != ESRCH &&
      !(errno == EPERM && no_live_group(pid)))
    failed("signal owned command group");
}
bool group_stopped(pid_t pid, Clock::time_point end) {
  do {
    if (exited(pid) && no_live_group(pid))
      return true;
    std::this_thread::sleep_for(std::chrono::milliseconds(10));
  } while (Clock::now() < end);
  return exited(pid) && no_live_group(pid);
}
bool fence_group(pid_t pid, std::chrono::milliseconds grace,
                  GroupStop stop = GroupStop::bounded) {
  for (;;) {
    try {
      signal_group(pid, SIGKILL);
      if (group_stopped(pid, Clock::now() + grace))
        return true;
    } catch (...) {
      if (stop == GroupStop::bounded)
        throw;
      // Observation/signaling errors cannot authorize releasing owned disks.
      termination_requested.store(true, std::memory_order_relaxed);
    }
    if (stop == GroupStop::bounded)
      return false;
    std::this_thread::sleep_for(std::chrono::milliseconds(10));
  }
}
class Child {
  pid_t pid_;
  GroupStop stop_;

public:
  explicit Child(pid_t pid, GroupStop stop = GroupStop::bounded)
      : pid_(pid), stop_(stop) {}
  ~Child() {
    if (pid_ > 0) {
      try {
        if (fence_group(pid_, std::chrono::seconds(2), stop_)) {
          int status;
          while (::waitpid(pid_, &status, WNOHANG) < 0 && errno == EINTR) {
          }
        } else
          termination_requested.store(true, std::memory_order_relaxed);
      } catch (...) {
        termination_requested.store(true, std::memory_order_relaxed);
      }
    }
  }
  void release() { pid_ = -1; }
};
} // namespace
void observe_signals() {
  static std::once_flag installed;
  std::call_once(installed, [] {
    struct sigaction action{};
    action.sa_handler = signal_received;
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGINT, &action, nullptr) != 0 ||
        sigaction(SIGTERM, &action, nullptr) != 0)
      failed("install controller interruption observers");
  });
}
bool interrupted() {
  return termination_requested.load(std::memory_order_relaxed);
}
int supervise_console(const std::vector<std::string> &argv,
                      std::chrono::milliseconds shutdown_grace) {
  observe_signals();
  if (interrupted())
    throw std::runtime_error("controller interrupted; no console child will start");
  if (argv.empty() || argv.front().empty() || shutdown_grace.count() <= 0)
    throw std::invalid_argument("invalid console argv/shutdown grace");
  std::vector<char *> arguments;
  for (const auto &argument : argv) {
    if (argument.find('\0') != std::string::npos)
      throw std::invalid_argument("NUL in console argument");
    arguments.push_back(const_cast<char *>(argument.c_str()));
  }
  arguments.push_back(nullptr);
  Spawn setup;
  checked(posix_spawnattr_setflags(&setup.attributes, POSIX_SPAWN_SETPGROUP),
          "console process group flags");
  checked(posix_spawnattr_setpgroup(&setup.attributes, 0),
          "console process group");
  // Never clear the shared interruption flag between preparation and spawn.
  if (interrupted())
    throw std::runtime_error("controller interrupted; no console child will start");
  pid_t pid = -1;
  checked(posix_spawnp(&pid, arguments[0], nullptr, &setup.attributes,
                       arguments.data(), environ),
          "spawn console child");
  std::exception_ptr error;
  try {
    while (!exited(pid) && !interrupted())
      std::this_thread::sleep_for(std::chrono::milliseconds(10));
    if (interrupted()) {
      signal_group(pid, SIGTERM);
      const auto end = Clock::now() + shutdown_grace;
      // Leader exit does not shorten descendants' termination grace.
      while (Clock::now() < end)
        std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
  } catch (...) {
    error = std::current_exception();
  }
  // A VM caller may hold disk ownership. Never release it after merely trying
  // SIGKILL: retain the unreaped leader and retry until group stop is proven.
  // Kernel-uninterruptible processes or unverifiable membership can hold this
  // supervisor indefinitely; the owner must not be silently unlocked.
  (void)fence_group(pid, std::chrono::seconds(2), GroupStop::required);
  int status = 0;
  pid_t reaped;
  do {
    reaped = ::waitpid(pid, &status, 0);
  } while (reaped < 0 && errno == EINTR);
  if (reaped != pid)
    failed("reap fenced console child");
  if (error)
    std::rethrow_exception(error);
  if (interrupted())
    return 130;
  return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}
Environment local_docker_environment(const fs::path &evidence,
                                     const std::string &endpoint) {
  if (!endpoint.starts_with("unix:///") ||
      endpoint.find_first_of("\r\n?#") != std::string::npos ||
      endpoint.find('\0') != std::string::npos)
    throw std::invalid_argument("explicit local Unix Docker endpoint required");
  const fs::path socket = endpoint.substr(7);
  if (socket.lexically_normal() != socket)
    throw std::invalid_argument("normalized local Docker socket required");
  struct stat info{};
  if (::stat(socket.c_str(), &info) != 0 || !S_ISSOCK(info.st_mode))
    throw std::invalid_argument(
        "Docker endpoint must be an existing local Unix socket");
  const auto config = evidence / "docker-config";
  if (!fs::create_directory(config))
    throw std::runtime_error("fresh example-owned Docker config required");
  return {{"DOCKER_HOST", endpoint},
          {"DOCKER_CONFIG", fs::canonical(config).string()},
          {"AWS_CONFIG_FILE", "/dev/null"},
          {"AWS_SHARED_CREDENTIALS_FILE", "/dev/null"},
          {"AWS_EC2_METADATA_DISABLED", "true"}};
}
json command(const std::vector<std::string> &argv, const fs::path &evidence,
             CommandDeadline deadlines, const Environment &overrides,
             GroupStop stop) {
  observe_signals();
  if (interrupted())
    throw std::runtime_error(
        "controller interrupted; no further command will start");
  if (argv.empty() || argv[0].empty() || deadlines.execution.count() <= 0 ||
      deadlines.terminate_grace.count() < 0 ||
      deadlines.kill_grace.count() <= 0)
    throw std::invalid_argument("invalid command/deadlines");
  std::vector<char *> arguments;
  for (const auto &value : argv) {
    if (value.find('\0') != std::string::npos)
      throw std::invalid_argument("NUL in command argument");
    arguments.push_back(const_cast<char *>(value.c_str()));
  }
  arguments.push_back(nullptr);
  Environment environment;
  for (char **row = environ; *row; ++row) {
    std::string value(*row);
    const auto equal = value.find('=');
    const auto key = value.substr(0, equal);
    if (equal != std::string::npos && !key.starts_with("DOCKER_") &&
        !key.starts_with("COMPOSE_") && !key.starts_with("AWS_"))
      environment[key] = value.substr(equal + 1);
  }
  environment["AWS_CONFIG_FILE"] = "/dev/null";
  environment["AWS_SHARED_CREDENTIALS_FILE"] = "/dev/null";
  environment["AWS_EC2_METADATA_DISABLED"] = "true";
  for (const auto &[key, value] : overrides)
    environment[key] = value;
  std::vector<std::string> environment_strings;
  for (const auto &[key, value] : environment)
    environment_strings.push_back(key + "=" + value);
  std::vector<char *> environment_pointers;
  for (auto &value : environment_strings)
    environment_pointers.push_back(value.data());
  environment_pointers.push_back(nullptr);
  const auto started = now_ns();
  save(evidence / "invocation.json",
       {{"argv", argv},
        {"started_ns", started},
        {"execution_deadline_ms", deadlines.execution.count()},
        {"terminate_grace_ms", deadlines.terminate_grace.count()},
        {"kill_grace_ms", deadlines.kill_grace.count()}});
  Output out(evidence / "stdout"), err(evidence / "stderr");
  Spawn setup;
  checked(posix_spawn_file_actions_addopen(&setup.files, STDIN_FILENO,
                                           "/dev/null", O_RDONLY, 0),
          "spawn stdin redirect");
  checked(
      posix_spawn_file_actions_adddup2(&setup.files, out.get(), STDOUT_FILENO),
      "spawn stdout redirect");
  checked(
      posix_spawn_file_actions_adddup2(&setup.files, err.get(), STDERR_FILENO),
      "spawn stderr redirect");
  checked(posix_spawnattr_setflags(&setup.attributes, POSIX_SPAWN_SETPGROUP),
          "spawn process group flags");
  checked(posix_spawnattr_setpgroup(&setup.attributes, 0),
          "spawn process group");
  pid_t pid = -1;
  const auto spawn_started = now_ns();
  const auto spawn_error =
      posix_spawnp(&pid, arguments[0], &setup.files, &setup.attributes,
                   arguments.data(), environment_pointers.data());
  Child child(spawn_error ? -1 : pid, stop);
  const auto spawn_ended = now_ns();
  json result{{"spawn_started_ns", spawn_started},
              {"spawn_ended_ns", spawn_ended},
              {"spawn_elapsed_ns", spawn_ended - spawn_started},
              {"argv", argv},
              {"started_ns", started},
              {"spawn_errno", spawn_error},
              {"timed_out", false},
              {"interrupted", false},
              {"group_fenced", false},
              {"exit_code", nullptr},
              {"signal", nullptr},
              {"reaped", false},
              {"group_signals", json::array()}};
  if (spawn_error) {
    result["spawn_error"] = std::generic_category().message(spawn_error);
  } else {
    result["pid"] = pid;
    auto ready = wait_until(pid, Clock::now() + deadlines.execution, true);
    if (!ready) {
      result["interrupted"] = interrupted();
      result["timed_out"] = !interrupted();
      signal_group(pid, SIGTERM);
      result["group_signals"].push_back("SIGTERM");
      // Keep observing the direct child, but retain its identity through grace
      // so an uncooperative descendant still receives SIGKILL after leader
      // exit.
      const auto grace = Clock::now() + deadlines.terminate_grace;
      while (Clock::now() < grace) {
        (void)exited(pid);
        std::this_thread::sleep_for(std::chrono::milliseconds(10));
      }
    }
    ready = fence_group(pid, deadlines.kill_grace, stop);
    result["group_signals"].push_back("SIGKILL");
    result["group_fenced"] = ready;
    if (ready) {
      int status = 0;
      rusage usage{};
      pid_t observed;
      do {
        observed = ::wait4(pid, &status, WNOHANG, &usage);
      } while (observed < 0 && errno == EINTR);
      if (observed != pid)
        failed("reap observed command child");
      child.release();
      result["reaped"] = true;
      if (WIFEXITED(status))
        result["exit_code"] = WEXITSTATUS(status);
      if (WIFSIGNALED(status))
        result["signal"] = WTERMSIG(status);
      const auto seconds = [](timeval value) {
        return value.tv_sec + value.tv_usec / 1e6;
      };
      result["direct_child_resources"] = {
          {"user_cpu_seconds", seconds(usage.ru_utime)},
          {"system_cpu_seconds", seconds(usage.ru_stime)},
#ifdef __APPLE__
          {"peak_rss_bytes", usage.ru_maxrss},
#else
          {"peak_rss_bytes", usage.ru_maxrss * 1024},
#endif
          {"scope", "Local direct CLI child rusage; excludes remote "
                    "containers/guests and does not replace cgroup sampling."}};
    } else {
      result["termination_error"] =
          "direct child did not become reapable within kill grace; remote "
          "effects and local descendants remain unresolved";
    }
  }
  const bool finalized = spawn_error || (result["reaped"] == true &&
                                         result["group_fenced"] == true);
  result["captures_finalized"] = finalized;
  const auto finalization_started = now_ns();
  if (finalized) {
    out.finish();
    err.finish();
  }
  result["output_sync_and_close_ns"] = now_ns() - finalization_started;
  result["ended_ns"] = now_ns();
  result["elapsed_ns"] = result["ended_ns"].get<std::int64_t>() - started;
  result["stdout_sha256"] =
      finalized ? json(sha256_file(evidence / "stdout")) : json(nullptr);
  result["stderr_sha256"] =
      finalized ? json(sha256_file(evidence / "stderr")) : json(nullptr);
  result["scope"] =
      "Local command process group only. Timeout does not establish remote "
      "cancellation or failed mutation; reconcile Docker/guest state and "
      "external ACKs independently.";
  // A signal can arrive after the leader exited, while group fencing or
  // capture finalization is still running. Snapshot it at the publication
  // boundary rather than retaining only the execution-loop observation.
  result["interruption_snapshot_ns"] = now_ns();
  result["interrupted"] = result["interrupted"].get<bool>() || interrupted();
  result["succeeded"] =
      !spawn_error && result["reaped"] == true &&
      result["timed_out"] == false && result["interrupted"] == false &&
      result["group_fenced"] == true && result["exit_code"] == 0;
  save(evidence / "command-result.json", result);
  return result;
}
json inspect_owned(const fs::path &example, const std::string &role,
                   const json &inspection) {
  if (role != "primary" && role != "standby")
    throw std::invalid_argument("unknown VM role");
  if (!inspection.is_array() || inspection.size() != 1)
    throw std::runtime_error("expected one owned container");
  const auto &value = inspection.at(0);
  const auto &labels = value.at("Config").at("Labels");
  if (labels.at("com.docker.compose.project") != "duckdb-zfs-recovery" ||
      labels.at("com.docker.compose.service") != role ||
      fs::canonical(labels.at("com.docker.compose.project.working_dir")
                        .get<std::string>()) != fs::canonical(example))
    throw std::runtime_error("container does not belong to this example/role");
  return {{"id", value.at("Id")},
          {"image", value.at("Image")},
          {"state", value.at("State")},
          {"cpus", value.at("HostConfig").at("NanoCpus").get<double>() / 1e9},
          {"memory_limit_bytes", value.at("HostConfig").at("Memory")},
          {"swap_limit_bytes", value.at("HostConfig").at("MemorySwap")}};
}
} // namespace ducklab
