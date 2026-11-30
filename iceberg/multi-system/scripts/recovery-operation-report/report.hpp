#pragma once

#include <filesystem>
#include <nlohmann/json_fwd.hpp>
#include <string_view>

namespace recovery {

std::string_view source_sha256() noexcept;
std::string_view resource_source_sha256() noexcept;
nlohmann::json summarize_resources(const nlohmann::json &records);
nlohmann::json operation_summary(const std::filesystem::path &case_directory);

} // namespace recovery
