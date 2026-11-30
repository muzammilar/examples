#include "report.hpp"

#include <array>
#include <cmath>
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

json resource_sample(std::uint64_t uptime, std::uint64_t memory) {
  return {{"role", "storage"},
          {"available", true},
          {"container_id", "one"},
          {"counters",
           {{"native_uptime_start_ns", uptime},
            {"pid1_start_ticks", 4},
            {"cpu", {{"usage_usec", 0}, {"user_usec", 0}, {"system_usec", 0}}},
            {"charged_memory_bytes", memory},
            {"lifetime_peak_memory_bytes", 9},
            {"allocated_disk_bytes", nullptr},
            {"io", json::object()}}}};
}
void resource_controls() {
  const auto unavailable = json{{"role", "storage"}, {"available", false}};
  auto first = resource_sample(1000000000, 1);
  auto second = resource_sample(3000000000, 3);
  auto changed_pid = resource_sample(5000000000, 5);
  auto reset_cpu = resource_sample(7000000000, 7);
  auto replaced = resource_sample(9000000000, 9);
  first["counters"]["allocated_disk_bytes"] = 10;
  changed_pid["counters"]["allocated_disk_bytes"] = 20;
  reset_cpu["counters"]["allocated_disk_bytes"] = 15;
  second["counters"]["cpu"] = {
      {"usage_usec", 2000000}, {"user_usec", 1500000}, {"system_usec", 500000}};
  changed_pid["counters"]["pid1_start_ticks"] = 5;
  changed_pid["counters"]["cpu"] = {{"usage_usec", 3000000},
                                    {"user_usec", 2000000},
                                    {"system_usec", 1000000}};
  reset_cpu["counters"]["pid1_start_ticks"] = 5;
  replaced["container_id"] = "two";
  first["counters"]["io"] = {
      {"8:0", {{"rbytes", 10}, {"wbytes", 20}, {"rios", 1}, {"wios", 2}}},
      {"8:1",
       {{"rbytes", 100}, {"wbytes", 100}, {"rios", 100}, {"wios", 100}}}};
  second["counters"]["io"] = {
      {"8:0", {{"rbytes", 30}, {"wbytes", 60}, {"rios", 3}, {"wios", 6}}},
      {"8:1", {{"rbytes", 50}, {"wbytes", 50}, {"rios", 50}, {"wios", 50}}},
      {"8:2",
       {{"rbytes", 100}, {"wbytes", 100}, {"rios", 100}, {"wios", 100}}}};
  second["counters"]["memory_stat"] = {{"anon", 700}, {"file", 30}};
  reset_cpu["counters"]["memory_stat"] = {{"anon", 900}, {"kernel", 24}};
  const auto result = recovery::summarize_resources(
      json::array({first, unavailable, second, changed_pid, reset_cpu, replaced,
                   json{{"role", "disabled"}, {"available", false}}}));
  const auto &role = result.at("storage");
  expect(role.at("samples") == 5 && role.at("unavailable_samples") == 1 &&
             role.at("identity_or_counter_gaps") == 4,
         "Resource role/gap accounting differs");
  expect(role.at("observed_seconds") == 2.0 &&
             role.at("cpu_core_seconds") ==
                 json{{"total", 2.0}, {"user", 1.5}, {"system", 0.5}} &&
             role.at("cpu_percent_one_core_100") == 100.0,
         "CPU intervals crossed a gap");
  expect(role.at("native_block_io").size() == 1 &&
             role.at("native_block_io").at("8:0").at("rbytes") == 20 &&
             role.at("native_block_io").at("8:0").at("rbytes_per_second") ==
                 10.0,
         "Device reset/missing attribution differs");
  expect(
      role.at("charged_memory_bytes_min_mean_max") == json::array({1, 5, 9}) &&
          role.at("charged_memory_bytes_min_mean_max")[1].is_number_integer(),
      "Integral memory mean was rounded");
  expect(role.at("allocated_disk_bytes_first_peak_last") ==
                 json::array({10, 20, 15}) &&
             role.at("memory_stat_samples") == 2 &&
             role.at("memory_stat_bytes_min_mean_max").at("anon") ==
                 json::array({700, 800, 900}),
         "Optional memory/disk samples differ");
  expect(result.at("disabled").at("samples") == 0 &&
             result.at("disabled").at("unavailable_samples") == 1 &&
             result.at("disabled").at("cpu_core_seconds").is_null() &&
             !result.at("disabled").contains("memory_stat_samples"),
         "Disabled role gained measurements");
  auto large = resource_sample(1, UINT64_MAX);
  auto other = resource_sample(1000000001, UINT64_MAX - 2);
  const auto exact = recovery::summarize_resources(json::array({large, other}))
                         .at("storage")
                         .at("charged_memory_bytes_min_mean_max");
  expect(exact[1].is_number_unsigned() &&
             exact[1].get<std::uint64_t>() == UINT64_MAX - 1,
         "Large exact integer mean changed");
  large["counters"]["charged_memory_bytes"] = 9007199254740993ULL;
  other["counters"]["charged_memory_bytes"] = 9007199254740995ULL;
  const auto above_double =
      recovery::summarize_resources(json::array({large, other}))
          .at("storage")
          .at("charged_memory_bytes_min_mean_max");
  expect(above_double[1].is_number_integer() &&
             above_double[1].get<std::uint64_t>() == 9007199254740994ULL,
         "Mean lost integer precision above2^53");
  large["counters"]["charged_memory_bytes"] = 1;
  other["counters"]["charged_memory_bytes"] = 2;
  expect(recovery::summarize_resources(json::array({large, other}))
                 .at("storage")
                 .at("charged_memory_bytes_min_mean_max")[1] == 1.5,
         "Non-integral exact mean changed");
  large["counters"]["charged_memory_bytes"] = UINT64_MAX;
  other["counters"]["charged_memory_bytes"] = UINT64_MAX - 1;
  const auto rounded_fraction =
      recovery::summarize_resources(json::array({large, other}))
          .at("storage")
          .at("charged_memory_bytes_min_mean_max")[1];
  expect(rounded_fraction.is_number_float() &&
             rounded_fraction.get<double>() == std::ldexp(1.0, 64),
         "Exact fractional mean rounded incorrectly at the u64 boundary");
  expect(recovery::summarize_resources(json::array()).empty(),
         "Empty resource summary is not empty");
  const auto reject = [](const json &value) {
    try {
      recovery::summarize_resources(value);
    } catch (const std::exception &) {
      return;
    }
    throw std::runtime_error("Accepted malformed resource evidence");
  };
  auto malformed = first;
  malformed["available"] = "yes";
  reject(json::array({malformed}));
  malformed = first;
  malformed["counters"]["cpu"]["usage_usec"] = -1;
  reject(json::array({malformed}));
  malformed = first;
  malformed["counters"]["io"]["8:0"].erase("wios");
  reject(json::array({malformed}));
  malformed = first;
  malformed["counters"]["memory_stat"] = nullptr;
  reject(json::array({malformed}));
  reject(json::object());
}

} // namespace

int main() {
  try {
    workload();
    compression();
    resource_controls();
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
