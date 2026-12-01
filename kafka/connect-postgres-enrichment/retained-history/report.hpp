#pragma once
#include <filesystem>
#include <istream>
#include <nlohmann/json.hpp>
#include <string_view>
namespace retained {
std::string_view source_sha256();
std::string_view health_source_sha256();
std::string_view compression_source_sha256();
std::string_view shutdown_source_sha256();
std::string_view custody_source_sha256();
std::string_view finalization_source_sha256();
nlohmann::json finalization(const nlohmann::json &request);
void verify_receipt(const nlohmann::json &result, std::string_view run_id,
                    std::string_view topic, bool mirrored);
nlohmann::json custody(const nlohmann::json &request);
nlohmann::json workload_sources(const std::filesystem::path &root,
                                const nlohmann::json &tracked);
nlohmann::json shutdown(const nlohmann::json &previous,
                        const nlohmann::json &stopped, std::istream &log,
                        bool docker_timestamps);
nlohmann::json compression(const nlohmann::json &request);
nlohmann::json native_health(const nlohmann::json &request);
nlohmann::json check(std::string_view mode, const std::filesystem::path &state,
                     const std::filesystem::path &case_path,
                     const nlohmann::json &facts);
} // namespace retained
