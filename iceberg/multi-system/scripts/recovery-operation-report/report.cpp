#include "report.hpp"

#include <algorithm>
#include <array>
#include <cmath>
#include <compare>
#include <cstdint>
#include <fstream>
#include <iomanip>
#include <iterator>
#include <limits>
#include <map>
#include <nlohmann/json.hpp>
#include <numeric>
#include <openssl/evp.h>
#include <optional>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace recovery {
namespace {

namespace fs = std::filesystem;
using nlohmann::json;
using Count = std::uint64_t;
using Counts = std::map<std::string, Count>;
constexpr double nanoseconds_per_second = 1e9;
constexpr double nanoseconds_per_millisecond = 1e6;

bool has_type(const fs::path &path, fs::file_type type) {
  const auto actual = fs::symlink_status(path).type();
  if (actual == fs::file_type::not_found)
    return false;
  if (actual != type)
    throw std::runtime_error("Unexpected evidence type: " + path.string());
  return true;
}

std::ifstream open_file(const fs::path &path) {
  if (!has_type(path, fs::file_type::regular))
    throw std::runtime_error("Missing evidence: " + path.string());
  std::ifstream stream(path, std::ios::binary);
  if (!stream)
    throw std::runtime_error("Cannot read evidence: " + path.string());
  return stream;
}

template <typename Consume>
std::string_view read_records(const fs::path &path, Consume consume) {
  if (!has_type(path, fs::file_type::regular))
    return "missing";
  auto stream = open_file(path);
  for (std::string line; std::getline(stream, line);) {
    // A writer can stop partway through its last record, including its final
    // LF.
    if (stream.eof())
      return "incomplete_final_line";
    consume(json::parse(line));
  }
  if (!stream.eof() || stream.bad())
    throw std::runtime_error("Cannot read complete journal: " + path.string());
  return "complete";
}

Count count(const json &value) {
  if (value.is_number_unsigned())
    return value.get<Count>();
  if (value.is_number_integer() && value.get<std::int64_t>() >= 0)
    return static_cast<Count>(value.get<std::int64_t>());
  throw std::runtime_error(
      "Expected a nonnegative integer in recovery evidence");
}

std::int64_t snapshot_id(const json &snapshot) {
  const auto id = count(snapshot.at("snapshot_id"));
  if (id == 0 || id > static_cast<Count>(INT64_MAX))
    throw std::runtime_error("Expected positive bounded integral snapshot ID");
  return static_cast<std::int64_t>(id);
}

void add(Count &total, Count amount = 1) {
  if (amount > std::numeric_limits<Count>::max() - total)
    throw std::runtime_error("Recovery count overflow");
  total += amount;
}

json latency(std::vector<Count> &samples) {
  std::ranges::sort(samples);
  const auto rank = [&samples](double quantile) {
    return samples[static_cast<std::size_t>(std::ceil(
                       quantile * static_cast<double>(samples.size()))) -
                   1] /
           nanoseconds_per_millisecond;
  };
  const auto mean = std::accumulate(samples.begin(), samples.end(), 0.0L) /
                    static_cast<long double>(samples.size());
  return {{"samples", samples.size()},
          {"mean_ms", static_cast<double>(mean) / nanoseconds_per_millisecond},
          {"min_ms", samples.front() / nanoseconds_per_millisecond},
          {"max_ms", samples.back() / nanoseconds_per_millisecond},
          {"p50_ms", rank(0.50)},
          {"p95_ms", rank(0.95)},
          {"p99_ms", rank(0.99)},
          {"p999_ms", rank(0.999)},
          {"method", "nearest rank over recorded request durations; small "
                     "samples do not establish tail behavior"}};
}

std::string sha256(std::string_view bytes) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> digest{};
  unsigned int length = 0;
  if (!EVP_Digest(bytes.data(), bytes.size(), digest.data(), &length,
                  EVP_sha256(), nullptr))
    throw std::runtime_error("Could not hash the storage measurement");
  std::ostringstream hex;
  hex << std::hex << std::setfill('0');
  for (std::size_t offset = 0; offset < length; ++offset)
    hex << std::setw(2) << static_cast<unsigned int>(digest[offset]);
  return hex.str();
}

bool proven(const json &value) {
  return value.is_boolean() && value.get<bool>();
}

