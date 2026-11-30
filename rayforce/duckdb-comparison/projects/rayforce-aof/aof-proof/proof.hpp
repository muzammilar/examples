#pragma once

#include <cstddef>
#include <filesystem>
#include <istream>
#include <nlohmann/json_fwd.hpp>
#include <string_view>

namespace aof {
std::string_view source_sha256();
nlohmann::json fault_plan(std::istream &input);
nlohmann::json scan(const std::filesystem::path &export_path,
                    const std::filesystem::path &witness_path, std::size_t rows,
                    std::size_t body_size);
nlohmann::json status(const std::filesystem::path &path, std::string_view mode);
} // namespace aof
