#include "report.hpp"

#include <algorithm>
#include <array>
#include <ranges>
#include <stdexcept>
#include <vector>

namespace orders {
namespace {
namespace fs = std::filesystem;
using nlohmann::json;

void require_missing(const fs::path &path) {
  if (fs::symlink_status(path).type() != fs::file_type::not_found)
    throw std::runtime_error("cleanup destination already exists: " +
                             path.string());
}

void require_directory(const fs::path &path) {
  if (!fs::is_directory(fs::symlink_status(path)))
    throw std::runtime_error(
        "history directory is not an ordinary directory: " + path.string());
}

fs::path archive_root(const json &request) {
  const fs::path root = request.at("root").get<std::string>();
  if (!root.is_absolute() || root.native().find('\0') != std::string::npos ||
      fs::canonical(root) != root)
    throw std::runtime_error("history root must have real ancestry");
  require_directory(root);
  return root;
}

bool hex(std::string_view value, std::size_t length) {
  return value.size() == length &&
         value.find_first_not_of("0123456789abcdef") == value.npos;
}

void destination(const fs::path &root, const std::string &owner) {
  if (!hex(owner, 32))
    throw std::runtime_error("invalid archive owner");
  if (fs::symlink_status(root / "archives").type() != fs::file_type::not_found)
    require_directory(root / "archives");
  require_missing(root / "archives" / owner);
}

void collect(const fs::path &root, const fs::path &path, json &hashes,
             std::vector<std::string> &directories) {
  const auto state = fs::symlink_status(path);
  const auto relative = path.lexically_relative(root).generic_string();
  if (fs::is_regular_file(state)) {
    hashes[relative] = sealed_file_sha256(path);
  } else if (fs::is_directory(state)) {
    directories.push_back(relative);
    for (const auto &entry : fs::directory_iterator(path))
      collect(root, entry.path(), hashes, directories);
  } else {
    throw std::runtime_error("unsupported history entry: " + path.string());
  }
}

json inventory(const fs::path &root, const std::vector<std::string> &entries) {
  auto hashes = json::object();
  std::vector<std::string> directories;
  for (const auto &name : entries)
    collect(root, root / name, hashes, directories);
  std::ranges::sort(directories);
  return {
      {"entries", entries}, {"directories", directories}, {"sha256", hashes}};
}
} // namespace

std::string_view archive_source_sha256() noexcept {
  return ORDER_REPORT_SOURCE_SHA256;
}

json mirror_archive(const json &request) {
  const auto root = archive_root(request);
  const bool archived = request.at("archived").get<bool>();
  if (!archived) {
    const auto owner = request.at("owner").get<std::string>();
    destination(root, owner);
    if (fs::symlink_status(root / "cleanups").type() !=
        fs::file_type::not_found)
      require_directory(root / "cleanups");
    require_missing(root / "cleanups" / (owner + ".json"));
  }

  std::vector<std::string> entries;
  for (const auto &entry : fs::directory_iterator(root)) {
    const auto name = entry.path().filename().string();
    if (!archived && (name == "archives" || name == "cleanups"))
      continue;
    if (name == "manifest.json") {
      if (!archived || !fs::is_regular_file(entry.symlink_status()))
        throw std::runtime_error("unexpected archive manifest entry");
      continue;
    }
    entries.push_back(name);
  }
  std::ranges::sort(entries);
  return inventory(root, entries);
}

json jbod_archive(const json &request) {
  constexpr std::array<std::string_view, 6> required{
      "witness",   "production",       "owner.json", "creation-intent.json",
      "down.json", "build-images.json"};
  constexpr std::array<std::string_view, 7> optional{
      "benchmark-platform.json",
      "clock-offset-probe.json",
      "core-production-numbers.json",
      "benchmark-numbers.json",
      "foreign-volumes-before-cleanup.json",
      "retained-setup-before.json",
      "retained-setup-after.json"};
  const auto root = archive_root(request);
  const bool archived = request.at("archived").get<bool>();
  if (!archived) {
    destination(root, request.at("owner").get<std::string>());
    require_directory(root / "witness");
    require_directory(root / "production");
    for (const auto name : required | std::views::drop(2))
      if (!fs::is_regular_file(fs::symlink_status(root / name)))
        throw std::runtime_error("missing/linked required archive receipt: " +
                                 std::string(name));
  }
  std::vector<std::string> entries;
  for (const auto &entry : fs::directory_iterator(root)) {
    const auto name = entry.path().filename().string();
    if (archived && name == "checksums.json") {
      if (!fs::is_regular_file(entry.symlink_status()))
        throw std::runtime_error("linked/nonregular archive checksum receipt");
      continue;
    }
    if (archived || std::ranges::find(required, name) != required.end() ||
        std::ranges::find(optional, name) != optional.end() ||
        (name.starts_with("build-") && name.ends_with(".log")) ||
        (name.starts_with("build-images-") && name.ends_with(".json")))
      entries.push_back(name);
  }
  std::ranges::sort(entries);
  return inventory(root, entries);
}

json jbod_image_plan(const json &request) {
  const auto &images = request.at("images");
  if (!images.is_object() || images.size() != 2 ||
      !images.contains("producer") || !images.contains("consumer"))
    throw std::runtime_error("expected both owned workload image receipts");
  auto result = json::object();
  for (const auto &[role, record] : images.items()) {
    const auto id = record.at("id").get<std::string>();
    if (!id.starts_with("sha256:") || !hex(std::string_view(id).substr(7), 64))
      throw std::runtime_error("invalid recorded workload image ID");
    result["kafka-strimzi-" + role + ":dev"] = id;
  }
  return result;
}

bool jbod_image_custody(const json &request) {
  const auto &rows = request.at("rows");
  if (!rows.is_array() || rows.size() != 1)
    throw std::runtime_error("expected one workload image inspection");
  const auto &image = rows.front();
  if (image.at("Id") != request.at("id") ||
      image.at("Config").at("Labels").at("lab.example.system") !=
          "kafka-strimzi-jbod")
    throw std::runtime_error("workload image ownership changed");
  if (!request.at("references").is_array() || !request.at("references").empty())
    throw std::runtime_error("workload image remains in use");
  return true;
}
} // namespace orders
