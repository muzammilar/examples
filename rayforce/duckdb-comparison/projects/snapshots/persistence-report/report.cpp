#include "report.hpp"

#include <algorithm>
#include <array>
#include <cstdint>
#include <fstream>
#include <iomanip>
#include <limits>
#include <memory>
#include <openssl/evp.h>
#include <sstream>
#include <stdexcept>
#include <string_view>

namespace snapshots {
namespace {
using nlohmann::json;
namespace fs = std::filesystem;

void require(bool condition, const std::string &message) {
  if (!condition)
    throw std::runtime_error(message);
}

bool inside(const fs::path &file, const fs::path &directory) {
  const auto relative = file.lexically_relative(directory);
  return !relative.empty() && relative != "." && *relative.begin() != "..";
}

fs::path owned_file(const fs::path &root, const fs::path &input) {
  const auto candidate = (root / input).lexically_normal();
  const auto actual = fs::canonical(candidate);
  require(actual == candidate && inside(actual, root) &&
              fs::is_regular_file(actual),
          "Expected an owned, regular file: " + candidate.string());
  return actual;
}

json read_result(const fs::path &path) {
  constexpr std::size_t limit = 16 * 1024 * 1024;
  const auto size = fs::file_size(path);
  require(size <= limit, "Snapshot result exceeds 16 MiB: " + path.string());
  std::ifstream input(path, std::ios::binary);
  require(input.is_open(), "Cannot open snapshot result: " + path.string());
  std::string body(size, '\0');
  input.read(body.data(), static_cast<std::streamsize>(body.size()));
  require(input && input.peek() == std::char_traits<char>::eof() &&
              !input.bad(),
          "Snapshot result changed or could not be read: " + path.string());
  return json::parse(body);
}

std::string sha256_file(const fs::path &path) {
  constexpr std::size_t limit = 4 * 1024 * 1024;
  std::ifstream input(path, std::ios::binary);
  require(input.is_open(), "Cannot open tested source: " + path.string());
  std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)> digest(
      EVP_MD_CTX_new(), EVP_MD_CTX_free);
  require(digest && EVP_DigestInit_ex(digest.get(), EVP_sha256(), nullptr) == 1,
          "Cannot initialize SHA-256");
  std::array<char, 16 * 1024> buffer{};
  std::size_t total = 0;
  while (input.read(buffer.data(), buffer.size()) || input.gcount() != 0) {
    total += static_cast<std::size_t>(input.gcount());
    require(total <= limit, "Tested source exceeds 4 MiB: " + path.string());
    require(EVP_DigestUpdate(digest.get(), buffer.data(), input.gcount()) == 1,
            "Cannot update SHA-256");
  }
  require(input.eof() && !input.bad(),
          "Cannot read tested source: " + path.string());
  std::array<unsigned char, 32> bytes{};
  unsigned int length = 0;
  require(EVP_DigestFinal_ex(digest.get(), bytes.data(), &length) == 1 &&
              length == bytes.size(),
          "Cannot finalize SHA-256");
  std::ostringstream encoded;
  encoded << std::hex << std::setfill('0');
  for (auto byte : bytes)
    encoded << std::setw(2) << static_cast<unsigned>(byte);
  return encoded.str();
}

std::uint64_t unsigned_value(const json &value) {
  require(value.is_number_unsigned(),
          "Expected a nonnegative snapshot measurement");
  return value.get<std::uint64_t>();
}

bool native_file(std::string_view engine, std::string_view name) {
  if (engine == "rayforce")
    return name.starts_with("trades/") || name.starts_with("customers/");
  return name.starts_with("state.duckdb");
}

void require_body(const json &body, const json &fixture, std::string_view file,
                  std::string_view count) {
  const auto hash = body.at("sha256").get<std::string>();
  require(hash.size() == 64 &&
              hash.find_first_not_of("0123456789abcdef") == std::string::npos &&
              fixture.at("sha256").at(file) == hash &&
              unsigned_value(body.at("verified_rows")) ==
                  unsigned_value(fixture.at(count)) &&
              unsigned_value(fixture.at(count)) > 0,
          "Snapshot verification differs from the independent " +
              std::string(file) + " fixture");
}

void require_source_inventory(const json &sources, const json &result) {
  constexpr std::array<std::string_view, 4> common{
      "analytics-workload/native/bridge.c",
      "analytics-workload/native/bridge.h", "analytics-workload/cpp/main.cpp",
      "docker-compose.yml"};
  constexpr std::array<std::string_view, 3> current{
      "projects/snapshots/scripts/persistence.py", "scripts/experiment.py",
      "config/persistence-contract.json"};
  constexpr std::array<std::string_view, 3> historical{
      "persistence.py", "experiment.py", "persistence-contract.json"};
  const auto present = [&](std::string_view name) {
    return sources.contains(name);
  };
  constexpr std::string_view verifier =
      "projects/ingestion/scripts/ingestion.py";
  if (result.contains("source_manifest_version")) {
    require(result.at("source_manifest_version").is_number_integer() &&
                result.at("source_manifest_version") == 2 &&
                result.value("body_verifier_source", json{}) ==
                    json{{"callable", "ingestion.verify_export"},
                         {"path", verifier}},
            "Invalid imported body-verifier source binding");
    require(sources.is_object() && sources.size() == 8 &&
                std::ranges::all_of(common, present) &&
                std::ranges::all_of(current, present) && present(verifier),
            "Incomplete version-2 snapshot source inventory");
  } else {
    require(!result.contains("body_verifier_source") && sources.is_object() &&
                sources.size() == common.size() + current.size() &&
                std::ranges::all_of(common, present) &&
                (std::ranges::all_of(current, present) ||
                 std::ranges::all_of(historical, present)),
            "Incomplete or unrecognized snapshot source inventory");
  }
}

void require_actions(const json &record, std::string_view engine, bool saving) {
  const auto &events = record.at("records");
  require(events.is_array(), "Missing native save or reopen actions");
  std::size_t next = 0;
  const auto take = [&](std::string_view phase, std::string_view query) {
    require(next < events.size(), "Missing native snapshot action");
    const auto &event = events.at(next++);
    require(event.at("phase") == phase && event.at("query") == query,
            "Unexpected native snapshot action " + std::string(query));
    for (const auto metric : {"elapsed_ns", "cpu_ns", "peak_rss_kib"})
      (void)unsigned_value(event.at(metric));
  };

  if (saving) {
    take("load", "load-0");
    take("load", "load-1");
    if (engine == "rayforce") {
      take("write", "save-trades");
      take("write", "save-customers");
    } else {
      take("write", "checkpoint");
    }
  } else if (engine == "rayforce") {
    take("load", "reopen-trades");
    take("load", "reopen-customers");
  }
  for (const auto query :
       {"totals", "filtered", "symbols", "customers", "join"})
    take("verify", query);
  if (saving) {
    take("window", "ingestion");
  } else {
    take("export", "full-body");
    if (engine == "duckdb")
      take("export", "native-compression");
    take("export", "dimension-body");
  }
  require(next == events.size(), "Unexpected extra native snapshot actions");
}

json snapshot_case(const fs::path &lab, const fs::path &path) {
  auto result = read_result(path);
  const auto &fixture = result.at("fixture");
  require(result.at("passed") == true && fixture.is_object() &&
              result.at("verified_export_removed") == true,
          "Complete, verified trade/customer evidence is required");
  const auto &environment = result.at("environment");
  const auto &contract = result.at("contract");
  require(environment.is_object() && !environment.empty() &&
              contract.is_object() && !contract.empty(),
          "Missing snapshot environment or contract");
  require_body(result.at("verification"), fixture, "trades.csv", "rows");
  require_body(result.at("dimension_verification"), fixture, "customers.csv",
               "customers");

  const auto &sources = result.at("source_sha256");
  require_source_inventory(sources, result);
  if (result.contains("source_manifest_version")) {
    const auto receipt =
        owned_file(lab, path.parent_path() / "source-manifest.json");
    require(read_result(receipt) == json{{"source_manifest_version",
                                          result.at("source_manifest_version")},
                                         {"body_verifier_source",
                                          result.at("body_verifier_source")},
                                         {"source_sha256", sources}},
            "Snapshot preflight source receipt differs from result");
  }
  for (const auto &[name, hash] : sources.items()) {
    require(!fs::path(name).is_absolute(),
            "Tested source path must be relative: " + name);
    const auto source = owned_file(lab, name);
    require(!inside(source, lab / "results") &&
                sha256_file(source) == hash.get_ref<const std::string &>(),
            "Tested source differs: " + name);
  }

  const auto &records = result.at("records");
  require(records.is_array() && records.size() == 2,
          "Expected one save and one reopen record");
  const auto engine = records.at(0).at("engine").get<std::string>();
  require(engine == "rayforce" || engine == "duckdb",
          "Unknown snapshot engine");
  constexpr std::uint64_t memory_limit = 4ULL * 1024 * 1024 * 1024;
  const auto image = records.at(0).at("image").get<std::string>();
  require(!image.empty(), "Missing workload image identity");

  std::uint64_t peak = 0;
  for (std::size_t stage = 0; stage < records.size(); ++stage) {
    const auto &record = records.at(stage);
    require(record.at("engine") == engine && record.at("image") == image &&
                record.at("language") == "cpp" &&
                record.at("trial") == stage + 1 && record.at("cpus") == 1 &&
                unsigned_value(record.at("memory_limit_bytes")) ==
                    memory_limit &&
                unsigned_value(record.at("memory_swap_limit_bytes")) ==
                    memory_limit,
            "Snapshot stage, engine, image or resource budget differs");
    require_actions(record, engine, stage == 0);
    const auto &samples = record.at("owned_storage_samples");
    require(samples.is_array() && !samples.empty(),
            "Missing native storage samples");
    for (const auto &sample : samples) {
      const auto &files = sample.at("files");
      require(files.is_object(), "Invalid sampled file inventory");
      std::uint64_t total = 0;
      for (const auto &[name, file] : files.items()) {
        if (!native_file(engine, name))
          continue;
        const auto size = unsigned_value(file.at("bytes"));
        require(size <= std::numeric_limits<std::uint64_t>::max() - total,
                "Native sample byte count overflow");
        total += size;
      }
      peak = std::max(peak, total);
    }
  }
  result["sampled_native_file_bytes_max"] = peak;
  result["raw_native_file_samples_scope"] =
      "Non-atomic directory observations can miss peaks or race renames; raw "
      "per-file values and known races remain in each record. Export witnesses "
      "are excluded from the native-file sum.";
  result["source_result"] = path.lexically_relative(lab).generic_string();
  return result;
}
} // namespace

