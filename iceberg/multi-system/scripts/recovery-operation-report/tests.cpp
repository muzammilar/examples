#include "report.hpp"

#include <array>
#include <cstdlib>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <unistd.h>

namespace {

namespace fs = std::filesystem;
using nlohmann::json;

struct Fixture {
  fs::path base;
  fs::path scenario;
  fs::path journals;

  Fixture() {
    auto pattern =
        (fs::temp_directory_path() / "recovery-operation-XXXXXX").string();
    const char *directory = ::mkdtemp(pattern.data());
    if (!directory)
      throw std::runtime_error("Could not create a test directory");
    base = directory;
    scenario = base / "case-id";
    journals = scenario / "recovery-case-id";
    fs::create_directories(journals);
  }

  ~Fixture() {
    std::error_code ignored;
    fs::remove_all(base, ignored);
  }
};

void expect(bool value, std::string_view label) {
  if (!value)
    throw std::runtime_error(std::string(label));
}

void rejected(const fs::path &scenario, std::string_view label) {
  try {
    recovery::operation_summary(scenario);
  } catch (const std::exception &error) {
    expect(std::string_view(error.what()).find(label) != std::string_view::npos,
           error.what());
    return;
  }
  throw std::runtime_error("Accepted invalid evidence: " + std::string(label));
}

void write(const fs::path &path, std::string_view bytes) {
  std::ofstream output(path, std::ios::binary);
  output << bytes;
  output.close();
  expect(static_cast<bool>(output), "Could not write test fixture");
}

std::string digest(const std::string &bytes) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> hash{};
  unsigned length = 0;
  expect(EVP_Digest(bytes.data(), bytes.size(), hash.data(), &length,
                    EVP_sha256(), nullptr) == 1,
         "SHA failed");
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < length; ++i)
    out << std::setw(2) << unsigned(hash[i]);
  return out.str();
}

void workload() {
  const Fixture fixture;
  write(fixture.scenario / "phases.jsonl", R"({"phase":"baseline","host_ns":10}
{"phase":"fault","host_ns":2000000010}
{"phase":"final","host_ns":3000000010}
)");
  write(fixture.journals / "writer-000.jsonl",
        R"({"kind":"intent","phase":"baseline","operation_id":"ok"}
{"kind":"outcome","phase":"baseline","ended_phase":"fault","operation_id":"ok","result":"ok","first_id":1,"end_id":10,"duration_ns":3000000}
{"kind":"intent","phase":"fault","operation_id":"z"}
{"kind":"intent","phase":"final","operation_id":"a"}
{"kind":"outcome","phase":"final","operation_id":"a","result":"ambiguous"})");
  write(
      fixture.journals / "reader-001.jsonl",
      R"({"kind":"read","phase":"fault","result":"ok","engine":"clickhouse","rows":2,"duration_ns":5000000,"locality":"recent"}
{"kind":"read","phase":"fault","result":"ok","engine":"clickhouse","rows":3,"duration_ns":1000000,"locality":"recent"}
{"kind":"read","phase":"fault","result":"error","engine":"clickhouse","duration_ns":9000000,"locality":"recent"}
)");
  const auto summary = recovery::operation_summary(fixture.scenario);
  const auto &status = summary.at("journal_status");
  expect(status.at("writer-000.jsonl") == "incomplete_final_line" &&
             status.at("writer-001.jsonl") == "missing" &&
             status.at("reader-001.jsonl") == "complete",
         "Incorrect missing/torn journal state");
  const auto &pending = summary.at("pending_write_intents");
  expect(pending.size() == 2 && pending.at(0).at("operation_id") == "z" &&
             pending.at(1).at("operation_id") == "a",
         "Pending operations lost original order");
  const auto &phases = summary.at("phases");
  expect(phases.at("baseline").at("counts").at("write_intents_started") == 1 &&
             phases.at("fault").at("successful_row_rates_per_second") ==
                 json{{"read", 5.0}, {"write", 9.0}} &&
             phases.at("final").at("host_phase_seconds").is_null(),
         "Incorrect cross-phase row accounting");
  const auto &latencies = summary.at("latencies");
  expect(latencies.size() == 3 && latencies.at(0).at("result") == "error" &&
             latencies.at(1).at("latency").at("p50_ms") == 1.0 &&
             latencies.at(1).at("latency").at("p999_ms") == 5.0 &&
             latencies.at(2).at("started_phase") == "baseline" &&
             latencies.at(2).at("ended_phase") == "fault",
         "Incorrect nearest rank or latency groups");

  write(fixture.journals / "reader-001.jsonl", "{\"bad\":}\n");
  rejected(fixture.scenario, "parse_error");
  write(fixture.journals / "reader-001.jsonl", "");
  write(fixture.scenario / "phases.jsonl", R"({"phase":"baseline","host_ns":10}
{"phase":"fault","host_ns":9}
)");
  rejected(fixture.scenario, "Invalid phase interval");
}

