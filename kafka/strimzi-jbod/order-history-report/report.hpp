#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
namespace orders {
nlohmann::json reconcile(const std::filesystem::path &root,
                         const nlohmann::json &plan,
                         const nlohmann::json &phases, bool replication);
}