json report(const fs::path &lab, const std::array<fs::path, 2> &inputs) {
  const auto root = fs::canonical(lab);
  auto load = [&](const fs::path &input) {
    const auto path = owned_file(root, input);
    require(inside(path, root / "results"),
            "Result must be inside this example's results");
    return snapshot_case(root, path);
  };
  auto first = load(inputs[0]);
  auto second = load(inputs[1]);
  const auto &a = first.at("records").at(0);
  const auto &b = second.at("records").at(0);
  require(a.at("engine") != b.at("engine"),
          "One Rayforce and one DuckDB case required");
  require(a.at("image") == b.at("image"), "Different workload images");
  require(first.at("fixture") == second.at("fixture") &&
              first.at("environment") == second.at("environment") &&
              first.at("contract") == second.at("contract") &&
              first.at("source_sha256") == second.at("source_sha256"),
          "Input, environment, contract or workload source differs");
  return {
      {"scope", "One matched saved-snapshot correctness/cost observation per "
                "engine, not a repeated capacity benchmark, live backup, crash "
                "recovery or power-loss test."},
      {"publisher_language", "C++20"},
      {"publisher_sha256", SNAPSHOT_PUBLISHER_SHA256},
      {"cases", json::array({std::move(first), std::move(second)})},
      {"unrun",
       {"live journal recovery under independent writers/readers",
        "SIGKILL, torn journal and interior corruption",
        "snapshot replacement interrupted before/during publication",
        "second-writer/fencing and supported backup restore",
        "repeated performance matrix and genuinely OS-cold queries"}},
  };
}
} // namespace snapshots
