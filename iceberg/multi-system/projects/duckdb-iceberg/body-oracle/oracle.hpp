#pragma once
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string_view>
namespace maintenance {
struct BodyMismatch : std::runtime_error {
  using std::runtime_error::runtime_error;
};
std::string_view source_sha256() noexcept;
nlohmann::json evaluate(const nlohmann::json &request);
} // namespace maintenance
