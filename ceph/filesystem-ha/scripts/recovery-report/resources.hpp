#pragma once
#include <filesystem>
#include <nlohmann/json_fwd.hpp>
#include <string_view>

namespace recovery_report {
std::string_view resource_source_sha256();
nlohmann::json resources(const std::filesystem::path &root,
                         const std::filesystem::path &path);
} // namespace recovery_report
