#include "replay.hpp"

#include <array>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <limits>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string>
#include <unistd.h>

namespace {

using manifest::Outcome;
using nlohmann::json;
constexpr auto prefix = "/warehouse/lab/test/metadata/";
const std::string path = std::string(prefix) + "manifest.avro";
const json stopped{
    {"Running", false}, {"Pid", 0}, {"OOMKilled", false}, {"ExitCode", 1}};
const json failure{{"passed", false},
                   {"dropped_requests", 1},
                   {"error", "Server returned nothing: " + path}};
const json success{{"passed", true},
                   {"dropped_requests", 0},
                   {"rows", 10'000},
                   {"amount_sum", 50'005'000}};
const json intent{{"action", "manifest-connection-close-intent"},
                  {"method", "GET"},
                  {"request_uri", path},
                  {"signed_host", "127.0.0.1:9999"},
                  {"ns", 1'795'360'000'000'000'001LL}};

json with(json value, std::string_view key, const json &next) {
  value[std::string(key)] = next;
  return value;
}

std::string line(const json &entry) { return entry.dump() + '\n'; }

void equal(Outcome actual, Outcome expected) {
  if (actual != expected)
    throw std::runtime_error("Incorrect probe decision");
}

void rejected(const auto &operation, std::string_view label) {
  try {
    operation();
  } catch (const std::exception &) {
    return;
  }
  throw std::runtime_error("Accepted invalid " + std::string(label));
}

void controls() {
  const std::string forwarded = line(with(intent, "action", "forward"));
  const auto closed = with(with(intent, "action", "manifest-connection-closed"),
                           "ns", 1'795'360'000'000'000'002LL);
  const std::string witness = line(intent) + line(closed);
  const auto clean = with(stopped, "ExitCode", 0);
  equal(manifest::assess_probe("healthy", clean, success, forwarded, "", 10'000,
                               prefix),
        Outcome::healthy);
  json observation{
      {"mode", "healthy"},         {"state", clean}, {"report", success},
      {"requests", json::array()}, {"stderr", ""},   {"rows", 10'000},
      {"metadata_prefix", prefix}};
  if (!manifest::score_observation(observation).at("passed").get<bool>())
    throw std::runtime_error("Empty healthy list API failed");
  rejected(
      [&] {
        manifest::score_observation(with(observation, "journal", forwarded));
      },
      "ambiguous request representation");
  observation.erase("requests");
  observation["journal"] = "";
  rejected([&] { manifest::score_observation(observation); },
           "empty raw journal");
  const auto fault = [&](const json &state, const json &report,
                         std::string_view requests,
                         std::string_view stderr_log = "") {
    return manifest::assess_probe("drop-data-manifest", state, report, requests,
                                  stderr_log, 10'000, prefix);
  };
  equal(fault(stopped, failure, witness), Outcome::handled_error);
  equal(fault(with(stopped, "ExitCode", 2), nullptr, witness,
              "SIGABRT: Server returned nothing"),
        Outcome::native_abort);

  for (const auto &changes : {
           with(stopped, "Running", true),
           with(stopped, "Pid", 12),
           with(stopped, "OOMKilled", true),
           with(stopped, "ExitCode", 137),
           with(stopped, "Pid", std::numeric_limits<std::uint64_t>::max()),
       })
    rejected([&] { fault(changes, failure, witness); }, "process exit");
  for (const auto &journal : {
           std::string{},
           line(closed),
           line(closed) + line(intent),
           witness.substr(0, witness.size() - 1),
           line(intent) + line(with(closed, "signed_host", "foreign")),
           line(intent) + line(with(closed, "ns",
                                    intent.at("ns").get<std::int64_t>() - 1)),
           line(intent) + line(with(closed, "request_uri",
                                    std::string(prefix) + "snap-1.avro")),
       })
    rejected([&] { fault(stopped, failure, journal); }, "request journal");
  rejected(
      [&] {
        fault(stopped, with(failure, "error", "Server returned nothing"),
              witness);
      },
      "unrelated SQL error");
  rejected(
      [&] {
        manifest::assess_probe("healthy", clean,
                               with(success, "amount_sum", 50'004'999),
                               forwarded, "", 10'000, prefix);
      },
      "healthy checksum");
  rejected(
      [&] {
        manifest::assess_probe("healthy", clean, success, forwarded, "",
                               9'000'000'000'000'000'000LL, prefix);
      },
      "overflowing checksum");
}

void snapshot_identity() {
  namespace fs = std::filesystem;
  auto pattern =
      (fs::temp_directory_path() / "manifest-snapshot-XXXXXX").string();
  const auto temporary = mkdtemp(pattern.data());
  if (!temporary)
    throw std::runtime_error("cannot create fixture");
  struct Cleanup {
    fs::path path;
    ~Cleanup() {
      std::error_code error;
      fs::remove_all(path, error);
    }
  } cleanup{temporary};
  const std::string run = "5742e029-c49e-4e57-8832-ddc6495e1e8d";
  const std::string table = "c530feb6-32f9-4738-89bc-df2e8683c852";
  const auto root = cleanup.path / run;
  const auto metadata =
      "s3://warehouse/lab/recovery_5742e029c49e4e578832ddc6495e1e8d-" + table +
      "/metadata/v1.metadata.json";
  const auto owned_prefix =
      "/warehouse/lab/recovery_5742e029c49e4e578832ddc6495e1e8d-" + table +
      "/metadata/";
  constexpr std::int64_t exact = 9007199254740993LL;
  const json snapshot{{"table_uuid", table},
                      {"snapshot_id", exact},
                      {"metadata_location", metadata}};
  const auto save = [](const fs::path &path, const json &value) {
    fs::create_directories(path.parent_path());
    std::ofstream out(path);
    out << value.dump();
    if (!out)
      throw std::runtime_error("fixture write failed");
  };
  const auto raw = [](const fs::path &path, const std::string &value) {
    std::ofstream out(path);
    out << value;
    if (!out)
      throw std::runtime_error("fixture write failed");
  };
  save(root / "invocation.json",
       {{"snapshot", snapshot}, {"engine", "2.0.1"}, {"known_rows", 10000}});
  json lanes = json::array();
  for (const auto mode : {"healthy", "drop-data-manifest"}) {
    const bool healthy = std::string_view(mode) == "healthy";
    const auto relative =
        "recovery-" + run + "/manifest-probe-" + (healthy ? "1" : "2");
    const auto probe = root / relative;
    const json start{{"run_id", run},
                     {"mode", mode},
                     {"snapshot", snapshot},
                     {"config_sha256", "cfg"}};
    save(probe / "started.json", start);
    save(probe / "native-version.json", {{"native_engine_version", "v2.0.1"}});
    auto report = healthy ? success : failure;
    report["run_id"] = run;
    report["mode"] = mode;
    report["snapshot"] = snapshot;
    report["config_sha256"] = "cfg";
    report["native_engine_version"] = "v2.0.1";
    report["error"] =
        "Server returned nothing: " + owned_prefix + "manifest.avro";
    save(probe / "result.json", report);
    auto begin = intent;
    begin["request_uri"] = owned_prefix + "manifest.avro";
    auto end = begin;
    end["action"] = "manifest-connection-closed";
    end["ns"] = begin["ns"].get<std::int64_t>() + 1;
    raw(probe / "requests.jsonl", healthy
                                      ? line(with(begin, "action", "forward"))
                                      : line(begin) + line(end));
    const auto state = with(stopped, "ExitCode", healthy ? 0 : 1);
    const json exit{{"id", mode},          {"state", state},
                    {"image_id", "image"}, {"restart_count", 0},
                    {"forced", false},     {"aborted", false}};
    const auto process = root / "processes" / mode;
    save(process / "launch.json", {{"role", "manifest-" + std::string(mode)},
                                   {"run_id", run},
                                   {"invocation", mode},
                                   {"extra",
                                    {{"RECOVERY_MANIFEST_MODE", mode},
                                     {"RECOVERY_PROBE_METADATA", metadata},
                                     {"RECOVERY_PROBE_SNAPSHOT", exact},
                                     {"RECOVERY_PROBE_TABLE_UUID", table}}}});
    save(process / "ended.json", exit);
    save(process / "observation-1/state.json", exit);
    save(process / "observation-1/logs-command.json", {{"exit_code", 0}});
    raw(process / "observation-1/stderr.log", "");
    json lane{{"mode", mode},
              {"engine", "v2.0.1"},
              {"probe", relative},
              {"native_exit", exit},
              {"passed", true},
              {"native_query_passed", healthy},
              {"backend_contract_passed", true}};
    if (!healthy)
      lane["expected_sql_error"] = true;
    lanes.push_back(lane);
  }
  save(root / "result.json", {{"results", lanes},
                              {"error", nullptr},
                              {"cleanup_errors", json::array()},
                              {"passed", true},
                              {"reproduced_native_abort", false}});
  if (!manifest::replay_case(root).at("passed").get<bool>())
    throw std::runtime_error("large integral snapshot failed");
  const auto invocation = root / "invocation.json";
  const auto original_invocation = json::parse(std::ifstream(invocation));
  const auto metadata_dir = metadata.substr(0, metadata.rfind('/') + 1);
  for (const auto suffix : {"subdir/v1.metadata.json", "test[1].metadata.json"}) {
    auto invalid = original_invocation;
    invalid["snapshot"]["metadata_location"] = metadata_dir + suffix;
    save(invocation, invalid);
    try {
      manifest::replay_case(root);
    } catch (const std::exception &error) {
      if (std::string_view(error.what()).find("outside the exact owned table") !=
          std::string_view::npos)
        continue;
      throw;
    }
    throw std::runtime_error("Accepted invalid metadata filename in replay");
  }
  save(invocation, original_invocation);

  const std::array<std::pair<fs::path, json::json_pointer>, 4> boundaries{
      {{root / "invocation.json", json::json_pointer("/snapshot/snapshot_id")},
       {root / ("recovery-" + run) / "manifest-probe-1/started.json",
        json::json_pointer("/snapshot/snapshot_id")},
       {root / ("recovery-" + run) / "manifest-probe-1/result.json",
        json::json_pointer("/snapshot/snapshot_id")},
       {root / "processes/healthy/launch.json",
        json::json_pointer("/extra/RECOVERY_PROBE_SNAPSHOT")}}};
  for (const auto &[path, key] : boundaries) {
    const auto original = json::parse(std::ifstream(path));
    auto damaged = original;
    damaged[key] = static_cast<double>(exact);
    save(path, damaged);
    rejected([&] { manifest::replay_case(root); }, "rounded snapshot ID");
    save(path, original);
  }
}

} // namespace

int main() {
  try {
    controls();
    snapshot_identity();
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
