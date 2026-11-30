#include "witness.hpp"

#include <algorithm>
#include <array>
#include <charconv>
#include <cstdint>
#include <fstream>
#include <limits>
#include <map>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace witness {
std::string_view source_sha256() { return WITNESS_SOURCE_SHA256; }

namespace {
namespace fs = std::filesystem;

[[noreturn]] void reject(const char *message) {
  throw std::runtime_error(message);
}

const Json &array(const Json &value) {
  if (!value.is_array())
    reject("expected a witness array");
  return value;
}

std::int64_t integer(const Json &value) {
  if (value.is_number_unsigned()) {
    const auto n = value.get<std::uint64_t>();
    if (n <= std::uint64_t{std::numeric_limits<std::int64_t>::max()})
      return static_cast<std::int64_t>(n);
  } else if (value.is_number_integer()) {
    return value.get<std::int64_t>();
  }
  reject("expected an exact witness integer");
}

// ClickHouse JSONEachRow may quote 64-bit output fields.
std::int64_t row_integer(const Json &value) {
  if (!value.is_string())
    return integer(value);
  const auto &raw = value.get_ref<const std::string &>();
  std::int64_t number{};
  const auto end = raw.data() + raw.size();
  const auto parsed = std::from_chars(raw.data(), end, number);
  if (parsed.ec != std::errc{} || parsed.ptr != end)
    reject("invalid native batch counter");
  return number;
}

std::int64_t subtract(std::int64_t time, std::int64_t offset) {
  if ((offset > 0 &&
       time < std::numeric_limits<std::int64_t>::min() + offset) ||
      (offset < 0 && time > std::numeric_limits<std::int64_t>::max() + offset))
    reject("clock bracket exceeds timestamp range");
  return time - offset;
}

Json required_json(const fs::path &path) {
  if (!fs::is_regular_file(fs::symlink_status(path)))
    throw std::runtime_error("missing or non-regular witness input: " +
                             path.string());
  std::ifstream stream(path, std::ios::binary);
  return read_json(stream);
}

bool has_entry(const fs::path &path) {
  return fs::exists(fs::symlink_status(path));
}

std::string sequence_suffix(std::int64_t sequence) {
  if (sequence < 0 || sequence > 999999)
    reject("invalid cold operation sequence");
  const auto text = std::to_string(sequence);
  return std::string(6 - text.size(), '0') + text;
}

bool same_operation(const Json &left, const Json &right) {
  for (const auto *key : {"sequence", "first", "end", "started_ns"}) {
    if (integer(left.at(key)) != integer(right.at(key)))
      return false;
  }
  for (const auto *key : {"role", "phase", "sql_sha256"}) {
    if (left.at(key).get_ref<const std::string &>() !=
        right.at(key).get_ref<const std::string &>())
      return false;
  }
  return integer(right.at("sequence")) >= 0 &&
         integer(right.at("first")) >= 0 &&
         integer(right.at("end")) >= integer(right.at("first")) &&
         integer(right.at("started_ns")) > 0;
}

void verify_read(const Json &value, std::int64_t seed, std::int64_t limit) {
  const auto minimum = integer(value.at("minimum_acked_rows_at_start"));
  const auto &body = value.at("body");
  const auto rows = integer(body.at("rows"));
  if (minimum < seed || rows < minimum || rows > seed + limit ||
      rows != integer(body.at("unique_ids")) ||
      integer(body.at("invalid_bodies")) != 0 ||
      integer(body.at("partial_batches")) != 0 ||
      integer(body.at("acknowledged_rows")) != minimum)
    reject("cold reader observed missing, wrong, duplicate or partial data");
}

struct Batch {
  std::int64_t rows;
  std::int64_t unique;
  std::int64_t first;
  std::int64_t last;
  std::int64_t invalid;
};

Json parse(std::string_view bytes) {
  if (bytes.find('\0') != std::string_view::npos)
    reject("NUL byte in scanner witness JSON");
  std::vector<std::set<std::string>> keys;
  const auto unique_keys = [&keys](int depth, Json::parse_event_t event,
                                   Json &token) {
    if (depth > 64)
      reject("scanner witness JSON exceeds 64 nested levels");
    if (event == Json::parse_event_t::object_start)
      keys.emplace_back();
    else if (event == Json::parse_event_t::object_end)
      keys.pop_back();
    else if (event == Json::parse_event_t::key &&
             !keys.back().insert(token.get<std::string>()).second)
      reject("duplicate key in scanner witness JSON");
    return true;
  };
  return Json::parse(bytes, unique_keys);
}

} // namespace

