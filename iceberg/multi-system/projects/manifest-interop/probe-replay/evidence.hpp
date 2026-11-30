#pragma once

#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <nlohmann/json_fwd.hpp>
#include <string>
#include <string_view>

namespace manifest::evidence {
namespace fs = std::filesystem;
using nlohmann::json;

void require(bool condition, std::string_view message);
const std::string &string(const json &value, std::string_view key);
std::int64_t integer(const json &value, std::string_view key);
std::int64_t snapshot_id(const json &snapshot);
bool flag(const json &value, std::string_view key);
bool digits(std::string_view value, std::string_view allowed);
std::string uuid_key(std::string_view id);
std::string metadata_prefix(const json &snapshot, std::string_view table);
std::string read_file(const fs::path &path, std::uintmax_t limit = 1024 * 1024);
json load(const fs::path &path);
fs::path real_directory(const fs::path &path);
} // namespace manifest::evidence
