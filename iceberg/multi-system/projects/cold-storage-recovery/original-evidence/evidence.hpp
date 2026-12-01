#pragma once
#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <nlohmann/json_fwd.hpp>
#include <set>
#include <string>
#include <string_view>
namespace compound {
std::string_view source_sha256();
std::string_view preservation_source_sha256();
std::string_view planned_preservation_source_sha256();
std::string_view verification_source_sha256();
std::string_view retirement_source_sha256();
std::string_view cold_cleanup_source_sha256();
std::string_view registry_source_sha256();
std::string_view lifecycle_source_sha256();
std::string_view readback_source_sha256();
nlohmann::json check_cold_readback(const std::filesystem::path &path,
                                   const nlohmann::json &request);
nlohmann::json check_lifecycle(const std::filesystem::path &root,
                               const nlohmann::json &request);
nlohmann::json check_fixture_registry(const std::filesystem::path &root,
                                      const nlohmann::json &request);
nlohmann::json check_retirement_readonly(const std::filesystem::path &case_path,
                                         const nlohmann::json &request);
void require_cold_cleanup(const nlohmann::json &request);
nlohmann::json plan_cold_cleanup(const std::filesystem::path &case_path,
                                 const nlohmann::json &request);
void require_stopped_process(const nlohmann::json &record);
nlohmann::json inventory(const std::filesystem::path &case_path,
                         std::string_view excluded = "compound-archives");
std::int64_t latest_operation(const std::filesystem::path &case_path,
                              const nlohmann::json &files, std::int64_t initial,
                              bool fixture_timestamps = false);
nlohmann::json failed_preservation(const std::filesystem::path &case_path,
                                   const nlohmann::json &request);
nlohmann::json
check_planned_preservation(const std::filesystem::path &case_path,
                           const nlohmann::json &request);
nlohmann::json check_preservation_proof(const std::filesystem::path &case_path,
                                        const nlohmann::json &request);
nlohmann::json check_compound_receipt(const std::filesystem::path &case_path,
                                      const nlohmann::json &request);
nlohmann::json check_runtime_proof(const std::filesystem::path &lab,
                                   const nlohmann::json &request);
nlohmann::json check_native_versions(const std::filesystem::path &case_path,
                                     const nlohmann::json &request);
nlohmann::json check_verification(const std::filesystem::path &case_path,
                                  const nlohmann::json &request);
nlohmann::json check_clients(const std::filesystem::path &case_path,
                             const nlohmann::json &request);
nlohmann::json check_retirement_original(const std::filesystem::path &case_path,
                                         const nlohmann::json &request);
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
