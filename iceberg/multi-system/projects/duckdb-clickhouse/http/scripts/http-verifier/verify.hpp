#pragma once

#include <cstdint>
#include <filesystem>
#include <nlohmann/json_fwd.hpp>

namespace http_witness {

nlohmann::json verify(const std::filesystem::path &root, std::int64_t rows);

} // namespace http_witness
