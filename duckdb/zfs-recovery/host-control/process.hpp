#pragma once
#include "history.hpp"
#include <chrono>
#include <map>
namespace ducklab {
enum class GroupStop { bounded, required };
struct CommandDeadline {
  std::chrono::milliseconds execution{30000};
  std::chrono::milliseconds terminate_grace{2000};
  std::chrono::milliseconds kill_grace{2000};
};
// evidence must be a newly created, caller-owned directory. stdout/stderr and
// invocation/result records are exclusive, durable evidence, never pipe
// buffers. The result describes the local CLI only; remote side effects need
// reconciliation. GroupStop::required holds the direct child's reserved identity
// on all completion/error paths until group stop is proven. It may wait forever;
// use it when the caller holds storage ownership that cannot safely be released.
using Environment = std::map<std::string, std::string>;
void observe_signals();
bool interrupted();
// Unlimited-lifetime console child in its own process group. SIGINT/SIGTERM
// request SIGTERM then SIGKILL after shutdown_grace. Keep the leader reserved
// until every same-group descendant stops; no bounded shutdown is claimed.
// Returns 130 if interrupted, otherwise the child exit code or 128 + signal.
int supervise_console(const std::vector<std::string> &argv,
                      std::chrono::milliseconds shutdown_grace);
Environment local_docker_environment(const fs::path &evidence,
                                     const std::string &endpoint);
json command(const std::vector<std::string> &argv, const fs::path &evidence,
             CommandDeadline deadlines = {}, const Environment &overrides = {},
             GroupStop stop = GroupStop::bounded);
json inspect_owned(const fs::path &example, const std::string &role,
                   const json &inspection);
} // namespace ducklab
