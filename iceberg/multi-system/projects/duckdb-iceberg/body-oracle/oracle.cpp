#include "oracle.hpp"
#include <algorithm>
#include <array>
#include <cctype>
#include <cmath>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <map>
#include <openssl/evp.h>
#include <set>
#include <sstream>
#include <stdexcept>

namespace maintenance {
using nlohmann::json;
namespace fs = std::filesystem;
std::string_view source_sha256() noexcept { return BODY_ORACLE_SOURCE_SHA256; }
namespace {
void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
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
json verify(const fs::path &root, std::uint64_t rows) {
  Files files(root);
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
  std::istringstream stream(files.read("cli-stdout.jsonstream"));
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
  require(rewrites.size() == 3,
          "missing native rollback/commit/no-op rewrite results");
  for (unsigned i = 0; i < 2; ++i) {
    const auto &value = rewrites[i];
    require(count(value.at("rewritten_data_files_count")) ==
                    count(storage["before"]["files"]) &&
                count(value.at("added_data_files_count")) ==
                    count(storage["committed"]["files"]) &&
                count(value.at("failed_data_files_count")) == 0 &&
                count(value.at("removed_delete_files_count")) == 0 &&
                count(value.at("rewritten_bytes_count")) > 0,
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
  files.finish();
  return {{"snapshots", snapshots},
          {"storage", storage},
          {"rewrites", rewrites},
          {"query_latency_seconds", latency}};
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
  if (mode == "verify")
    return verify(request.at("root").get<std::string>(),
                  count(request.at("rows")));
  throw std::runtime_error("unknown body oracle mode");
}
} // namespace maintenance
