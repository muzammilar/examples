#pragma once

#include <cstdint>
#include <filesystem>
#include <nlohmann/json_fwd.hpp>
#include <string_view>

namespace manifest {

std::string_view source_sha256();

enum class Outcome { healthy, handled_error, native_abort };

Outcome assess_probe(std::string_view mode, const nlohmann::json &state,
                     const nlohmann::json &report, std::string_view journal,
                     std::string_view stderr_log, std::int64_t rows,
                     std::string_view metadata_prefix);

nlohmann::json score_observation(const nlohmann::json &observation);
nlohmann::json select_fixture(std::string_view request);
nlohmann::json replay_case(const std::filesystem::path &path);

} // namespace manifest
