#include <algorithm>
#include <array>
#include <filesystem>
#include <fstream>
#include <memory>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>

#include <archive.h>
#include <archive_entry.h>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>

namespace {
namespace fs = std::filesystem;
using Json = nlohmann::json;
constexpr std::size_t maximum_tar_size = 128 * 1024 * 1024;

void require(bool condition, std::string_view message) {
  if (!condition)
    throw std::runtime_error(std::string(message));
}

void check_archive(int result, archive *reader) {
  if (result != ARCHIVE_OK) {
    const auto *error = archive_error_string(reader);
    throw std::runtime_error(error ? error : "Cannot read witness archive");
  }
}

std::string sha256(std::string_view bytes) {
  std::array<unsigned char, 32> digest{};
  std::size_t size = 0;
  require(EVP_Q_digest(nullptr, "SHA256", nullptr, bytes.data(), bytes.size(),
                       digest.data(), &size) == 1 &&
              size == digest.size(),
          "Cannot hash witness evidence");
  constexpr char hex[] = "0123456789abcdef";
  std::string result;
  result.reserve(2 * digest.size());
  for (const auto byte : digest) {
    result.push_back(hex[byte >> 4]);
    result.push_back(hex[byte & 15]);
  }
  return result;
}

std::string read_tar(const Json &request) {
  const auto name = request.at("archive").get<std::string>();
  const fs::path path(name);
  require(path.is_absolute() && name.find('\0') == name.npos &&
              fs::canonical(path) == path && fs::is_regular_file(path),
          "Witness archive must be a physical regular file");
  const auto size = fs::file_size(path);
  require(size >= 1024 && size <= maximum_tar_size && size % 512 == 0,
          "Invalid witness tar size");
  std::string bytes(static_cast<std::size_t>(size), '\0');
  std::ifstream input(path, std::ios::binary);
  require(bool(input.read(bytes.data(), bytes.size())) &&
              input.peek() == std::char_traits<char>::eof() && !input.bad(),
          "Cannot read the complete witness tar");
  require(std::all_of(bytes.end() - 1024, bytes.end(),
                      [](char byte) { return byte == '\0'; }),
          "Witness tar is missing its end markers");
  return bytes;
}

std::string journal_digest(archive *reader, std::size_t size) {
  std::string contents(size, '\0');
  std::size_t offset = 0;
  while (offset < size) {
    const auto read =
        archive_read_data(reader, contents.data() + offset, size - offset);
    require(read > 0, "Incomplete witness journal");
    offset += static_cast<std::size_t>(read);
  }
  // Split by view so a long, corrupt line cannot allocate an additional copy.
  std::string_view remaining(contents);
  while (!remaining.empty()) {
    const auto next = remaining.find('\n');
    const auto line = remaining.substr(0, next);
    require(line.find('\0') == line.npos &&
                Json::accept(line.begin(), line.end()),
            "Invalid JSON in archived witness journal");
    if (next == remaining.npos)
      break;
    remaining.remove_prefix(next + 1);
  }
  return sha256(contents);
}

Json read_journals(std::string_view bytes) {
  const std::unique_ptr<archive, decltype(&archive_read_free)> reader(
      archive_read_new(), archive_read_free);
  require(bool(reader), "Cannot initialize witness archive reader");
  check_archive(archive_read_support_format_tar(reader.get()), reader.get());
  check_archive(
      archive_read_open_memory(reader.get(), bytes.data(), bytes.size()),
      reader.get());
  std::set<fs::path> seen;
  Json journals = Json::object();
  while (true) {
    archive_entry *entry = nullptr;
    const auto status = archive_read_next_header(reader.get(), &entry);
    if (status == ARCHIVE_EOF)
      break;
    check_archive(status, reader.get());
    const auto *raw_name = archive_entry_pathname(entry);
    require(raw_name && raw_name[0] != '\0', "Missing witness tar member name");
    const fs::path path(raw_name);
    require(!path.is_absolute() &&
                std::find(path.begin(), path.end(), "..") == path.end(),
            "Unsafe witness tar member");
    auto normalized = path.lexically_normal();
    if (normalized.filename().empty())
      normalized = normalized.parent_path();
    require(seen.insert(normalized).second, "Repeated witness tar member");
    const auto type = archive_entry_filetype(entry);
    const auto size = archive_entry_size(entry);
    require(!archive_entry_hardlink(entry) && !archive_entry_symlink(entry) &&
                ((type == AE_IFDIR && size == 0) ||
                 (type == AE_IFREG && size >= 0 &&
                  static_cast<std::uint64_t>(size) <= bytes.size())),
            "Unexpected type or size in witness tar");
    if (type == AE_IFREG && normalized.filename() == "journal.jsonl") {
      const auto key = "./" + normalized.generic_string();
      require(key == raw_name, "Noncanonical witness journal path");
      journals[key] =
          journal_digest(reader.get(), static_cast<std::size_t>(size));
    }
    check_archive(archive_read_data_skip(reader.get()), reader.get());
  }
  require(!seen.empty(), "Witness tar has no members");
  return journals;
}
} // namespace

nlohmann::json verify_witness_archive(const nlohmann::json &request) {
  const auto bytes = read_tar(request);
  auto journals = read_journals(bytes);
  const auto &required = request.at("required_journals");
  require(required.is_array(), "Invalid required witness journal roster");
  for (const auto &key : required)
    require(journals.contains(key.get<std::string>()),
            "A known case witness is missing; refuse teardown");
  return {{"archive_sha256", sha256(bytes)}, {"journals", std::move(journals)}};
}
