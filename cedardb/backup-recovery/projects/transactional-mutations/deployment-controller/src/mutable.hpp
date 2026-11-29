#pragma once
#include "cedar.hpp"
#include <array>
namespace cedar::mutable_workload {
struct FunctionalReportArguments {
  std::vector<fs::path> cases, failures;
  fs::path diagnostic;
  bool help = false;
};
FunctionalReportArguments parse_functional_report_arguments(const Args &);
Json functional_group_metadata(const Json &cases, const Json &diagnostic,
                               const Json &current_sources,
                               const std::string &workload_image);
std::array<int64_t, 2> pair_ids(int64_t index);
Json row_body(int64_t identity, int64_t revision = 0, bool right = false);
std::string operation(int64_t sequence);
Json replay(const fs::path &, int64_t rows, int64_t pairs, bool reader);
Json replay_exports(const fs::path &, int64_t rows, int64_t pairs, bool reader,
                    const std::string &prefix);
Json verify_reads(const fs::path &, const Json &, const Ids &);
Json measured_samples(const Json &, int64_t start, int64_t end);
Json live_summary(const Json &, int64_t start, int64_t end, double seconds);
void cohort_gate(const Json &);
void verify_fresh_processes(const Json &, int trials);
Json compact_environment(const Json &);
Json operation_timings(const Json &);
fs::path historical_source(const fs::path &, const std::string &);
void verify_sources(const fs::path &, const Json &);
class MutableCase {
  std::set<std::string> cleaned_;
  std::map<std::string, std::string> starts_;

public:
  Lab &lab;
  std::string backend, identity, schema, owner;
  fs::path root;
  int64_t rows, pairs;
  Env env;
  std::map<std::string, std::string> actors;
  Json config, phases = Json::array();
  MutableCase(Lab &, std::string, int64_t pairs = 8);
  Json command(const Args &, const Env & = {});
  void seed();
  Json snapshot();
  std::string path(const std::string &) const;
  void start();
  Json events(const std::string &) const;
  void assert_running();
  Json progress(Json before = Json::object());
  void hold(Recorder &, const std::string &, int seconds);
  void close();
  Json verify(bool concurrent = true);
  void drop_verified();
};
Json run_case(Lab &, const std::string &, bool crash);
Json benchmark_cell(Lab &, const std::string &, bool concurrent, int trial,
                    int warmup, int duration, int64_t pairs);
Json verify_cell(Lab &, const Json &, const Json &, bool require_epochs = true);
bool resource_epochs(const Json &);
Json curate_files(const fs::path &, const fs::path &,
                  bool check_current_source);
Json functional_prerequisites(Lab &, const Json &,
                              bool require_complete_source = true);
Json functional_report(Lab &, const std::vector<fs::path> &, const fs::path &,
                       const std::vector<fs::path> &);
} // namespace cedar::mutable_workload
