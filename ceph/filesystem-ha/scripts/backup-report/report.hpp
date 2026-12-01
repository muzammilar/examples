#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string_view>
namespace backup {
std::string_view source_sha256();
struct Inputs {
  std::filesystem::path root, manifest, create, restore;
};
nlohmann::json observations(const Inputs &inputs);
nlohmann::json guest_io(const nlohmann::json &before,
                        const nlohmann::json &after);
nlohmann::json report(const Inputs &inputs, const nlohmann::json &resources);
std::string_view archive_source_sha256();
nlohmann::json validate_archive(const std::filesystem::path &root,
                                const std::filesystem::path &archive,
                                std::string_view run,
                                const std::filesystem::path &witness);
nlohmann::json validate_manifest(const std::filesystem::path &root,
                                 const std::filesystem::path &manifest);
nlohmann::json backup_manifest(const std::filesystem::path &root,
                               const nlohmann::json &request);
} // namespace backup
