#pragma once
#include "resources.hpp"
#include <filesystem>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>
namespace recovery_report {
class InvalidHistory : public std::invalid_argument {
public:
  using std::invalid_argument::invalid_argument;
};
std::string_view history_source_sha256();
nlohmann::json history(const std::filesystem::path &root,
                       const std::filesystem::path &path,
                       const std::string &run);
std::string_view fault_source_sha256();
nlohmann::json mds_admission(std::string_view mode,
                             const nlohmann::json &input);
std::string_view kernel_source_sha256();
std::string_view placement_source_sha256();
nlohmann::json placement(const std::filesystem::path &root,
                         const std::filesystem::path &path);
nlohmann::json blocked_before_publication(const std::filesystem::path &root,
                                          const std::filesystem::path &log,
                                          std::string_view run);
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
