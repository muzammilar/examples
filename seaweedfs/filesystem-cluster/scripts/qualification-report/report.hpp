#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string_view>
namespace qualification {
std::string_view source_sha256();
std::string_view http_source_sha256();
nlohmann::json http_metrics(const nlohmann::json &request);
nlohmann::json http_report(const std::filesystem::path &root,
                           const nlohmann::json &request);
struct Inputs {
  std::filesystem::path root, case_path, resources, native, locks;
};
nlohmann::json operation_summary(const std::filesystem::path &path,
                                 std::string_view success);
nlohmann::json journal_proof(const std::filesystem::path &lab);
nlohmann::json fault_admission(const std::filesystem::path &root,
                               const nlohmann::json &request);
nlohmann::json report(const Inputs &inputs, const nlohmann::json &envelope);
} // namespace qualification
