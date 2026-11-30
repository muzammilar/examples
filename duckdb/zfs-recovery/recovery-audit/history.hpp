#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string>
#include <vector>
namespace ducklab {
using json = nlohmann::json;
namespace fs = std::filesystem;
json load(const fs::path &path);
std::string sha256_file(const fs::path &path);
std::string sha256(const std::string &value);
std::vector<json> events(const fs::path &path);
json body(std::int64_t id, std::int64_t first, std::int64_t end,
          std::int64_t customers);
json reconcile(const fs::path &csv, const fs::path &root, const json &config);
json reconcile_legacy(const fs::path &csv, const fs::path &root,
                      const json &options);
json witness_hashes(const fs::path &root);
json replay_archive(const fs::path &root);
std::int64_t verify_arc(const std::string &memory, std::int64_t effective,
                        std::int64_t expected);
} // namespace ducklab
