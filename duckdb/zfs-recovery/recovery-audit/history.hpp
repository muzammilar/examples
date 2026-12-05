#pragma once
#include <filesystem>
#include <cstdint>
#include <nlohmann/json.hpp>
#include <string>
#include <string_view>
#include <vector>
namespace ducklab {
using json = nlohmann::json;
namespace fs = std::filesystem;
std::string_view history_source_sha256() noexcept;
std::string_view availability_source_sha256() noexcept;
std::string_view journal_source_sha256() noexcept;
std::string_view resource_source_sha256() noexcept;
std::string_view retirement_source_sha256() noexcept;
std::string_view runtime_source_sha256() noexcept;
std::string_view suite_source_sha256() noexcept;
json suite_completion(const fs::path &owner, const fs::path &directory,
                      const json &request, bool archived = false);
json runtime_admission(const json &request);
json availability(const json &records);
json resource_summary(const json &records);
json load(const fs::path &path);
std::string sha256_file(const fs::path &path);
// Hash exactly the already-opened regular file prefix, refusing growth/short reads.
std::string sha256_descriptor(int descriptor, std::uint64_t expected_bytes);
std::string sha256(const std::string &value);
std::vector<json> events(const fs::path &path);
json body(std::int64_t id, std::int64_t first, std::int64_t end,
          std::int64_t customers);
json reconcile(const fs::path &csv, const fs::path &root, const json &config);
json reconcile_legacy(const fs::path &csv, const fs::path &root,
                      const json &options);
json witness_hashes(const fs::path &root);
void verify_replica_witnesses(const fs::path &root, std::int64_t rows);
json replay_archive(const fs::path &root);
json fixture_selection(const fs::path &owner, const json &request);
json prepare_retirement(const fs::path &owner, const fs::path &suite);
json validate_retirement(const fs::path &owner, const fs::path &suite);
json verify_live_case(const fs::path &owner, const fs::path &directory);
json live_publication(const fs::path &owner, const fs::path &directory,
                      const json &request);
std::int64_t verify_arc(const std::string &memory, std::int64_t effective,
                        std::int64_t expected);
} // namespace ducklab
