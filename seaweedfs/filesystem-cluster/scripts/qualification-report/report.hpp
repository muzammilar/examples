#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string_view>
namespace qualification {
std::string_view source_sha256();
struct Inputs {
  std::filesystem::path root, case_path, resources, native, locks;
};
nlohmann::json operation_summary(const std::filesystem::path &path,
                                 std::string_view success);
nlohmann::json journal_proof(const std::filesystem::path &lab);
nlohmann::json report(const Inputs &inputs, const nlohmann::json &envelope);
} // namespace qualification
