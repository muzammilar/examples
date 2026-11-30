#pragma once
#include <chrono>
#include <cstdint>
#include <filesystem>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <nlohmann/json.hpp>
#include <set>
#include <string>
#include <thread>
#include <vector>

namespace cedar {
namespace fs = std::filesystem;
using Json = nlohmann::json;
using Args = std::vector<std::string>;
using Env = std::map<std::string, std::string>;
using Ids = std::set<int64_t>;
inline const Args backends{"cedar", "postgres"};
void require(bool, const std::string &);
int64_t now_ns();
std::string unique();
std::string read(const fs::path &);
void regular_file(const fs::path &);
Json load(const fs::path &);
void save(const fs::path &, const Json &); // atomic, fsynced publication
void seal(const fs::path &,
          const std::string &); // immutable exclusive creation
void directory(const fs::path &);
void sync_directory(const fs::path &);
void replace(const fs::path &, const std::string &);
void publish_capture(const fs::path &source, const fs::path &destination);
std::string sha256(const std::string &);
std::string file_hash(const fs::path &);
Json source_hashes(const fs::path &);
std::string setting(const std::string &, const std::string & = "");
int bounded_setting(const std::string &, int, int, int);
double median(std::vector<double>);
double percentile(std::vector<double>, double);
inline constexpr std::uintmax_t command_capture_limit = 16 * 1024 * 1024;
inline constexpr std::uintmax_t analytics_capture_limit = 64 * 1024 * 1024;
Json journal(const fs::path &, bool active = false, std::uintmax_t max_bytes = 0);
Json json_lines(const std::string &);
using CsvCallback = std::function<void(const std::vector<std::string> &)>;
void csv_rows(const fs::path &, const std::vector<std::string> &,
              const CsvCallback &);
std::string body(int64_t);
Json compression(const fs::path &, bool exclude_read_time = true);
Json verify_export(const fs::path &, int64_t, const Ids &, const Ids &,
                   const Ids *required = nullptr);
Json check_read_history(const Json &, const Json &, int64_t);
Json phase_summary(const Json &, int64_t, int64_t);

struct Result {
  int code;
  std::string out, err;
};
struct CapturedOutput {
  int code;
  fs::path out, err;
};
class NativeError : public std::runtime_error {
public:
  Result result;
  explicit NativeError(Result value);
};
class Process {
public:
  fs::path root;
  Env environment;
  explicit Process(fs::path);
  Result run(const Args &,
             std::chrono::seconds timeout = std::chrono::seconds(300),
             const Env & = {}, const std::string &input = "") const;
  CapturedOutput capture(const Args &, std::chrono::seconds timeout,
                         std::uintmax_t stdout_limit, const Env & = {},
                         const std::string &input = "") const;
  static void observe_signals();
  static bool interrupted();
};
std::string successful(Result);
class Lock {
  int fd_;

public:
  explicit Lock(const fs::path &);
  ~Lock();
  Lock(const Lock &) = delete;
  Lock &operator=(const Lock &) = delete;
};

class Lab {
  void validate_local();
  void ensure_inventory(const Json &, bool);
  void destructive_cleanup();

public:
  fs::path root, results;
  Process process;
  std::string project, endpoint;
  explicit Lab(fs::path, bool connect = true);
  std::string run(const Args &, const Env & = {}, int timeout = 300,
                  const std::string &input = "");
  std::string compose(const Args &, const Env & = {}, int timeout = 300,
                      const std::string &input = "");
  Json inspect(const std::string &);
  bool absent(const std::string &kind, const std::string &identity);
  Json container(const std::string &);
  Json inventory();
  Json app(const std::string &, const Args &, const Env & = {},
           bool reader = false, int timeout = 300);
  Json maintenance(const fs::path &, const std::string &, const std::string &,
                   const Env & = {});
  // Named daemon tasks are receipted before launch and reconciled by immutable
  // ID.
  std::string start_actor(const std::string &, const Args &, const Env &,
                          const fs::path &);
  Json stop_actor(const std::string &, const fs::path &, const std::string &);
  Json wait_actor(const std::string &, const fs::path &, int timeout,
                  const std::string &role = "analytics");
  void guard_ready();
  std::pair<Ids, Ids> histories(const std::string &, bool active = false);
  Json read_history(const std::string &);
  Json reconcile(const std::string &, const std::string &target = "",
                 const Ids *required = nullptr, bool active = false);
  Json native_snapshot(const std::string &);
  Json sample_disk(const std::string &, const std::string &);
  void ensure_roles();
  void setup();
  void driver_checks();
  void exercise(const std::string &, const std::string &);
  void action(const std::string &);
};

class Recorder {
  Lab &lab_;
  fs::path path_;
  std::mutex mutex_;
  bool stopping_ = false;
  std::string phase_ = "setup";
  std::vector<std::pair<std::string, std::string>> targets_;
  std::thread thread_;
  std::exception_ptr error_;
  void loop();

public:
  Recorder(Lab &, fs::path, std::vector<std::pair<std::string, std::string>>);
  ~Recorder();
  void phase(const std::string &);
  void target(const std::string &, const std::string &);
  void close();
};
Json parse_native_io(const std::string &);
Json summarize_records(const Json &,
                       std::map<std::string, double> *cpu_observed_seconds =
                           nullptr);
Json summarize(const fs::path &);
Json native_values(const Json &);
std::string table(const Args &, const std::vector<Args> &);
void publish_recovery(Lab &);

class LiveCase {
  std::set<std::string> cleaned_;

public:
  Lab &lab;
  std::string backend, action, identity;
  fs::path root;
  int64_t first;
  std::map<std::string, std::string> actors;
  Json phases = Json::array();
  LiveCase(Lab &, std::string, std::string);
  void start();
  Json events(const std::string &);
  void assert_running();
  Json progress(Json before = Json::object(), int timeout = 30);
  void hold(Recorder &, const std::string &, int seconds = 5);
  void close();
};
// Project-local implementations linked into this single, parent-owned
// executable.
namespace analytical {
Json curate_files(const fs::path &, const fs::path &,
                  bool check_current_source = true);
Json query_summary(const Json &);
Json verify_query_evidence(const Json &, const Json &, int warmup,
                           int duration);
double verify_resource_evidence(const Json &, const Json &, int64_t, int64_t,
                                const std::string &, bool);
Json cpu_query_coverage(const Json &query, double observed_seconds);
Json workload_comparisons(const Json &, bool historical_replay = false);
void benchmark(Lab &);
void publish(Lab &, const fs::path &);
void offline_tests(const fs::path &);
} // namespace analytical
namespace mutable_workload {
void publish_functional(Lab &, const Args &);
Json curate_files(const fs::path &, const fs::path &,
                  bool check_current_source);
Json replay(const fs::path &, int64_t rows, int64_t pairs, bool reader = true);
Json replay_exports(const fs::path &, int64_t rows, int64_t pairs, bool reader,
                    const std::string &prefix);
void functional(Lab &, bool crash);
void benchmark(Lab &, bool diagnostic = false);
void publish(Lab &, const fs::path &);
void verify_archives(Lab &);
void offline_tests(const fs::path &);
} // namespace mutable_workload
} // namespace cedar
