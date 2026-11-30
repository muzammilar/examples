#include "report.hpp"

#include "evidence.hpp"
#include <bit>
#include <charconv>
#include <limits>
#include <map>
#include <optional>
#include <regex>
#include <set>
#include <vector>

namespace journal_report {
namespace {
using namespace evidence;
using Row = std::array<std::uint64_t, 6>;

struct Request {
  Row row;
  bool acknowledged = false;
  bool matched = false;
};
using Requests = std::map<std::uint64_t, Request>;

constexpr std::uint64_t header_size = 16;
constexpr auto max_payload = 256ULL * 1024 * 1024;
constexpr std::size_t max_insert = 256;
constexpr std::size_t max_line = 128 * 1024;
constexpr std::size_t max_records = 2'000'000;

std::uint64_t little(const char *bytes, unsigned count) {
  std::uint64_t number{};
  for (unsigned i = 0; i < count; ++i)
    number |= static_cast<std::uint64_t>(static_cast<unsigned char>(bytes[i]))
              << (8 * i);
  return number;
}

std::uint64_t decimal(std::string_view text) {
  std::uint64_t number{};
  const auto end = text.data() + text.size();
  const auto parsed = std::from_chars(text.data(), end, number);
  require(parsed.ec == std::errc{} && parsed.ptr == end,
          "expected exact journal counter");
  return number;
}

Requests requests(const fs::path &history) {
  Evidence evidence(history.parent_path());
  const auto expected = evidence.sha(history);
  std::ifstream input(evidence.owned(history), std::ios::binary);
  require(bool(input), "cannot open external ACK history");
  Requests intents;
  Sha256 checksum;
  std::array<char, max_line> line{};
  while (input.getline(line.data(), line.size()) || input.gcount()) {
    require(!input.fail() && !input.eof(),
            "incomplete or oversized history record");
    const std::string_view bytes(line.data(), input.gcount() - 1);
    require(bytes.find('\0') == bytes.npos, "NUL in external ACK history");
    checksum.update(bytes);
    checksum.update("\n");
    std::vector<std::set<std::string>> keys;
    const auto event = json::parse(
        bytes, [&](int depth, json::parse_event_t phase, json &value) {
          require(depth <= 32, "external ACK history exceeds nesting limit");
          if (phase == json::parse_event_t::object_start)
            keys.emplace_back();
          else if (phase == json::parse_event_t::object_end)
            keys.pop_back();
          else if (phase == json::parse_event_t::key)
            require(keys.back().insert(value.get<std::string>()).second,
                    "duplicate key in external ACK history");
          return true;
        });
    const auto &kind = event.at("kind").get_ref<const std::string &>();
    if (kind == "intent") {
      const auto id = integer(event.at("id"));
      const auto &body = event.at("row");
      require(body.is_array() && body.size() == Row{}.size() &&
                  intents.size() < max_records,
              "unexpected external intent row");
      Row row{};
      std::transform(body.begin(), body.end(), row.begin(), integer);
      require(row.front() == id && intents.emplace(id, Request{row}).second,
              "duplicate or misbound external intent");
    } else if (kind == "write" && event.at("status") == "ok") {
      const auto id = integer(event.at("id"));
      const auto request = intents.find(id);
      require(request != intents.end() && !request->second.acknowledged,
              "duplicate or unbound external ACK");
      request->second.acknowledged = true;
    }
  }
  require(input.eof() && !input.bad(), "external ACK history read failed");
  require(checksum.finish() == expected,
          "external ACK history changed while reading");
  evidence.finish();
  return intents;
}

struct Candidate {
  std::uint64_t offset;
  std::uint64_t end;
  std::size_t index;
  Row row;
  std::uint64_t digit_offset;
  unsigned char digit;
};

std::optional<Candidate> insert(std::string_view bytes, Requests &history,
                                std::uint64_t offset, std::size_t index) {
  constexpr std::size_t body_prefix = 10;
  if (bytes.size() < body_prefix ||
      !bytes.starts_with(std::string_view("\xf3\0", 2)) ||
      little(bytes.data() + 2, 8) != bytes.size() - body_prefix)
    return std::nullopt;
  const auto literal = bytes.substr(body_prefix);
  static const std::regex pattern(
      R"(\(insert 'trades \(list \[([0-9]+)\] \[([0-9]+)\] \[([0-9]+)\] \[([0-9]+)\] \[([0-9]+)\] \[([0-9]+)\]\)\))");
  std::match_results<std::string_view::const_iterator> fields;
  if (!std::regex_match(literal.begin(), literal.end(), fields, pattern))
    return std::nullopt;
  Row row{};
  for (std::size_t i = 0; i < row.size(); ++i) {
    row[i] =
        decimal(std::string_view(fields[i + 1].first, fields[i + 1].second));
    require(row[i] <= std::numeric_limits<std::int64_t>::max(),
            "trade value exceeds I64");
  }
  const auto witness = history.find(row.front());
  if (witness == history.end() || !witness->second.acknowledged ||
      witness->second.row != row)
    return std::nullopt;
  require(!witness->second.matched,
          "duplicate acknowledged trade in active journal");
  witness->second.matched = true;
  const auto digit = body_prefix + fields.position(6) + fields.length(6) - 1;
  const auto payload_offset = offset + header_size;
  return Candidate{offset,
                   payload_offset + bytes.size(),
                   index,
                   row,
                   payload_offset + digit,
                   static_cast<unsigned char>(bytes[digit])};
}

json edit(std::uint64_t offset, unsigned before, unsigned after) {
  require(before != after, "planned edit does not change a byte");
  return {{"offset", offset}, {"old_byte", before}, {"new_byte", after}};
}
} // namespace

std::string_view fault_source_sha256() { return JOURNAL_SOURCE_SHA256; }

json fault_plan(std::istream &input, const fs::path &history) {
  auto witness = requests(history);
  std::array<char, header_size> header{};
  require(bool(input.read(header.data(), header.size())) &&
              std::string_view(header.data(), 8) ==
                  std::string_view("RAYJLG1\0", 8),
          "expected pinned generation preamble");

  std::vector<Candidate> candidates;
  std::array<char, max_insert> payload{};
  std::uint64_t offset = header_size;
  std::size_t index = 0;
  while (input.read(header.data(), header.size()) || input.gcount()) {
    require(input.gcount() == static_cast<std::streamsize>(header.size()),
            "incomplete frame header");
    const auto size = little(header.data() + 8, 8);
    require(little(header.data(), 4) == 0xcefadefa && header[4] == 3 &&
                header[6] == 0 && size && size <= max_payload &&
                index < max_records,
            "unsupported pinned frame");
    if (header[5] == 0 && header[7] == 1 && size <= payload.size()) {
      require(
          bool(input.read(payload.data(), static_cast<std::streamsize>(size))),
          "incomplete frame payload");
      if (auto found = insert({payload.data(), static_cast<std::size_t>(size)},
                              witness, offset, index))
        candidates.push_back(*found);
    } else {
      input.ignore(static_cast<std::streamsize>(size));
      require(input.gcount() == static_cast<std::streamsize>(size),
              "incomplete frame payload");
    }
    offset += header_size + size;
    ++index;
  }
  require(input.eof() && !input.bad(), "journal read failed");
  require(candidates.size() >= 3,
          "need at least three acknowledged active-log inserts");
  const auto middle = candidates.size() / 2;
  const auto &selected = candidates[middle];
  require(selected.index != 0 && selected.index + 1 < index,
          "fault must be interior, with frames on both sides");

  std::vector<std::uint64_t> suffix;
  suffix.reserve(candidates.size() - middle);
  for (auto i = middle; i < candidates.size(); ++i)
    suffix.push_back(candidates[i].row.front());
  std::sort(suffix.begin(), suffix.end());
  auto invalid = edit(selected.offset + header_size, 0xf3, 127);
  invalid["bits_changed"] = std::popcount(0xf3U ^ 127U);
  const auto changed = static_cast<unsigned>(selected.digit ^ 1);
  auto literal = edit(selected.digit_offset, selected.digit, changed);
  literal["bits_changed"] = 1;
  auto wrong_row = selected.row;
  if (changed > selected.digit)
    ++wrong_row.back();
  else
    --wrong_row.back();
  literal["expected_mutated_row"] = wrong_row;
  return {
      {"selected",
       {{"offset", selected.offset},
        {"payload_offset", selected.offset + header_size},
        {"end", selected.end},
        {"flags", 0},
        {"message", 1},
        {"index", selected.index},
        {"row", selected.row},
        {"price_digit_offset", selected.digit_offset},
        {"total_frames", index},
        {"acknowledged_insert_frames", candidates.size()}}},
      {"suffix_acknowledged_ids", suffix},
      {"edits",
       {{"invalid-type", invalid},
        {"valid-literal", literal},
        {"magic", edit(selected.offset, 0xfa, 0xfb)},
        {"version", edit(selected.offset + 4, 3, 7)}}},
  };
}

json known_tail(const fs::path &path, std::string_view bytes,
                std::string_view expected) {
  Evidence evidence(path.parent_path());
  std::ifstream input(evidence.owned(path), std::ios::binary);
  require(bool(input), "cannot open damaged journal");
  auto remaining = decimal(bytes);
  Sha256 prefix;
  std::array<char, 65536> block{};
  while (remaining != 0) {
    const auto size = std::min<std::uint64_t>(block.size(), remaining);
    require(bool(input.read(block.data(), static_cast<std::streamsize>(size))),
            "known prefix is incomplete");
    prefix.update({block.data(), static_cast<std::size_t>(size)});
    remaining -= size;
  }
  require(bool(input.read(block.data(), 3)) &&
              std::string_view(block.data(), 3) == "\x01\x02\x03" &&
              input.peek() == std::ifstream::traits_type::eof() &&
              input.eof() && !input.bad() && prefix.finish() == expected,
          "unknown trailer or altered prefix; do not truncate");
  return true;
}
} // namespace journal_report
