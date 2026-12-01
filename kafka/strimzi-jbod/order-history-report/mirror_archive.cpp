#include "report.hpp"

#include <algorithm>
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
    throw std::runtime_error("history directory is not an ordinary directory: " +
                             path.string());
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
} // namespace

std::string_view mirror_archive_source_sha256() noexcept {
  return ORDER_REPORT_SOURCE_SHA256;
}

json mirror_archive(const json &request) {
  const fs::path root = request.at("root").get<std::string>();
  if (!root.is_absolute() || root.native().find('\0') != std::string::npos ||
      fs::canonical(root) != root)
    throw std::runtime_error("history root must have real ancestry");
  require_directory(root);

  const bool archived = request.at("archived").get<bool>();
  if (!archived) {
    const auto owner = request.at("owner").get<std::string>();
    if (owner.size() != 32 ||
        owner.find_first_not_of("0123456789abcdef") != std::string::npos)
      throw std::runtime_error("invalid archive owner");
    for (const auto *name : {"archives", "cleanups"}) {
      const auto path = root / name;
      if (fs::symlink_status(path).type() != fs::file_type::not_found)
        require_directory(path);
    }
    require_missing(root / "archives" / owner);
    require_missing(root / "cleanups" / (owner + ".json"));
  }

  auto hashes = json::object();
  std::vector<std::string> entries, directories;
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
    collect(root, entry.path(), hashes, directories);
  }
  std::ranges::sort(entries);
  std::ranges::sort(directories);
  return {{"entries", entries}, {"directories", directories}, {"sha256", hashes}};
}
} // namespace orders
