#include "proof.hpp"

#include <algorithm>
#include <array>
#include <charconv>
#include <cstdint>
#include <fstream>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <set>
#include <stdexcept>
#include <vector>
#include <zlib.h>

namespace aof {
namespace {
using nlohmann::json;
constexpr std::size_t max_body = 1 << 20;
constexpr std::size_t max_payload = 512 * max_body;
constexpr std::size_t max_records = 1'000'000;
constexpr std::uint32_t commit_length = 0xffffffff;
constexpr std::uint32_t commit_magic = 0xb0ad63c9;

void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}

std::ifstream file(const std::filesystem::path &path) {
  namespace fs = std::filesystem;
  const auto absolute = fs::absolute(path);
  require(absolute == absolute.lexically_normal() &&
              fs::is_regular_file(fs::symlink_status(absolute)),
          "missing or linked AOF evidence file");
  for (auto parent = absolute.parent_path(); parent != parent.root_path();
       parent = parent.parent_path())
    require(!fs::is_symlink(fs::symlink_status(parent)),
            "linked AOF evidence ancestry");
  std::ifstream input(absolute, std::ios::binary);
  require(bool(input), "cannot open AOF evidence file");
  return input;
}

std::uint32_t little_endian(const unsigned char *bytes) {
  return std::uint32_t(bytes[0]) | (std::uint32_t(bytes[1]) << 8) |
         (std::uint32_t(bytes[2]) << 16) | (std::uint32_t(bytes[3]) << 24);
}

struct ByteEdit {
  std::size_t offset;
  unsigned char value;

  json detail() const {
    return {{"offset", offset},
            {"old_byte", value},
            {"new_byte", value ^ 1},
            {"bits_changed", 1}};
  }
};

std::string sha256(std::string_view body) {
  std::array<unsigned char, 32> digest{};
  unsigned bytes{};
  require(EVP_Digest(body.data(), body.size(), digest.data(), &bytes,
                     EVP_sha256(), nullptr) == 1 &&
              bytes == digest.size(),
          "cannot hash AOF export body");
  constexpr std::string_view hex = "0123456789abcdef";
  std::string result;
  result.reserve(2 * digest.size());
  for (const auto byte : digest) {
    result += hex[byte >> 4];
    result += hex[byte & 15];
  }
  return result;
}

bool digest_form(const json &value) {
  if (!value.is_string())
    return false;
  const std::string_view text = value.get_ref<const std::string &>();
  return text.size() == 64 &&
         text.find_first_not_of("0123456789abcdef") == text.npos;
}

template <typename Number> Number decimal(std::string_view value) {
  Number number{};
  const auto end = value.data() + value.size();
  const auto parsed = std::from_chars(value.data(), end, number);
  require(parsed.ec == std::errc{} && parsed.ptr == end,
          "invalid native AOF integer field");
  return number;
}

json witness(const std::filesystem::path &path) {
  auto input = file(path);
  std::string encoded;
  std::array<char, 65536> block{};
  constexpr auto max_bytes = 128 * max_body;
  while (input.read(block.data(), block.size()) || input.gcount()) {
    const std::string_view bytes(block.data(), input.gcount());
    require(bytes.find('\0') == bytes.npos, "NUL in AOF witness");
    require(bytes.size() <= max_bytes - encoded.size(),
            "oversized AOF witness");
    encoded.append(bytes);
  }
  require(input.eof() && !input.bad(), "AOF witness read failed");
  using Event = json::parse_event_t;
  std::vector<std::set<std::string>> keys;
  return json::parse(encoded, [&](int, Event event, json &value) {
    if (event == Event::object_start)
      keys.emplace_back();
    else if (event == Event::key)
      require(keys.back().insert(value.get<std::string>()).second,
              "duplicate key in AOF witness");
    else if (event == Event::object_end)
      keys.pop_back();
    return true;
  });
}
} // namespace

std::string_view source_sha256() { return AOF_SOURCE_SHA256; }

