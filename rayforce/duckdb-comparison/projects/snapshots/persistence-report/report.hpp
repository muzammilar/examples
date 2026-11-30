#pragma once

#include <array>
#include <filesystem>
#include <nlohmann/json.hpp>

namespace snapshots {
nlohmann::json report(const std::filesystem::path &lab,
                      const std::array<std::filesystem::path, 2> &inputs);
}