Json read_json(std::istream &stream) {
  constexpr std::size_t limit = 32 * 1024 * 1024;
  std::string bytes;
  std::array<char, 8192> chunk{};
  while (stream.read(chunk.data(), chunk.size()) || stream.gcount() > 0) {
    bytes.append(chunk.data(), static_cast<std::size_t>(stream.gcount()));
    if (bytes.size() > limit)
      reject("scanner witness JSON exceeds 32 MiB");
  }
  if (!stream.eof() || stream.bad())
    reject("could not read scanner witness JSON");
  return parse(bytes);
}

Json reconcile(const Json &request) {
  constexpr std::size_t max_batch_count = 10000;
  const auto size = integer(request.at("batch_size"));
  if (size <= 0)
    reject("native batch size must be positive");
  std::map<std::int64_t, Batch> observed;
  const auto add_group = [&](const Json &row) {
    if (observed.size() == max_batch_count)
      reject("native batch witness exceeds 10000 groups");
    const auto index = row_integer(row.at("batch"));
    const auto inserted = observed.emplace(
        index,
        Batch{row_integer(row.at("rows")), row_integer(row.at("unique_ids")),
              row_integer(row.at("first_id")), row_integer(row.at("last_id")),
              row_integer(row.at("invalid_bodies"))});
    if (!inserted.second)
      reject("duplicate native batch summaries");
  };
  if (request.contains("groups_jsonl")) {
    std::istringstream rows(request.at("groups_jsonl").get<std::string>());
    for (std::string line; std::getline(rows, line);)
      add_group(parse(line));
  } else {
    for (const auto &row : array(request.at("groups")))
      add_group(row);
  }

  std::set<std::int64_t> allowed;
  std::int64_t acknowledged = 0;
  std::int64_t ambiguous = 0;
  for (const auto &intent : array(request.at("intents"))) {
    const auto first = integer(intent.at("first"));
    const auto end = integer(intent.at("end"));
    const auto status = intent.at("status").get<std::string>();
    if (first < 0 || end <= first || first % size || end % size)
      reject("invalid native batch intent range");
    if (static_cast<std::uint64_t>((end - first) / size) >
        max_batch_count - allowed.size())
      reject("native batch witness exceeds 10000 groups");
    if (status != "ok" && status != "ambiguous")
      reject("unexpected native batch intent status");
    for (auto id = first; id < end; id += size) {
      if (!allowed.insert(id / size).second)
        reject("overlapping native batch intents");
      const auto found = observed.find(id / size);
      std::int64_t count = 0;
      if (found != observed.end()) {
        const auto &[rows, unique, low, high, invalid] = found->second;
        if (invalid || rows <= 0 || rows != unique || low < id || high < low ||
            high >= id + size || rows - 1 > high - low)
          reject("corrupt, duplicate or misplaced native bodies");
        count = rows;
      }
      auto &total = status == "ok" ? acknowledged : ambiguous;
      if (status == "ok" && count != size)
        reject("acknowledged batch missing after restart");
      if (count > std::numeric_limits<std::int64_t>::max() - total)
        reject("native witness row count exceeds integer range");
      total += count;
    }
  }
  for (const auto &[index, _] : observed)
    if (!allowed.contains(index))
      reject("rows outside the external intent witness");
  return {{"acknowledged_rows_verified", acknowledged},
          {"acknowledged_missing_rows", 0},
          {"wrong_or_duplicate_rows", 0},
          {"unacknowledged_applied_rows", ambiguous}};
}

Json overlap(const Json &request) {
  const auto &clocks = array(request.at("clocks"));
  if (clocks.empty())
    reject("missing clock brackets");
  auto low = std::numeric_limits<std::int64_t>::max();
  auto high = std::numeric_limits<std::int64_t>::min();
  for (const auto &clock : clocks) {
    const auto from = integer(clock.at("offset_low"));
    const auto to = integer(clock.at("offset_high"));
    if (from > to)
      reject("inverted clock bracket");
    low = std::min(low, from);
    high = std::max(high, to);
  }
  const auto &native = request.at("native");
  const auto start = subtract(integer(native.at("rewrite_started_ns")), low);
  const auto end = subtract(integer(native.at("rewrite_ended_ns")), high);
  auto matches = Json::array();
  for (const auto &event : array(request.at("events"))) {
    if (event.at("status") != "ok")
      continue;
    const auto invoked = integer(event.at("started_ns"));
    const auto returned = integer(event.at("ended_ns"));
    if (returned < invoked)
      reject("inverted cold operation time");
    if (invoked >= start && returned <= end)
      matches.push_back(event);
  }
  return Json::array({start, end, matches});
}

