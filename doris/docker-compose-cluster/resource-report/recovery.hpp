#pragma once

#include <nlohmann/json.hpp>
#include <string_view>

namespace doris {
nlohmann::json parse(std::string_view raw);
nlohmann::json topology(const nlohmann::json &observed);
nlohmann::json outage_attempt(const nlohmann::json &attempt);
void verify_backend_outage(const nlohmann::json &request);
} // namespace doris
