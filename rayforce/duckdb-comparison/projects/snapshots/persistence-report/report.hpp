#pragma once

#include <array>
#include <cstdint>
#include <filesystem>
#include <nlohmann/json.hpp>
#include <string_view>

namespace snapshots {
std::string_view source_sha256() noexcept;
nlohmann::json encoded_headers(const std::filesystem::path &lab,
                               const std::filesystem::path &storage,
                               std::uint64_t rows);
nlohmann::json report(const std::filesystem::path &lab,
                      const std::array<std::filesystem::path, 2> &inputs);
} // namespace snapshots