void compression() {
  const Fixture fixture;
  const auto path = fixture.journals / "verifications/check";
  fs::create_directories(path);
  write(path / "duckdb-rows.csv", "one\n");
  auto summary = recovery::operation_summary(fixture.scenario);
  expect(
      !summary.at("compression").at("measured").get<bool>() &&
          summary.at("export_csv_bytes") ==
              json{{"recovery-case-id/verifications/check/duckdb-rows.csv", 4}},
      "Unverified export was lost or treated as compression evidence");

  const auto storage = path / "storage-metrics.json";
  write(
      storage,
      R"({"passed":true,"run_id":"case-id","verification_id":"check","config_sha256":"cfg","snapshot":{"snapshot_id":42},"totals":{"files":1},"encoded_parquet_chunk_compression_ratio":2.5}
)");
  json proof{
      {"passed", true},
      {"qualified", false},
      {"run_id", "case-id"},
      {"verification_id", "check"},
      {"config_sha256", "cfg"},
      {"snapshot", {{"snapshot_id", 42}}},
      {"storage_metrics",
       {{"file", "storage-metrics.json"},
        {"sha256",
         "fb8e3c92560faa344f51887a25dbb2d792c8895e3ddfeee775558e0a13f7e6c5"},
        {"snapshot", {{"snapshot_id", 42}}}}}};
  write(path / "verified.json", proof.dump());
  summary = recovery::operation_summary(fixture.scenario);
  const auto &measurement =
      summary.at("compression").at("verifications").at("check");
  expect(measurement.at("qualified_verification") == false &&
             measurement.at("encoded_parquet_chunk_compression_ratio") == 2.5,
         "Diagnostic storage measurement changed qualification");

  auto metrics = json::parse(std::ifstream(storage));
  constexpr std::int64_t exact = 9007199254740993LL;
  metrics["snapshot"]["snapshot_id"] = exact;
  proof["snapshot"]["snapshot_id"] = exact;
  proof["storage_metrics"]["snapshot"]["snapshot_id"] = exact;
  proof["storage_metrics"]["sha256"] = digest(metrics.dump());
  write(storage, metrics.dump());
  write(path / "verified.json", proof.dump());
  recovery::operation_summary(fixture.scenario);
  for (int boundary = 0; boundary < 3; ++boundary) {
    auto damaged = proof;
    auto measured = metrics;
    const auto rounded = static_cast<double>(exact);
    if (boundary == 0)
      damaged["snapshot"]["snapshot_id"] = rounded;
    else if (boundary == 1)
      damaged["storage_metrics"]["snapshot"]["snapshot_id"] = rounded;
    else
      measured["snapshot"]["snapshot_id"] = rounded;
    damaged["storage_metrics"]["sha256"] = digest(measured.dump());
    write(storage, measured.dump());
    write(path / "verified.json", damaged.dump());
    rejected(fixture.scenario, "integer");
  }
  write(storage, metrics.dump());

  proof["config_sha256"] = "other";
  write(path / "verified.json", proof.dump());
  rejected(fixture.scenario, "Unbound or cross-snapshot");
  const auto outside = fixture.base / "outside.json";
  fs::rename(storage, outside);
  fs::create_symlink(outside, storage);
  rejected(fixture.scenario, "Unexpected evidence type");
}

} // namespace

int main() {
  try {
    workload();
    compression();
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
