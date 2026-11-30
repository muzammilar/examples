#pragma once
#include <cstddef>
#include <filesystem>
#include <nlohmann/json_fwd.hpp>
#include <set>
#include <string>
#include <string_view>
namespace compound {
std::string_view source_sha256();
nlohmann::json inventory(const std::filesystem::path &case_path);
nlohmann::json seal(const std::filesystem::path &case_path,
                    const std::string &relative, const std::string &checksum,
                    std::size_t count, const nlohmann::json &files,
                    bool source);
nlohmann::json clients(const std::filesystem::path &case_path,
                       const std::set<std::string> &originals,
                       const nlohmann::json &files);
nlohmann::json original_evidence(const std::filesystem::path &case_path,
                                 const std::string &project);
} // namespace compound
