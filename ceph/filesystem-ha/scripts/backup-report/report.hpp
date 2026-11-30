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
} // namespace backup
