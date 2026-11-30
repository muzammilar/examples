#include "history.hpp"
#include <array>
#include <cmath>
#include <fstream>
#include <set>
#include <stdexcept>

namespace ducklab {
std::string_view suite_source_sha256() noexcept {
  return DUCKLAB_SOURCE_DIGEST;
}
namespace {
void require(bool value, const char *message) {
  if (!value)
    throw std::runtime_error(message);
}
fs::path checked(const fs::path &owner, const fs::path &path, bool directory) {
  for (const auto &part : path)
    require(part != "..", "suite evidence path escapes its owner");
  const auto full = fs::absolute(path).lexically_normal();
  const auto relative = full.lexically_relative(owner / "results");
  require(!relative.empty() && relative != "." && *relative.begin() != "..",
          "owned suite evidence required");
  for (auto parent = full;; parent = parent.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(parent)),
            "linked suite evidence rejected");
    if (parent == parent.root_path())
      break;
  }
  require(directory ? fs::is_directory(full) : fs::is_regular_file(full),
          "missing or nonregular suite evidence");
  return full;
}
json document(const fs::path &path) {
  std::ifstream input(path, std::ios::binary);
  require(bool(input), "cannot read suite document");
  std::array<char, 65536> block{};
  std::string body;
  while (input.read(block.data(), block.size()) || input.gcount()) {
    require(body.size() + static_cast<std::size_t>(input.gcount()) <=
                4 * 1024 * 1024,
            "oversized suite document");
    body.append(block.data(), input.gcount());
  }
  require(input.eof() && !input.bad() && body.find('\0') == body.npos,
          "invalid suite document bytes");
  std::vector<std::set<std::string>> keys;
  return json::parse(body, [&](int, json::parse_event_t event, json &value) {
    if (event == json::parse_event_t::object_start)
      keys.emplace_back();
    else if (event == json::parse_event_t::object_end)
      keys.pop_back();
    else if (event == json::parse_event_t::key)
      require(keys.back().insert(value.get<std::string>()).second,
              "duplicate suite document field");
    return true;
  });
}
bool exact(const json &left, const json &right) {
  if (left.type() != right.type() || left.size() != right.size())
    return false;
  if (left.is_object()) {
    for (const auto &[key, value] : left.items())
      if (!right.contains(key) || !exact(value, right.at(key)))
        return false;
    return true;
  }
  if (left.is_array()) {
    for (std::size_t index = 0; index < left.size(); ++index)
      if (!exact(left[index], right[index]))
        return false;
    return true;
  }
  return left == right;
}
void positive(const json &value) {
  require((value.is_number_unsigned() && value.get<std::uint64_t>() > 0) ||
              (value.is_number_integer() && value.get<std::int64_t>() > 0),
          "expected positive integral suite counter");
}
void sources(const json &value) {
  require(value.is_object() && !value.empty(), "suite source inventory missing");
  for (const auto &[name, hash] : value.items()) {
    const fs::path path(name);
    require(!path.empty() && !path.is_absolute() &&
                path.lexically_normal() == path,
            "invalid suite source pathname");
    for (const auto &part : path)
      require(part != "..", "suite source pathname escapes owner");
    require(hash.is_string(), "invalid suite source digest");
    const auto &text = hash.get_ref<const std::string &>();
    require(text.size() == 64 &&
                text.find_first_not_of("0123456789abcdef") == text.npos,
            "invalid suite source digest");
  }
}
} // namespace
json suite_completion(const fs::path &owner_path, const fs::path &directory,
                      const json &request, bool archived) {
  const auto owner = fs::absolute(owner_path).lexically_normal();
  const auto root = checked(owner, directory, true);
  // A later native completion must never erase an earlier failed attempt.
  for (const auto name : {"failure.json", "finalization-failure.json"})
    require(fs::symlink_status(root / name).type() == fs::file_type::not_found,
            "suite has a preserved failure; cannot publish success");
  const auto config = document(checked(owner, root / "config.json", false));
  if (!archived)
    require(exact(config, request.at("config")),
            "suite config differs from the original host request");
  const json targets = {"disk-test", "crash-test", "replica-test", "verify-archives"};
  require(config.at("targets") == targets, "suite target inventory changed");
  positive(config.at("rows"));
  if (config.contains("archive_runtime"))
    require(config.at("archive_runtime") == "cpp", "invalid suite archive runtime");
  sources(config.at("source_sha256"));
  sources(request.at("source_sha256"));
  require(config.at("source_sha256") == request.at("source_sha256"),
          "source changed during full suite");
  if (!archived)
    require(request.at("steps").is_array() && request.at("steps").size() == 4,
            "suite lacks exact host-observed steps");
  json steps = json::array();
  for (const auto &target : targets) {
    const auto name = target.get<std::string>();
    const auto receipt_path = checked(owner, root / (name + ".json"), false);
    const auto step = document(receipt_path);
    if (!archived)
      require(exact(step, request.at("steps").at(steps.size())),
              "suite receipt differs from the host-observed step");
    require(step.is_object() && step.size() == 3 && step.at("target") == target,
            "suite target receipt differs from declared target");
    positive(step.at("wall_ns"));
    const auto &exit = step.at("exit_code");
    require((exit.is_number_integer() || exit.is_number_unsigned()) && exit == 0,
            "suite target did not exit successfully");
    require(fs::file_size(checked(owner, root / (name + ".log"), false)) > 0,
            "suite target log missing or empty");
    steps.push_back(step);
  }
  const auto summary = resource_summary(
      events(checked(owner, root / "resources.jsonl", false)));
  require(document(checked(owner, root / "resource-summary.json", false)) ==
              summary,
          "suite resource summary differs from raw observations");
  for (const auto role : {"primary", "standby", "controller"}) {
    const auto &observed = summary.at(role);
    for (const auto field :
         {"observed_cpu_core_seconds", "memory_sampled_max_bytes"}) {
      const auto &value = observed.at(field);
      require(value.is_number() && std::isfinite(value.get<double>()) &&
                  value.get<double>() >= 0,
              "missing full-suite active-role resource evidence");
    }
  }
  const json result = {{"passed", true}, {"steps", steps}};
  const bool recorded = fs::symlink_status(root / "result.json").type() !=
                        fs::file_type::not_found;
  require(!archived || recorded, "suite replay requires an existing recorded result");
  if (recorded)
    require(exact(document(checked(owner, root / "result.json", false)), result),
            "existing suite result differs; preserve the recorded verdict");
  return result;
}
} // namespace ducklab
