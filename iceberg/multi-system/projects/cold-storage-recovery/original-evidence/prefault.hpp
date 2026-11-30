#pragma once
#include <filesystem>
#include <nlohmann/json_fwd.hpp>
#include <string_view>
namespace prefault {
std::string_view source_sha256();
nlohmann::json check(const std::filesystem::path &case_path,
                     std::string_view mode, const nlohmann::json &request);
} // namespace prefault