json fault_plan(std::istream &input) {
  struct Record {
    ByteEdit length;
    ByteEdit tail;
  };
  struct Commit {
    ByteEdit magic;
    std::size_t records;
  };
  std::vector<Record> records;
  std::vector<Commit> commits;
  std::array<unsigned char, 8> header{};
  std::vector<unsigned char> payload;
  std::size_t offset = 0, payload_bytes = 0;
  while (input.read(reinterpret_cast<char *>(header.data()), header.size()) ||
         input.gcount()) {
    require(input.gcount() == static_cast<std::streamsize>(header.size()),
            "AOF fixture has an incomplete header");
    const auto length = little_endian(header.data());
    const auto checksum = little_endian(header.data() + 4);
    if (length == commit_length) {
      require(checksum == commit_magic && commits.size() < max_records,
              "AOF commit marker differs");
      require(records.size() > (commits.empty() ? 0 : commits.back().records),
              "AOF commit marker covers no new records");
      commits.push_back({{offset + 4, header[4]}, records.size()});
      offset += header.size();
      continue;
    }
    require(length >= 64 && length <= max_body &&
                length <= max_payload - payload_bytes &&
                records.size() < max_records,
            "AOF fixture record size differs");
    payload.resize(length);
    require(bool(input.read(reinterpret_cast<char *>(payload.data()), length)),
            "AOF fixture has an incomplete body");
    const auto crc = crc32(0, header.data(), 4);
    require(crc32(crc, payload.data(), length) == checksum,
            "AOF fixture CRC differs from pinned length+payload format");
    records.push_back({{offset, header[0]},
                       {offset + header.size() + length - 1, payload.back()}});
    offset += header.size() + length;
    payload_bytes += length;
  }
  require(input.eof() && !input.bad(), "AOF fixture read failed");
  require(records.size() >= 300 && commits.size() >= 3 &&
              commits.back().records == records.size(),
          "AOF fixture needs three committed groups and no uncommitted suffix");
  const auto &middle = records[records.size() / 2];
  return {{"payload", middle.tail.detail()},
          {"length", middle.length.detail()},
          {"middle-commit", commits[commits.size() / 2].magic.detail()},
          {"last-commit", commits.back().magic.detail()},
          {"uncommitted-trailer",
           {{"appended_hex", "010203"}, {"bytes_added", 3}}}};
}

json scan(const std::filesystem::path &export_path,
          const std::filesystem::path &witness_path, std::size_t rows,
          std::size_t body_size) {
  require(rows >= 1 && rows <= max_records && body_size >= 64 &&
              body_size <= max_body && rows <= max_payload / body_size,
          "AOF export exceeds the fixture limits");
  const auto expected = witness(witness_path);
  const auto &count = expected.at("acknowledged_prefix");
  const auto &size = expected.at("bytes_per_payload");
  const auto &digests = expected.at("payload_sha256_by_lsn");
  require(count.is_number_integer() && count == rows &&
              size.is_number_integer() && size == body_size &&
              digests.is_array() && digests.size() == rows &&
              std::ranges::all_of(digests, digest_form),
          "persisted witness differs from the declared fixture");
  auto input = file(export_path);
  std::vector<char> line(max_body + 32);
  std::vector<bool> observed(rows);
  std::vector<std::size_t> wrong, missing;
  std::size_t good = 0;
  while (input.getline(line.data(), line.size()) || input.gcount()) {
    require(!input.fail() && !input.eof(),
            "oversized or incomplete AOF export row");
    const std::string_view row(line.data(), input.gcount() - 1);
    const auto separator = row.find('\t');
    require(separator != row.npos, "missing LSN in AOF export");
    const auto id = decimal<std::size_t>(row.substr(0, separator));
    require(id < rows && !observed[id], "unexpected/duplicate native LSN");
    observed[id] = true;
    const auto body = row.substr(separator + 1);
    if (body.size() == body_size &&
        sha256(body) == digests[id].get_ref<const std::string &>())
      ++good;
    else
      wrong.push_back(id);
  }
  require(input.eof() && !input.bad(), "AOF export read failed");
  for (std::size_t id = 0; id < rows; ++id)
    if (!observed[id])
      missing.push_back(id);
  return {{"acknowledged", rows},
          {"bodies_verified", good},
          {"missing_acknowledged", missing.size()},
          {"missing_ids", missing},
          {"wrong_bodies", wrong.size()},
          {"wrong_ids", wrong},
          {"duplicate_ids", 0}};
}

json status(const std::filesystem::path &path, std::string_view mode) {
  require(mode == "open" || mode == "scan", "unknown native AOF outcome mode");
  auto input = file(path);
  const std::string_view prefix = mode == "open" ? "OPEN\t" : "SCAN\t";
  std::vector<std::int64_t> values;
  for (std::string line; std::getline(input, line);) {
    if (!line.starts_with(prefix))
      continue;
    require(values.empty() && !input.eof(),
            "ambiguous or incomplete AOF outcome");
    std::string_view tail(line);
    tail.remove_prefix(prefix.size());
    while (true) {
      const auto tab = tail.find('\t');
      values.push_back(decimal<std::int64_t>(tail.substr(0, tab)));
      if (tab == tail.npos)
        break;
      tail.remove_prefix(tab + 1);
    }
  }
  require(input.eof() && !input.bad() &&
              values.size() == (mode == "open" ? 2 : 3),
          "missing/malformed native AOF outcome");
  return values;
}
} // namespace aof
