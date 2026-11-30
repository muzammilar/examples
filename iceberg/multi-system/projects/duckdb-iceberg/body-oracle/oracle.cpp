#include "oracle.hpp"
#include <algorithm>
#include <array>
#include <cctype>
#include <charconv>
#include <cmath>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <map>
#include <openssl/evp.h>
#include <set>
#include <sstream>
#include <stdexcept>
#include <utility>

namespace maintenance {
using nlohmann::json;
namespace fs = std::filesystem;
std::string_view source_sha256() noexcept { return BODY_ORACLE_SOURCE_SHA256; }
namespace {
void require(bool valid, std::string_view message) {
  if (!valid)
    throw std::runtime_error(std::string(message));
}
std::uint64_t count(const json &value) {
  require(value.is_number_integer() &&
              (value.is_number_unsigned() || value.get<std::int64_t>() >= 0),
          "expected nonnegative integral evidence counter");
  return value.get<std::uint64_t>();
}
std::int64_t snapshot(const json &value) {
  const auto n = count(value);
  require(n > 0 && n <= INT64_MAX,
          "expected positive bounded snapshot identity");
  return static_cast<std::int64_t>(n);
}
std::string hash(const std::string &body) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> digest{};
  unsigned size = 0;
  require(EVP_Digest(body.data(), body.size(), digest.data(), &size,
                     EVP_sha256(), nullptr) == 1,
          "evidence digest failed");
  std::ostringstream text;
  text << std::hex << std::setfill('0');
  for (unsigned i = 0; i < size; ++i)
    text << std::setw(2) << unsigned(digest[i]);
  return text.str();
}
class Files {
  fs::path root;
  std::map<std::string, std::string> hashes;
  std::string bytes(const std::string &name) const {
    const auto path = root / name;
    for (auto p = path;; p = p.parent_path()) {
      require(!fs::is_symlink(fs::symlink_status(p)),
              "linked maintenance evidence");
      if (p == p.root_path())
        break;
    }
    require(fs::is_regular_file(path),
            "missing/non-regular maintenance evidence");
    std::ifstream input(path, std::ios::binary);
    require(bool(input), "cannot read maintenance evidence");
    std::string body;
    std::array<char, 65536> block{};
    while (input.read(block.data(), block.size()) || input.gcount()) {
      require(body.size() + static_cast<std::size_t>(input.gcount()) <=
                  32 * 1024 * 1024,
              "maintenance evidence exceeds 32 MiB");
      body.append(block.data(), static_cast<std::size_t>(input.gcount()));
    }
    require(input.eof() && !input.bad(), "maintenance evidence read failed");
    return body;
  }

public:
  explicit Files(const fs::path &path)
      : root(fs::absolute(path).lexically_normal()) {
    require(fs::is_directory(root), "missing maintenance evidence directory");
  }
  std::string read(const std::string &name) {
    const auto body = bytes(name);
    require(body.find('\0') == std::string::npos,
            "maintenance evidence contains a raw NUL byte");
    const auto [it, inserted] = hashes.emplace(name, hash(body));
    require(inserted || it->second == hash(body),
            "maintenance evidence changed during reduction");
    return body;
  }
  json get(const std::string &name) {
    return json::parse(read(name + ".json"));
  }
  json single(const std::string &name) {
    const auto values = get(name);
    require(values.is_array() && values.size() == 1 && values[0].is_object(),
            "expected one maintenance result row");
    return values[0];
  }
  void finish() const {
    for (const auto &[name, expected] : hashes)
      require(hash(bytes(name)) == expected,
              "maintenance evidence changed during reduction");
  }
};
void check_rows(const json &value, std::uint64_t rows) {
  require(rows > 0 && rows <= 10000000,
          "require positive bounded body row count");
  const auto tail = rows % 10000;
  const json expected{
      {"rows", rows},
      {"unique_ids", rows},
      {"first_id", 0},
      {"last_id", rows - 1},
      {"invalid_bodies", 0},
      {"amount_total_cents", rows / 10000 * 50005000 + tail * (tail + 1) / 2}};
  require(value.is_object(), "complete deterministic body oracle failed");
  bool matches = value.size() == expected.size();
  for (const auto &[key, number] : expected.items()) {
    if (!value.contains(key) || !value.at(key).is_number_integer() ||
        (!value.at(key).is_number_unsigned() &&
         value.at(key).get<std::int64_t>() < 0)) {
      matches = false;
      continue;
    }
    matches = (count(value.at(key)) == count(number)) && matches;
  }
  if (!matches)
    throw BodyMismatch("complete deterministic body oracle failed");
}
json live_files(const json &entries) {
  require(entries.is_array(), "expected manifest entry array");
  json live = json::array();
  std::set<std::string> paths;
  for (const auto &entry : entries) {
    const auto status = entry.at("status").get<std::string>();
    require(status == "ADDED" || status == "EXISTING" || status == "DELETED",
            "unknown manifest entry status");
    if (status == "DELETED")
      continue;
    auto format = entry.at("file_format").get<std::string>();
    std::transform(format.begin(), format.end(), format.begin(),
                   [](unsigned char c) { return std::tolower(c); });
    require(entry.at("content") == "DATA" &&
                entry.at("manifest_content") == "DATA" && format == "parquet" &&
                paths.insert(entry.at("file_path").get<std::string>()).second,
            "invalid or duplicated live-file metadata");
    live.push_back(entry);
  }
  require(!live.empty(), "invalid or duplicated live-file metadata");
  return live;
}

json rewrite_results(Files &files, const std::string &name) {
  std::istringstream stream(files.read(name));
  json rewrites = json::array();
  while (stream >> std::ws && stream.peek() != std::char_traits<char>::eof()) {
    json values;
    stream >> values;
    require(values.is_array(), "expected native CLI result array");
    for (const auto &value : values) {
      require(value.is_object(), "expected native CLI result row object");
      if (value.contains("rewritten_data_files_count"))
        rewrites.push_back(value);
    }
  }
  return rewrites;
}

bool replaced_files(const json &value, std::uint64_t removed,
                    std::uint64_t added) {
  return count(value.at("rewritten_data_files_count")) == removed &&
         count(value.at("added_data_files_count")) == added &&
         count(value.at("failed_data_files_count")) == 0 &&
         count(value.at("removed_delete_files_count")) == 0 &&
         count(value.at("rewritten_bytes_count")) > 0;
}

json verify(Files &files, std::uint64_t rows) {
  json states = json::object(), snapshots = json::object();
  std::set<std::string> tables;
  for (const std::string stage :
       {"before", "rolled-back", "committed", "noop", "negative-rolled-back"}) {
    check_rows(files.single(stage + "-rows"), rows);
    const auto metadata = files.single(stage + "-catalog").at("metadata");
    snapshots[stage] = snapshot(metadata.at("current-snapshot-id"));
    const auto table = metadata.at("table-uuid").get<std::string>();
    require(!table.empty(), "empty native table identity");
    tables.insert(table);
    states[stage] = metadata;
  }
  for (const std::string name : {"inside-transaction", "retained-snapshot"})
    check_rows(files.single(name + "-rows"), rows);
  require(snapshots["before"] == snapshots["rolled-back"] &&
              snapshots["committed"] != snapshots["before"] &&
              snapshots["noop"] == snapshots["committed"] &&
              snapshots["negative-rolled-back"] == snapshots["committed"] &&
              tables.size() == 1,
          "rollback, replace or no-op changed the wrong catalog identity");
  for (const auto &state : states)
    require(count(state.at("format-version")) == 2,
            "native maintenance fixture is not Iceberg v2");
  json storage = json::object();
  for (const std::string stage : {"before", "committed"}) {
    const auto live = live_files(files.get(stage + "-files"));
    const auto parquet = files.single(stage + "-parquet"),
               chunks = files.single(stage + "-compression");
    std::uint64_t total = 0;
    for (const auto &entry : live) {
      const auto n = count(entry.at("record_count"));
      require(n <= UINT64_MAX - total, "manifest row count overflow");
      total += n;
    }
    require(total == rows && count(parquet.at("rows")) == rows &&
                count(chunks.at("compressed_bytes")) > 0,
            "native Parquet rows/chunks differ from body oracle");
    storage[stage] = {
        {"files", live.size()},
        {"parquet", parquet},
        {"chunks", chunks},
        {"encoded_chunk_compression_ratio",
         static_cast<double>(count(chunks.at("uncompressed_bytes"))) /
             static_cast<double>(count(chunks.at("compressed_bytes")))}};
  }
  require(count(storage["committed"]["files"]) <
              count(storage["before"]["files"]),
          "native rewrite did not compact the small-file fixture");
  auto negative = files.single("negative-body-rows");
  require(count(negative.at("invalid_bodies")) == 1,
          "wrong-body negative control did not exercise the oracle");
  negative["invalid_bodies"] = 0;
  check_rows(negative, rows);
  const auto rewrites = rewrite_results(files, "cli-stdout.jsonstream");
  require(rewrites.size() == 3,
          "missing native rollback/commit/no-op rewrite results");
  for (unsigned i = 0; i < 2; ++i) {
    const auto &value = rewrites[i];
    require(replaced_files(value, count(storage["before"]["files"]),
                           count(storage["committed"]["files"])),
            "native rewrite counters differ from committed files");
  }
  for (const auto key : {"rewritten_data_files_count", "added_data_files_count",
                         "rewritten_bytes_count", "failed_data_files_count",
                         "removed_delete_files_count"})
    require(rewrites[2].contains(key),
            "incomplete native no-op rewrite counters");
  for (const auto &value : rewrites[2])
    require(count(value) == 0,
            "repeated maintenance unexpectedly rewrote files");
  require(files.single("native").at("engine") == "v2.0.1",
          "unexpected actual CLI engine");
  const auto extensions = files.get("extensions");
  require(extensions.is_array() && extensions.size() == 3,
          "loaded native extensions differ");
  const std::map<std::string, std::string> expected{{"avro", "4176191c96"},
                                                    {"httpfs", "f71cfdb4bf"},
                                                    {"iceberg", "f979b5b28a"}};
  std::set<std::string> seen;
  for (const auto &extension : extensions) {
    const auto name = extension.at("extension_name").get<std::string>();
    require(seen.insert(name).second && expected.contains(name) &&
                extension.at("extension_version") == expected.at(name) &&
                extension.at("loaded") == true,
            "loaded native extensions differ");
  }
  json latency = json::object();
  for (const std::string stage : {"rollback", "committed", "noop"}) {
    const auto duration =
        files.get(stage + "-profile").at("query").at("total_time");
    require(duration.is_number() && std::isfinite(duration.get<double>()) &&
                duration.get<double>() >= 0,
            "invalid native query profile latency");
    latency[stage] = duration;
  }
  return {{"snapshots", snapshots},
          {"storage", storage},
          {"rewrites", rewrites},
          {"query_latency_seconds", latency}};
}

void require_exit(Files &files, const std::string &name,
                  std::string_view expected) {
  const auto body = files.read(name + "-exit.txt");
  constexpr std::string_view whitespace = " \n\r\t\f\v";
  const auto start = body.find_first_not_of(whitespace);
  require(start != std::string::npos &&
              std::string_view(body).substr(
                  start, body.find_last_not_of(whitespace) - start + 1) ==
                  expected,
          "unexpected native CLI outcome: " + name);
}

void require_ack(const json &value, std::uint64_t first, std::uint64_t end,
                 std::string_view message) {
  require(value.size() == 2 && value.contains("first_id") &&
              value.contains("end_id") &&
              count(value.at("first_id")) == first &&
              count(value.at("end_id")) == end,
          message);
}

json verify_conflicts(Files &files, std::uint64_t rows, std::uint64_t seed,
                      std::uint64_t append) {
  require(rows <= 10000000 && append > 0 && append < rows &&
              seed == rows - append && seed % append == 0,
          "unexpected conflict fixture size");
  for (const std::string name :
       {"seed", "append", "observer", "after", "replan", "rewrite"})
    require_exit(files, name, name == "rewrite" ? "1" : "0");
  const auto error = files.read("rewrite-stderr.log");
  auto lower_error = error;
  std::transform(error.begin(), error.end(), lower_error.begin(),
                 [](unsigned char c) { return std::tolower(c); });
  require(error.find("409") != error.npos &&
              lower_error.find("conflict") != lower_error.npos,
          "stale rewrite did not report the expected catalog conflict");
  json counts = json::object();
  for (const std::string name : {"rewrite", "replan"}) {
    const auto values = rewrite_results(files, name + "-stdout.log");
    const auto expected_files = seed / append + (name == "replan");
    require(values.size() == 1 && replaced_files(values[0], expected_files, 1),
            "native rewrite did not stage the expected file replacement");
    counts[name] = values[0];
  }
  json states = json::object(), ids = json::object();
  std::set<std::string> tables;
  for (const std::string phase : {"before", "staged", "appended", "observer",
                                  "after-conflict", "replanned"}) {
    check_rows(files.single(phase + "-rows"),
               phase == "before" || phase == "staged" ? seed : rows);
    auto state = files.single(phase + "-catalog");
    const auto &metadata = state.at("metadata");
    ids[phase] = snapshot(metadata.at("current-snapshot-id"));
    const auto table = metadata.at("table-uuid").get<std::string>();
    require(!table.empty() && count(metadata.at("format-version")) == 2,
            "conflict fixture lacks a native v2 table identity");
    tables.insert(table);
    states[phase] = std::move(state);
  }
  const auto appended = states.at("appended").dump();
  require(appended == states.at("observer").dump() &&
              appended == states.at("after-conflict").dump(),
          "stale rewrite changed the append's published state");
  const auto expected = "branch \"main\" has changed: expected id " +
                        std::to_string(snapshot(ids.at("before"))) +
                        ", found " +
                        std::to_string(snapshot(ids.at("appended")));
  const auto match = error.find(expected);
  require(match != error.npos && (match + expected.size() == error.size() ||
                                  std::isspace(static_cast<unsigned char>(
                                      error[match + expected.size()]))),
          "conflict did not identify the actual competing snapshots");
  for (std::uint64_t first = 0; first < seed; first += append)
    require_ack(files.single("ack-" + std::to_string(first)), first,
                first + append,
                "missing or changed acknowledged seed interval");
  require_ack(files.single("ack-append"), seed, rows,
              "missing or changed acknowledged append interval");
  require(
      ids.at("staged") == ids.at("before") &&
          ids.at("before") != ids.at("appended") &&
          ids.at("before") != ids.at("replanned") &&
          ids.at("appended") != ids.at("replanned"),
      "append and replanned rewrite must publish new snapshots after staging");
  require(tables.size() == 1, "conflict test changed table identity");
  return {{"seed_rows", seed},
          {"acknowledged_append_rows", append},
          {"rows_verified", rows},
          {"snapshots", ids},
          {"native_rewrite_counts", counts},
          {"stale_rewrite_rejected", true},
          {"append_preserved", true},
          {"replanned_rewrite_passed", true},
          {"production_qualified", false}};
}

json verify_rejections(Files &files, std::uint64_t rows) {
  require(rows == 10, "rejection fixture must remain explicitly ten rows");
  constexpr std::string_view pending =
      "has uncommitted changes in this transaction; commit them first";
  const std::array<std::pair<std::string, std::string_view>, 5> probes{{
      {"seed", ""},
      {"pending-write", pending},
      {"pending-schema", pending},
      {"v3", "iceberg_rewrite_data_files does not yet support V3 tables"},
      {"verify", ""},
  }};
  constexpr std::string_view not_implemented = "Not implemented Error:";
  json rejected = json::array();
  for (const auto &[name, message] : probes) {
    require_exit(files, name, message.empty() ? "0" : "1");
    const auto stderr = files.read(name + "-stderr.log");
    if (message.empty())
      continue;
    const auto prefix = stderr.find(not_implemented);
    require(prefix != stderr.npos &&
                stderr.find(not_implemented, prefix + not_implemented.size()) ==
                    stderr.npos,
            "wrong native rejection: " + name);
    const auto diagnostic = std::string_view(stderr).substr(prefix);
    const auto line = diagnostic.substr(0, diagnostic.find('\n'));
    require(line.find(message) != line.npos, "wrong native rejection: " + name);
    rejected.push_back(name);
  }
  for (const std::string phase : {"before", "after"})
    check_rows(files.single(phase + "-rows"), rows);
  for (const std::string prefix : {"", "v3-"}) {
    const auto before = files.single(prefix + "before-catalog");
    require(before.dump() == files.single(prefix + "after-catalog").dump(),
            "rejected maintenance changed committed metadata");
    require(count(before.at("metadata").at("format-version")) ==
                (prefix.empty() ? 2 : 3),
            "rejection fixture did not use the declared native table format");
  }
  const auto schema = files.get("after-schema");
  const json expected = {
      {{"column_name", "event_id"}, {"data_type", "BIGINT"}},
      {{"column_name", "customer_id"}, {"data_type", "INTEGER"}},
      {{"column_name", "amount_cents"}, {"data_type", "BIGINT"}},
      {{"column_name", "payload_sha256"}, {"data_type", "VARCHAR"}}};
  require(schema == expected,
          "pending schema change escaped its failed transaction");
  const auto v3 = files.single("v3-after-rows");
  require(v3.size() == 1 && count(v3.at("rows")) == 0,
          "v3 rejection changed the empty table");
  return {{"expected_rejections", rejected},
          {"rows_verified", rows},
          {"metadata_unchanged", true},
          {"pending_data_and_schema_rolled_back", true},
          {"production_qualified", false}};
}

std::uint64_t summary_count(const json &value) {
  if (!value.is_string())
    return count(value);
  const auto &text = value.get_ref<const std::string &>();
  std::uint64_t result = 0;
  const auto end = text.data() + text.size();
  const auto parsed = std::from_chars(text.data(), end, result);
  require(parsed.ec == std::errc{} && parsed.ptr == end,
          "invalid native catalog file count");
  return result;
}

json verify_authority(Files &files, std::int64_t committed,
                      std::uint64_t added) {
  const auto response = files.get("authoritative-catalog");
  const auto &metadata = response.at("metadata");
  const auto before = files.single("before-catalog");
  const auto table = metadata.at("table-uuid").get<std::string>();
  require(count(metadata.at("format-version")) == 2 && !table.empty() &&
              metadata.at("table-uuid") ==
                  before.at("metadata").at("table-uuid") &&
              snapshot(metadata.at("current-snapshot-id")) == committed,
          "published catalog differs from the native rewrite proof");
  const auto &snapshots = metadata.at("snapshots");
  require(snapshots.is_array(), "expected native catalog snapshot array");
  const json *summary = nullptr;
  for (const auto &entry : snapshots) {
    if (snapshot(entry.at("snapshot-id")) != committed)
      continue;
    require(!summary, "authoritative catalog has duplicate current snapshots");
    summary = &entry.at("summary");
  }
  require(summary && summary->at("operation") == "replace" &&
              summary_count(summary->at("total-data-files")) == added,
          "native catalog did not publish the expected file replacement");
  const auto location = response.at("metadata-location").get<std::string>();
  require(!location.empty(),
          "authoritative catalog metadata location is empty");
  return {{"table_uuid", table},
          {"snapshot_id", committed},
          {"metadata_location", location}};
}
} // namespace
json evaluate(const json &request) {
  const auto mode = request.at("mode").get<std::string>();
  if (mode == "check-rows") {
    check_rows(request.at("value"), count(request.at("rows")));
    return nullptr;
  }
  if (mode == "live-files")
    return live_files(request.at("entries"));
  require(mode == "verify" || mode == "verify-conflicts" ||
              mode == "verify-rejections" || mode == "verify-authority",
          "unknown body oracle mode");
  Files files(request.at("root").get<std::string>());
  json result;
  if (mode == "verify")
    result = verify(files, count(request.at("rows")));
  else if (mode == "verify-conflicts")
    result = verify_conflicts(files, count(request.at("rows")),
                              count(request.at("seed_rows")),
                              count(request.at("append_rows")));
  else if (mode == "verify-rejections")
    result = verify_rejections(files, count(request.at("rows")));
  else
    result = verify_authority(files, snapshot(request.at("snapshot")),
                              count(request.at("files")));
  files.finish();
  return result;
}
} // namespace maintenance