void read_verifications(const fs::path &root, const fs::path &case_directory,
                        json &exports, json &measurements) {
  const auto verifications = root / "verifications";
  if (!has_type(verifications, fs::file_type::directory))
    return;
  for (const auto &directory : fs::directory_iterator(verifications)) {
    const auto path = directory.path();
    if (directory.symlink_status().type() == fs::file_type::regular)
      continue;
    if (!has_type(path, fs::file_type::directory))
      continue;
    for (const auto &file : fs::directory_iterator(path)) {
      const auto name = file.path().filename().string();
      if (name.ends_with("-rows.csv") &&
          has_type(file.path(), fs::file_type::regular))
        exports
            [file.path().lexically_relative(case_directory).generic_string()] =
                file.file_size();
    }
    const auto proof_path = path / "verified.json";
    if (!has_type(proof_path, fs::file_type::regular))
      continue;
    const auto proof = json::parse(open_file(proof_path));
    const auto reference = proof.value("storage_metrics", json{});
    if (reference.is_null())
      continue;
    const auto storage_path = path / "storage-metrics.json";
    const auto storage_file = open_file(storage_path);
    std::ostringstream storage_body;
    storage_body << storage_file.rdbuf();
    if (!storage_body || storage_file.bad())
      throw std::runtime_error("Cannot read storage measurement: " +
                               storage_path.string());
    const auto bytes = std::move(storage_body).str();
    const auto storage = json::parse(bytes);
    const auto reference_id = snapshot_id(reference.at("snapshot"));
    const auto storage_id = snapshot_id(storage.at("snapshot"));
    const auto proof_id = snapshot_id(proof.at("snapshot"));
    if (reference_id != proof_id || storage_id != proof_id ||
        !proven(storage.at("passed")) ||
        reference.at("file") != storage_path.filename().string() ||
        reference.at("sha256") != sha256(bytes) ||
        reference.at("snapshot") != proof.at("snapshot") ||
        storage.at("snapshot") != proof.at("snapshot") ||
        !std::ranges::all_of(
            std::array{"run_id", "verification_id", "config_sha256"},
            [&](const char *field) {
              return storage.at(field) == proof.at(field);
            }))
      throw std::runtime_error(
          "Unbound or cross-snapshot storage measurement: " +
          storage_path.string());
    measurements[path.filename().string()] = {
        {"qualified_verification",
         proven(proof.at("passed")) && proven(proof.at("qualified"))},
        {"snapshot", storage.at("snapshot")},
        {"totals", storage.at("totals")},
        {"encoded_parquet_chunk_compression_ratio",
         storage.at("encoded_parquet_chunk_compression_ratio")}};
  }
}

struct Operation {
  std::string kind;
  std::string engine;
  std::string started;
  std::string ended;
  std::string result;
  std::optional<std::string> locality;
  auto operator<=>(const Operation &) const = default;
};

struct JournalSummary {
  std::map<std::string, Counts> phases;
  std::map<Operation, std::vector<Count>> cells;
  json pending = json::array();

  std::string_view read(const fs::path &path) {
    std::map<std::string, std::size_t> intent_index;
    std::vector<std::pair<std::string, std::string>> intents;
    std::set<std::string> outcomes;
    const auto status = read_records(path, [&](const json &event) {
      const auto kind = event.at("kind").get<std::string>();
      const auto phase = event.at("phase").get<std::string>();
      if (kind == "intent") {
        auto id = event.at("operation_id").get<std::string>();
        const auto [entry, inserted] = intent_index.emplace(id, intents.size());
        if (inserted)
          intents.emplace_back(std::move(id), phase);
        else
          intents[entry->second].second = phase;
        add(phases[phase]["write_intents_started"]);
        return;
      }
      if (kind != "outcome" && kind != "read")
        throw std::runtime_error("Unexpected workload event kind: " + kind);
      const bool write = kind == "outcome";
      if (write)
        outcomes.insert(event.at("operation_id").get<std::string>());
      Operation key{write ? "write" : "read",
                    write ? "duckdb" : event.at("engine").get<std::string>(),
                    phase,
                    event.value("ended_phase", phase),
                    event.at("result").get<std::string>(),
                    std::nullopt};
      const auto locality = event.value("locality", json{});
      if (!locality.is_null())
        key.locality = locality.get<std::string>();
      auto &counts = phases[key.ended];
      add(counts[key.kind + "_completed_" + key.result]);
      if (key.result == "ok") {
        auto rows = count(event.at(write ? "end_id" : "rows"));
        if (write) {
          const auto first = count(event.at("first_id"));
          if (rows < first)
            throw std::runtime_error("Reversed write row interval");
          rows -= first;
        }
        add(counts[key.kind + "_successful_rows"], rows);
      }
      cells[key].push_back(count(event.value("duration_ns", json(0))));
    });
    for (const auto &[id, phase] : intents)
      if (!outcomes.contains(id))
        pending.push_back({{"operation_id", id},
                           {"phase", phase},
                           {"result", "ambiguous_no_outcome"}});
    return status;
  }
};

