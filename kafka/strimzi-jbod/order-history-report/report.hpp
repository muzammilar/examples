#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string>
#include <string_view>
namespace orders {
std::string_view source_sha256() noexcept;
std::string_view topology_source_sha256() noexcept;
nlohmann::json native_partitions(const std::string &text);
nlohmann::json native_embedded_json(const std::string &text);
bool native_healthy(const nlohmann::json &snapshot,
                    const nlohmann::json &topics, const std::string &cluster);
bool jbod_healthy(const nlohmann::json &snapshot, const nlohmann::json &topics,
                  const std::string &cluster);
nlohmann::json reconcile(const std::filesystem::path &root,
                         const nlohmann::json &plan,
                         const nlohmann::json &phases, bool replication);
nlohmann::json summarize_docker(const std::filesystem::path &path);
nlohmann::json summarize_cri(const std::filesystem::path &path);
} // namespace orders
