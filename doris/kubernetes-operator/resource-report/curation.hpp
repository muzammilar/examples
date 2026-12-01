#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string>
#include <string_view>

namespace operator_evidence {
nlohmann::json json_text(std::string_view text);
nlohmann::json json_file(const std::filesystem::path &path);
std::string text_file(const std::filesystem::path &path);
nlohmann::json native_resources(const std::filesystem::path &root,
                                const std::filesystem::path &path);
nlohmann::json resource_history(const std::filesystem::path &root,
                                const std::filesystem::path &path);
nlohmann::json curate(const std::filesystem::path &root,
                      const std::string &tested_at);
} // namespace operator_evidence
