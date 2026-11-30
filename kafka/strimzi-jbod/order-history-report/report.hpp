#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string_view>
namespace orders {
std::string_view source_sha256() noexcept;
nlohmann::json reconcile(const std::filesystem::path &root,
                         const nlohmann::json &plan,
                         const nlohmann::json &phases, bool replication);
}
