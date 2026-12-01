#pragma once
#include <algorithm>
#include <array>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <nlohmann/json.hpp>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

namespace cdc {
namespace fs = std::filesystem;
using nlohmann::json;
inline void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}

inline fs::path owned(const fs::path &path, const fs::path &root) {
  const auto relative = path.lexically_relative(root);
  require(!relative.empty() && path == path.lexically_normal() &&
              std::ranges::none_of(
                  relative,
                  [](const auto &component) { return component == ".."; }) &&
              path.string().find('\0') == std::string::npos,
          "case evidence is outside its owned results tree");
  for (auto parent = path; parent != root; parent = parent.parent_path())
    require(!fs::is_symlink(fs::symlink_status(parent)),
            "linked case evidence");
  return path;
}

inline std::ifstream open_evidence(const fs::path &path, const fs::path &root) {
  const auto file = owned(path, root);
  require(fs::is_regular_file(fs::symlink_status(file)),
          "missing or non-regular case evidence");
  std::ifstream input(file, std::ios::binary);
  require(bool(input), "cannot open case evidence");
  return input;
}

inline json parse(std::string_view raw) {
  require(raw.find('\0') == raw.npos, "NUL in case evidence");
  using Event = json::parse_event_t;
  std::vector<std::set<std::string>> keys;
  return json::parse(raw, [&](int depth, Event event, json &value) {
    require(depth <= 64, "case evidence nesting exceeds the limit");
    if (event == Event::object_start)
      keys.emplace_back();
    else if (event == Event::key)
      require(keys.back().insert(value.get<std::string>()).second,
              "duplicate case evidence key");
    else if (event == Event::object_end)
      keys.pop_back();
    return true;
  });
}

inline json load(const fs::path &path, const fs::path &root) {
  auto input = open_evidence(path, root);
  std::string raw;
  std::array<char, 65536> chunk{};
  while (input.read(chunk.data(), chunk.size()) || input.gcount()) {
    require(raw.size() + static_cast<std::size_t>(input.gcount()) <=
                32 * 1024 * 1024,
            "Case metadata exceeds 32 MiB");
    raw.append(chunk.data(), static_cast<std::size_t>(input.gcount()));
  }
  require(input.eof() && !input.bad(), "cannot read case evidence");
  return parse(raw);
}

std::string_view correctness_source_sha256() noexcept;
json correctness(const fs::path &root, const json &request);
} // namespace cdc