json rates(const Counts &counts, std::string_view suffix, double seconds) {
  json result = json::object();
  for (const auto *operation : {"read", "write"}) {
    const auto value =
        counts.find(std::string(operation) + std::string(suffix));
    result[operation] = (value == counts.end() ? 0 : value->second) / seconds;
  }
  return result;
}

} // namespace

json operation_summary(const fs::path &requested) {
  const auto case_directory = fs::canonical(requested);
  if (!fs::is_directory(case_directory))
    throw std::runtime_error("Expected a recovery case directory");
  const auto root =
      case_directory / ("recovery-" + case_directory.filename().string());
  has_type(root, fs::file_type::directory);
  std::map<std::string, double> windows;
  std::optional<std::pair<std::string, Count>> previous;
  json journal_status = json::object();
  journal_status["phases.jsonl"] =
      read_records(case_directory / "phases.jsonl", [&](const json &marker) {
        const auto stamp = count(marker.at("host_ns"));
        if (previous) {
          if (stamp <= previous->second)
            throw std::runtime_error("Invalid phase interval");
          windows[previous->first] =
              (stamp - previous->second) / nanoseconds_per_second;
        }
        previous.emplace(marker.at("phase").get<std::string>(), stamp);
      });
  JournalSummary journal;
  for (const auto *role : {"writer", "reader"})
    for (const auto *suffix : {"-000.jsonl", "-001.jsonl"}) {
      const auto name = std::string(role) + suffix;
      journal_status[name] = journal.read(root / name);
    }

  json summaries = json::object();
  for (const auto &[phase, counts] : journal.phases) {
    auto &summary = summaries[phase];
    summary = {{"host_phase_seconds", nullptr},
               {"counts", counts},
               {"successful_request_rates_per_second", nullptr},
               {"successful_row_rates_per_second", nullptr}};
    if (const auto window = windows.find(phase); window != windows.end()) {
      summary["host_phase_seconds"] = window->second;
      summary["successful_request_rates_per_second"] =
          rates(counts, "_completed_ok", window->second);
      summary["successful_row_rates_per_second"] =
          rates(counts, "_successful_rows", window->second);
    }
  }

  json latencies = json::array();
  for (auto &[operation, samples] : journal.cells)
    latencies.push_back(
        {{"operation", operation.kind},
         {"engine", operation.engine},
         {"started_phase", operation.started},
         {"ended_phase", operation.ended},
         {"result", operation.result},
         {"locality", operation.locality ? json(*operation.locality) : json{}},
         {"latency", latency(samples)}});

  json exports = json::object(), measurements = json::object();
  read_verifications(root, case_directory, exports, measurements);
  const bool measured = !measurements.empty();
  return {
      {"scope", "Derived observations only, not a correctness verdict or "
                "capacity benchmark. Seed is separate. Counts use native "
                "start/end phase labels; rates use host phase durations. "
                "Crossing-phase requests retain both labels. Failed and "
                "successful latencies stay separate."},
      {"journal_status", std::move(journal_status)},
      {"pending_write_intents", std::move(journal.pending)},
      {"read_attempt_boundary",
       "Read journals are written after completion; an interrupted in-flight "
       "read can be absent. Do not interpret recorded read counts as every "
       "attempted read."},
      {"phases", std::move(summaries)},
      {"latencies", std::move(latencies)},
      {"export_csv_bytes", std::move(exports)},
      {"compression",
       {{"measured", measured},
        {"scope", "Sum of uncompressed/compressed Parquet column-chunk bytes "
                  "for unique live files at one explicit committed snapshot. "
                  "After encoding, including page headers; not CSV/raw "
                  "application bytes, RSS or allocated disk. Verification "
                  "qualification remains separate."},
        {"codec_level",
         {{"value", nullptr},
          {"reason", "Parquet footer records codec, not writer level; no "
                     "explicit level override is used in this profile."}}},
        {"verifications", std::move(measurements)},
        {"unavailable_reason",
         measured ? json{}
                  : json("No completed, bound current-snapshot storage "
                         "measurement; do not infer a ratio from CSV exports "
                         "or allocated storage.")}}}};
}

std::string_view source_sha256() noexcept {
  return RECOVERY_REPORT_SOURCE_SHA256;
}

} // namespace recovery
