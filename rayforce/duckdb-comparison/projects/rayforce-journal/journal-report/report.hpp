#pragma once
#include <filesystem>
#include <istream>
#include <nlohmann/json.hpp>
#include <string_view>
namespace journal_report {
std::string_view source_sha256();
std::string_view fault_source_sha256();
std::string_view body_source_sha256();
nlohmann::json reconcile_bodies(const std::filesystem::path &seed,
                                const std::filesystem::path &exported,
                                std::istream &events);
nlohmann::json reduce(const std::filesystem::path &root,
                      const std::filesystem::path &case_path);
nlohmann::json fault_plan(std::istream &journal,
                          const std::filesystem::path &history);
nlohmann::json known_tail(const std::filesystem::path &path,
                          std::string_view bytes, std::string_view expected);
} // namespace journal_report
