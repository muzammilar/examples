#pragma once

#include <filesystem>
#include <istream>
#include <nlohmann/json.hpp>
#include <string_view>

namespace witness {
using Json = nlohmann::json;

std::string_view source_sha256();
Json read_json(std::istream &stream);
Json reconcile(const Json &request);
Json overlap(const Json &request);
Json rates(const Json &history);
Json journals(const std::filesystem::path &root, const Json &request);
} // namespace witness
