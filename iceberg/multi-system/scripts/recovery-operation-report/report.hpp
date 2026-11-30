#pragma once

#include <filesystem>
#include <nlohmann/json_fwd.hpp>

namespace recovery {

nlohmann::json operation_summary(const std::filesystem::path &case_directory);

} // namespace recovery