Json rates(const Json &history) {
  Json report = Json::object();
  for (const auto *role : {"writer", "reader", "archive", "cold-reader"}) {
    std::size_t attempted = 0;
    std::size_t ok = 0;
    for (const auto &event : array(history)) {
      if (event.at("role") == role) {
        ++attempted;
        ok += event.at("status") == "ok";
      }
    }
    report[role] = {{"attempted", attempted},
                    {"ok", ok},
                    {"failed_or_ambiguous", attempted - ok},
                    {"success_rate",
                     attempted ? static_cast<double>(ok) / attempted : 0.0}};
  }
  return report;
}

Json journals(const fs::path &root, const Json &request) {
  if (fs::canonical(root) != root || !fs::is_directory(root))
    reject("cold journal root must be a canonical directory");
  const auto error_path = root / "cold-actor-errors.json";
  const auto have_errors = has_entry(error_path);
  if (have_errors && !array(required_json(error_path)).empty())
    reject("late cold actor failure recorded");

  const auto config = required_json(root / "concurrent-input.json");
  const auto histories = required_json(root / "cold-history.json");
  const auto seed = integer(config.at("seed_rows"));
  const auto limit = integer(request.at("append_limit"));
  const auto size = integer(request.at("batch_size"));
  if (size <= 0 || limit < size || seed <= 0 ||
      seed > std::numeric_limits<std::int64_t>::max() - limit)
    reject("invalid cold journal limits");
  if (array(histories).size() >= static_cast<std::size_t>(limit / size))
    reject("cold writer input exhausted before finalization");

  std::map<std::int64_t, Json> archive;
  for (const std::string role : {"archive", "cold-reader"}) {
    std::set<std::string> intents, results;
    for (const auto &entry : fs::directory_iterator(root)) {
      const auto name = entry.path().filename().string();
      if (!name.starts_with(role + "-"))
        continue;
      if (name.ends_with("-intent.json"))
        intents.insert(name.substr(
            0, name.size() - std::string_view("-intent.json").size()));
      if (name.ends_with("-result.json"))
        results.insert(name.substr(
            0, name.size() - std::string_view("-result.json").size()));
    }
    if (intents.empty() || intents != results)
      reject("incomplete cold operation journal");
    for (const auto &stem : results) {
      const auto intent = required_json(root / (stem + "-intent.json"));
      auto result = required_json(root / (stem + "-result.json"));
      const auto sequence = integer(result.at("sequence"));
      const auto suffix = sequence_suffix(sequence);
      if (stem != role + "-" + suffix || result.at("role") != role)
        reject("cold operation journal identity differs");
      if (!same_operation(intent, result))
        reject("cold operation result differs from its intent");
      if (result.at("native_client_fenced") != true)
        reject("cold client fencing not proved");
      const auto &status = result.at("status");
      if (status != "ok" &&
          status != (role == "archive" ? "ambiguous" : "fail"))
        reject("unknown cold operation status");
      if (role == "cold-reader" && status == "ok") {
        const auto path = root / ("cold-read-" + suffix + "-proof.json");
        if (!has_entry(path))
          reject("successful cold read has no body proof");
        verify_read(required_json(path), seed, limit);
      }
      if (role == "archive")
        archive.emplace(sequence, std::move(result));
    }
  }

  std::set<std::int64_t> sequences;
  for (const auto &history : histories) {
    const auto sequence = integer(history.at("sequence"));
    const auto recorded = archive.find(sequence);
    if (!sequences.insert(sequence).second || recorded == archive.end() ||
        !same_operation(history, recorded->second) ||
        history != recorded->second)
      reject("cold witness history differs from durable results");
  }
  if (sequences.size() != archive.size())
    reject("cold witness history differs from durable results");
  return {{"cold_operations_complete", true},
          {"successful_cold_reads_have_body_proofs", true},
          {"actor_error_report_available", have_errors}};
}
} // namespace witness
