#pragma once
#include <chrono>
#include <filesystem>
#include <map>
#include <nlohmann/json.hpp>
#include <set>
#include <string>
#include <vector>
namespace slate {
namespace fs = std::filesystem;
using Json = nlohmann::json;
using Args = std::vector<std::string>;
void require(bool condition, const std::string &message);
void real_path(const fs::path &path, bool allow_missing = false);
std::string read(const fs::path &path);
Json load(const fs::path &path);
std::string sha256(const std::string &bytes);
std::string file_hash(const fs::path &path);
std::string unique();
std::string project_name(const fs::path &root);
void sync_directory(const fs::path &path);
void seal(const fs::path &path, const std::string &bytes);
void seal_json(const fs::path &path, const Json &value);
void replace(const fs::path &path, const std::string &bytes);
std::string materialize(const fs::path &root);
void complete(const std::string &run, const Json &fixture, const Json &done);
void exact(const Json &result);
void run_name(const std::string &run);
std::string witness(const fs::path &directory);
Json tree_hashes(const fs::path &directory);
void archive_files(const fs::path &results, const Json &intent);
void reserve_cleanup(const fs::path &results, const Json &intent);
std::string immutable_image(const Json &receipt);
Json resource_summary(const fs::path &cases, const std::string &run,
                      const Json &frozen_files);
void check_network_names(const Json &expected, const Json &observed);
Json resource_observation(const fs::path &directory,
                          const std::set<std::string> &before,
                          const std::string &prefix);
class Lock {
  int fd_;

public:
  explicit Lock(const fs::path &results);
  ~Lock();
  Lock(const Lock &) = delete;
  Lock &operator=(const Lock &) = delete;
};
struct Result {
  int code;
  std::string out;
  std::string err;
};
class Process {
public:
  fs::path root;
  std::map<std::string, std::string> environment;
  explicit Process(fs::path directory);
  Result run(const Args &args, std::chrono::milliseconds timeout,
             const std::string &input = "") const;
  static void observe_signals();
};
std::string successful(const Result &result);
class Lab {
  fs::path root_, results_;
  Process process_;
  std::string project_, image_;
  Result docker(const Args &args, int seconds = 90,
                const std::string &input = "");
  std::string compose(const Args &args, const std::string &input = "");
  std::string tool(const Args &args);
  Json inventory();
  void check_inventory(const Json &expected, bool allow_missing);
  void reject_collisions();
  Json owner();
  std::string verify();
  void start();
  void up();
  void destroy();
  void finish(const Json &intent);
  void validate_intent(const Json &intent);

public:
  explicit Lab(fs::path root);
  void run(const std::string &action);
};
} // namespace slate
