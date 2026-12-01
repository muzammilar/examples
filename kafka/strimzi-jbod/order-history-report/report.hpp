#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string>
#include <string_view>
namespace orders {
std::string_view source_sha256() noexcept;
std::string_view topology_source_sha256() noexcept;
std::string_view physical_source_sha256() noexcept;
std::string_view disk_source_sha256() noexcept;
std::string_view process_source_sha256() noexcept;
std::string_view job_source_sha256() noexcept;
std::string_view mirror_process_source_sha256() noexcept;
std::string_view archive_source_sha256() noexcept;
nlohmann::json mirror_archive(const nlohmann::json &request);
nlohmann::json jbod_archive(const nlohmann::json &request);
nlohmann::json jbod_image_plan(const nlohmann::json &request);
bool jbod_image_custody(const nlohmann::json &request);
std::string sealed_file_sha256(const std::filesystem::path &path);
nlohmann::json mirror_process(const nlohmann::json &request);
nlohmann::json jbod_owner(const nlohmann::json &request);
nlohmann::json jbod_job(const nlohmann::json &request);
nlohmann::json mirror_job(const nlohmann::json &request);
nlohmann::json jbod_disk(const nlohmann::json &request);
nlohmann::json jbod_process(const nlohmann::json &request);
nlohmann::json jbod_diagnostic_state(const nlohmann::json &proof,
                                     std::string_view run_id);
nlohmann::json capture_intents(const std::filesystem::path &path);
nlohmann::json physical_capture(const nlohmann::json &request, bool diagnostic);
nlohmann::json native_partitions(const std::string &text);
nlohmann::json native_embedded_json(const std::string &text);
nlohmann::json native_checkpoints(const std::string &text,
                                  const std::string &diagnostics,
                                  std::string_view group,
                                  std::string_view topic);
bool mirror_zero_offsets(const std::string &text, std::string_view topic);
std::string mirror_recovery_receipt(const nlohmann::json &request);
bool native_healthy(const nlohmann::json &snapshot,
                    const nlohmann::json &topics, const std::string &cluster);
bool jbod_healthy(const nlohmann::json &snapshot, const nlohmann::json &topics,
                  const std::string &cluster);
nlohmann::json reconcile(const std::filesystem::path &root,
                         const nlohmann::json &plan,
                         const nlohmann::json &phases, bool replication,
                         bool wire_bytes = false);
nlohmann::json summarize_docker(const std::filesystem::path &path);
nlohmann::json summarize_cri(const std::filesystem::path &path);
} // namespace orders
