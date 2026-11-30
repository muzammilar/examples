#pragma once
#include "history.hpp"
#include <chrono>
#include <map>
namespace ducklab {
struct CommandDeadline {
  std::chrono::milliseconds execution{30000};
  std::chrono::milliseconds terminate_grace{2000};
  std::chrono::milliseconds kill_grace{2000};
};
// evidence must be a newly created, caller-owned directory. stdout/stderr and
// invocation/result records are exclusive, durable evidence, never pipe
// buffers. The result describes the local CLI only; remote side effects need
// reconciliation.
using Environment = std::map<std::string, std::string>;
void observe_signals();
bool interrupted();
Environment local_docker_environment(const fs::path &evidence,
                                     const std::string &endpoint);
json command(const std::vector<std::string> &argv, const fs::path &evidence,
             CommandDeadline deadlines = {}, const Environment &overrides = {});
json inspect_owned(const fs::path &example, const std::string &role,
                   const json &inspection);
} // namespace ducklab
