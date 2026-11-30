#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string_view>
namespace retained {
std::string_view source_sha256();
nlohmann::json check(std::string_view mode, const std::filesystem::path &state,
                     const std::filesystem::path &case_path,
                     const nlohmann::json &facts);
} // namespace retained
