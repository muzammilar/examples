#pragma once
#include <filesystem>
#include <nlohmann/json_fwd.hpp>
#include <string_view>
namespace compactor {
std::string_view source_sha256();
void admit_held_upload(const std::filesystem::path &case_path,
                       const nlohmann::json &request);
nlohmann::json check(const std::filesystem::path &case_path,
                     const nlohmann::json &metadata,
                     const nlohmann::json &result);
} // namespace compactor
