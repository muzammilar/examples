#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string_view>
#include <vector>
namespace benchmark_report {
std::string_view source_sha256() noexcept;
nlohmann::json case_log(const nlohmann::json &request);
nlohmann::json duckdb_recovery_activity(const nlohmann::json &request);
nlohmann::json publish(const std::filesystem::path &root,
                       const std::vector<std::filesystem::path> &runs);
} // namespace benchmark_report
