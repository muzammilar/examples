#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string_view>
#include <vector>
namespace recovery_report {
std::string_view resource_source_sha256();
std::string_view fault_source_sha256();
std::string_view kernel_source_sha256();
nlohmann::json resources(const std::filesystem::path &root,
                         const std::filesystem::path &path);
nlohmann::json fault(const std::filesystem::path &root,
                     const std::filesystem::path &case_path,
                     const std::filesystem::path &resource,
                     const std::filesystem::path &native);
nlohmann::json
kernel_comparison(const std::filesystem::path &root,
                  const std::vector<std::filesystem::path> &paths);
nlohmann::json kernel_recovery(const std::filesystem::path &root,
                               const std::vector<std::filesystem::path> &paths);
} // namespace recovery_report
