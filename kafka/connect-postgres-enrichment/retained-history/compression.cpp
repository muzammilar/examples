// Inspect copied Kafka magic-2 batch record sections, never broker storage.
#include "report.hpp"
#include <algorithm>
#include <array>
#include <boost/crc.hpp>
#include <cstdint>
#include <fstream>
#include <limits>
#include <lz4frame.h>
#include <memory>
#include <set>
#include <stdexcept>
#include <vector>

namespace retained {
namespace {
using nlohmann::json;
namespace fs = std::filesystem;
constexpr std::size_t BUDGET = 128 * 1024 * 1024;
void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
std::uint64_t big_endian(const unsigned char *bytes, unsigned count) {
  std::uint64_t value = 0;
  for (unsigned i = 0; i < count; ++i)
    value = (value << 8) | bytes[i];
  return value;
}
void add(json &value, std::string_view name, std::uint64_t amount) {
  const auto old = value.at(name).get<std::uint64_t>();
  require(amount <= UINT64_MAX - old, "compression counter overflow");
  value[name] = old + amount;
}
std::uint64_t decoded_size(const unsigned char *source, std::size_t size) {
  LZ4F_dctx *raw = nullptr;
  require(!LZ4F_isError(LZ4F_createDecompressionContext(&raw, LZ4F_VERSION)),
          "cannot initialize LZ4 decoder");
  const std::unique_ptr<LZ4F_dctx, decltype(&LZ4F_freeDecompressionContext)>
      context(raw, LZ4F_freeDecompressionContext);
  std::array<char, 1024 * 1024> output{};
  std::size_t offset = 0, remaining = 1;
  std::uint64_t total = 0;
  // The frame API permits context reuse after a complete frame, so account for
  // concatenated frames just as Python's lz4.frame file reader does.
  while (offset < size || remaining != 0) {
    std::size_t consumed = size - offset, produced = output.size();
    remaining = LZ4F_decompress(context.get(), output.data(), &produced,
                                source + offset, &consumed, nullptr);
    require(!LZ4F_isError(remaining), "invalid LZ4 record section");
    require(produced <= BUDGET - total,
            "decoded batch exceeds inspection budget");
    total += produced;
    offset += consumed;
    require(consumed != 0 || produced != 0, "truncated LZ4 record section");
  }
  require(size != 0, "empty LZ4 record section");
  return total;
}
json inspect(const fs::path &path) {
  const auto absolute = fs::absolute(path);
  for (auto p = absolute;; p = p.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(p)), "linked segment ancestry");
    if (p == p.root_path())
      break;
  }
  require(fs::is_regular_file(absolute), "missing or non-regular segment");
  std::ifstream input(absolute, std::ios::binary);
  require(bool(input), "cannot open copied segment");
  json groups = json::object();
  for (;;) {
    std::array<unsigned char, 12> prefix{};
    input.read(reinterpret_cast<char *>(prefix.data()), prefix.size());
    const auto received = input.gcount();
    if (received == 0 && input.eof() && !input.bad())
      break;
    require(received == std::streamsize(prefix.size()),
            "truncated batch prefix");
    const auto offset = big_endian(prefix.data(), 8),
               length = big_endian(prefix.data() + 8, 4);
    require(offset <= INT64_MAX && length >= 49 && length <= BUDGET,
            "invalid or oversized batch");
    std::vector<unsigned char> body(length);
    input.read(reinterpret_cast<char *>(body.data()), body.size());
    require(input.gcount() == std::streamsize(body.size()) && body[4] == 2,
            "truncated batch or unsupported magic");
    // Kafka's magic-2 CRC covers attributes through the complete record
    // section. Boost.CRC implements canonical CRC-32C/Castagnoli, including
    // reflections.
    boost::crc_optimal<32, 0x1EDC6F41, 0xFFFFFFFF, 0xFFFFFFFF, true, true> crc;
    crc.process_bytes(body.data() + 9, body.size() - 9);
    require(crc.checksum() == big_endian(body.data() + 5, 4),
            "Kafka CRC32C mismatch");
    const auto attributes = big_endian(body.data() + 9, 2),
               codec = attributes & 7;
    require(codec == 0 || codec == 3, "expected uncompressed or LZ4 records");
    const auto records = big_endian(body.data() + 45, 4);
    require(records <= INT32_MAX, "negative record count");
    const auto encoded = body.size() - 49;
    const auto decoded =
        codec == 3 ? decoded_size(body.data() + 49, encoded) : encoded;
    const std::string group = attributes & 32 ? "control" : "data";
    if (!groups.contains(group))
      groups[group] = {{"batches", 0},
                       {"records", 0},
                       {"compressed_bytes", 0},
                       {"uncompressed_bytes", 0},
                       {"batch_header_bytes", 0},
                       {"codecs", json::array()}};
    auto &result = groups[group];
    add(result, "batches", 1);
    add(result, "records", records);
    add(result, "compressed_bytes", encoded);
    add(result, "uncompressed_bytes", decoded);
    add(result, "batch_header_bytes", 61);
    auto &codecs = result["codecs"];
    if (std::find(codecs.begin(), codecs.end(), codec) == codecs.end())
      codecs.push_back(codec);
  }
  require(!input.bad(), "copied segment read failed");
  require(!groups.empty(), "empty log segment");
  return groups;
}
} // namespace
std::string_view compression_source_sha256() { return RETAINED_SOURCE_SHA256; }
json compression(const json &request) {
  const auto &paths = request.at("paths");
  require(paths.is_array() && !paths.empty() && paths.size() <= 1024,
          "select 1..1024 copied segment paths");
  json result = json::object();
  std::set<fs::path> selected;
  for (const auto &value : paths) {
    const auto path = value.get<std::string>();
    require(!path.empty() && path.find('\0') == std::string::npos,
            "empty or NUL-containing copied segment path");
    require(selected.insert(fs::absolute(path).lexically_normal()).second,
            "duplicate copied segment path");
    result[path] = inspect(path);
  }
  return result;
}
} // namespace retained
