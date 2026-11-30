#include "evidence.hpp"

#include <fstream>
#include <limits>
#include <nlohmann/json.hpp>
#include <stdexcept>

namespace manifest::evidence {

void require(bool condition, std::string_view message) {
  if (!condition)
    throw std::runtime_error(std::string(message));
}

const std::string &string(const json &value, std::string_view key) {
  return value.at(key).get_ref<const std::string &>();
}

std::int64_t integer(const json &value, std::string_view key) {
  const auto &field = value.at(key);
  require(field.is_number_integer() &&
              (!field.is_number_unsigned() ||
               field.get<std::uint64_t>() <=
                   std::numeric_limits<std::int64_t>::max()),
          "Non-integral or out-of-range field: " + std::string(key));
  return field.get<std::int64_t>();
}

std::int64_t snapshot_id(const json &snapshot) {
  const auto id = integer(snapshot, "snapshot_id");
  require(id > 0, "Expected a positive integral snapshot ID");
  return id;
}

bool flag(const json &value, std::string_view key) {
  return value.at(key).get<bool>();
}

bool digits(std::string_view value, std::string_view allowed) {
  return !value.empty() && value.find_first_not_of(allowed) == value.npos;
}

std::string uuid_key(std::string_view id) {
  require(id.size() == 36, "Expected a canonical case/table UUID");
  std::string key;
  for (const auto length : {8, 4, 4, 4, 12}) {
    const auto group = id.substr(0, length);
    require(digits(group, "0123456789abcdef"), "Noncanonical case/table UUID");
    key.append(group);
    id.remove_prefix(length);
    if (!id.empty()) {
      require(id.front() == '-', "Noncanonical case/table UUID");
      id.remove_prefix(1);
    }
  }
  return key;
}

std::string metadata_prefix(const json &snapshot, std::string_view table) {
  const auto &uuid = string(snapshot, "table_uuid");
  const auto prefix =
      "/warehouse/lab/" + std::string(table) + "-" + uuid + "/metadata/";
  const auto uri = std::string_view(string(snapshot, "metadata_location"));
  const auto owned = "s3:/" + prefix;
  constexpr std::string_view suffix = ".metadata.json";
  constexpr std::string_view invalid = "/%\\?#*[]{}";
  constexpr std::string_view error =
      "Snapshot is outside the exact owned table or metadata filename";
  require(uri.starts_with(owned) && uri.ends_with(suffix), error);
  const auto filename = uri.substr(owned.size());
  require(filename.size() > suffix.size() &&
              filename.find_first_of(invalid) == filename.npos,
          error);
  for (const auto byte : filename)
    require(static_cast<unsigned char>(byte) >= 0x20 && byte != 0x7f, error);
  return prefix;
}

std::string read_file(const fs::path &path, std::uintmax_t limit) {
  require(fs::is_regular_file(fs::symlink_status(path)),
          "Missing or non-regular evidence: " + path.string());
  const auto size = fs::file_size(path);
  require(size <= limit, "Evidence exceeds byte limit: " + path.string());
  std::string data(size, '\0');
  std::ifstream stream(path, std::ios::binary);
  require(stream.read(data.data(), static_cast<std::streamsize>(data.size())) &&
              stream.peek() == std::ifstream::traits_type::eof() &&
              !stream.bad(),
          "Could not read complete evidence: " + path.string());
  return data;
}

json load(const fs::path &path) { return json::parse(read_file(path)); }

fs::path real_directory(const fs::path &path) {
  require(fs::is_directory(fs::symlink_status(path)),
          "Missing or linked evidence directory: " + path.string());
  return path;
}

} // namespace manifest::evidence
