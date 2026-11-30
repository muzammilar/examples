#include "cedar.hpp"
#include <atomic>
#include <boost/asio/io_context.hpp>
#include <boost/process/v2/environment.hpp>
#include <boost/process/v2/posix/default_launcher.hpp>
#include <boost/process/v2/process.hpp>
#include <boost/process/v2/start_dir.hpp>
#include <boost/process/v2/stdio.hpp>
#include <csignal>
#include <cstdio>
#include <fcntl.h>
#include <fstream>
#include <memory>
#include <sys/wait.h>
#include <thread>
#include <unistd.h>
#ifdef __APPLE__
#include <libproc.h>
#include <sys/proc.h>
#endif
extern char **environ;
namespace cedar {
namespace bp = boost::process::v2;
static std::atomic<bool> termination_requested{false};
static_assert(std::atomic<bool>::is_always_lock_free);
static void signal_received(int) {
  termination_requested.store(true, std::memory_order_relaxed);
}
void Process::observe_signals() {
  struct sigaction action{};
  action.sa_handler = signal_received;
  sigemptyset(&action.sa_mask);
  require(sigaction(SIGINT, &action, nullptr) == 0 &&
              sigaction(SIGTERM, &action, nullptr) == 0,
          "Cannot install termination observers");
}
Process::Process(fs::path directory) : root(std::move(directory)) {
  for (char **row = environ; *row; ++row) {
    std::string value(*row);
    auto equal = value.find('=');
    auto key = value.substr(0, equal);
    if (!key.starts_with("AWS_") && !key.starts_with("COMPOSE_") &&
        !key.starts_with("CEDAR_LAB_") && key != "DOCKER_CONTEXT" &&
        equal != std::string::npos)
      environment[key] = value.substr(equal + 1);
  }
  environment["AWS_CONFIG_FILE"] = "/dev/null";
  environment["AWS_SHARED_CREDENTIALS_FILE"] = "/dev/null";
  environment["AWS_EC2_METADATA_DISABLED"] = "true";
}
struct OwnGroup {
  template <class Launcher>
  boost::system::error_code on_exec_setup(Launcher &,
                                          const boost::filesystem::path &,
                                          const char *const *&) const {
    if (::setpgid(0, 0) != 0)
      return {errno, boost::system::generic_category()};
    return {};
  }
};
static bool no_live_group(pid_t leader) {
#ifdef __APPLE__
  int pids[1024]{};
  errno = 0;
  int count = proc_listpgrppids(leader, pids, sizeof(pids));
  if (count < 0 || count >= 1024 || (count == 0 && errno != 0))
    return false;
  for (int i = 0; i < count; ++i) {
    if (pids[i] == leader)
      continue;
    proc_bsdinfo info{};
    errno = 0;
    int size = proc_pidinfo(pids[i], PROC_PIDTBSDINFO, 0, &info, sizeof(info));
    if (size == 0 && errno == ESRCH)
      continue;
    if (size != sizeof(info) ||
        (info.pbi_pgid == unsigned(leader) && info.pbi_status != SZOMB))
      return false;
  }
  return true;
#else
  (void)leader;
  return false;
#endif
}
Result Process::run(const Args &args, std::chrono::seconds timeout,
                    const Env &overrides, const std::string &input) const {
  auto result = capture(args, timeout, command_capture_limit, overrides, input);
  return {result.code, read(result.out), read(result.err)};
}
CapturedOutput Process::capture(const Args &args, std::chrono::seconds timeout,
                                std::uintmax_t stdout_limit,
                                const Env &overrides,
                                const std::string &input) const {
  require(!args.empty() &&
              !termination_requested.load(std::memory_order_relaxed),
          "Controller interrupted; no further command will start");
  auto dir = root / "results/process-evidence";
  directory(dir);
  auto base = dir / unique();
  auto out = base.string() + ".stdout", err = base.string() + ".stderr",
       in = base.string() + ".stdin";
  seal(in, input);
  using File = std::unique_ptr<std::FILE, decltype(&std::fclose)>;
  File stdout_file(std::fopen(out.c_str(), "wx"), &std::fclose);
  File stderr_file(std::fopen(err.c_str(), "wx"), &std::fclose);
  require(stdout_file && stderr_file, "Native capture filename collision");
  require(::fcntl(::fileno(stdout_file.get()), F_SETFD, FD_CLOEXEC) == 0 &&
              ::fcntl(::fileno(stderr_file.get()), F_SETFD, FD_CLOEXEC) == 0,
          "Cannot protect capture descriptors");
  std::vector<std::string> env;
  auto effective = environment;
  for (const auto &[key, value] : overrides)
    effective[key] = value;
  for (const auto &[key, value] : effective)
    env.push_back(key + "=" + value);
  Args rest(args.begin() + 1, args.end());
  boost::asio::io_context context;
  bp::posix::default_launcher launch;
  auto child = launch(context,
                      fs::path(args[0]).is_absolute()
                          ? boost::filesystem::path(args[0])
                          : bp::environment::find_executable(args[0], env),
                      rest, bp::process_environment(env),
                      bp::process_start_dir(root.string()),
                      bp::process_stdio{boost::filesystem::path(in),
                                        stdout_file.get(), stderr_file.get()},
                      OwnGroup{});
  auto began = std::chrono::steady_clock::now();
  bool stopped = false;
  std::string failure;
  try {
    while (true) {
      siginfo_t info{};
      if (::waitid(P_PID, child.id(), &info, WEXITED | WNOWAIT | WNOHANG) !=
          0) {
        if (errno == EINTR)
          continue;
        throw std::runtime_error("Cannot observe native child exit");
      }
      if (info.si_signo == SIGCHLD)
        break;
      if (termination_requested.load(std::memory_order_relaxed) ||
          std::chrono::steady_clock::now() - began >= timeout) {
        failure = "Native command interrupted/timed out; daemon effects remain "
                  "ambiguous";
        break;
      }
      if ((fs::exists(out) && fs::file_size(out) > stdout_limit) ||
          (fs::exists(err) && fs::file_size(err) > command_capture_limit)) {
        failure = "Native command exceeded capture limit";
        break;
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(20));
    }
    // WNOWAIT reserves the leader PID until all its remaining group members are
    // fenced.
    if (::killpg(child.id(), SIGKILL) != 0 && errno != ESRCH &&
        !(errno == EPERM && no_live_group(child.id())))
      throw std::runtime_error("Cannot fence owned command group");
    auto code = child.wait();
    stopped = true;
    require(failure.empty(), failure + "; captures " + base.string());
    require(fs::file_size(out) <= stdout_limit &&
                fs::file_size(err) <= command_capture_limit,
            "Native capture exceeded limit; captures " + base.string());
    return {code, out, err};
  } catch (...) {
    if (!stopped) {
      ::killpg(child.id(), SIGKILL);
      child.wait();
    }
    throw;
  }
}
bool Process::interrupted() {
  return termination_requested.load(std::memory_order_relaxed);
}
NativeError::NativeError(Result value)
    : std::runtime_error("Native command failed: " + value.err + "\n" +
                         value.out),
      result(std::move(value)) {}
std::string successful(Result result) {
  if (result.code != 0)
    throw NativeError(std::move(result));
  auto text = result.out;
  while (!text.empty() && (text.back() == '\n' || text.back() == '\r'))
    text.pop_back();
  return text;
}
} // namespace cedar
