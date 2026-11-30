#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string_view>
namespace journal_report {
std::string_view source_sha256();
nlohmann::json reduce(const std::filesystem::path &root,
                      const std::filesystem::path &case_path);
} // namespace journal_report
