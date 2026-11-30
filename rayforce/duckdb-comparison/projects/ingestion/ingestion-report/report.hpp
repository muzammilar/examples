#pragma once
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string>
#include <string_view>
namespace ingestion_report {
using json = nlohmann::json;
namespace fs = std::filesystem;
std::string_view source_sha256() noexcept;
std::string digest(std::string_view bytes);
std::string read(const fs::path &path);
json parse(const std::string &bytes);
void check_sources(const fs::path &owner);
json summarize(const json &setup, const json &cases);
json publish(const fs::path &owner, const std::string &benchmark,
             const std::string &correctness);
} // namespace ingestion_report
