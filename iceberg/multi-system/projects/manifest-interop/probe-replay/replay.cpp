#include "replay.hpp"

#include <algorithm>
#include <array>
#include <fstream>
#include <limits>
#include <map>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

namespace manifest {
std::string_view source_sha256() { return PROBE_SOURCE_SHA256; }
namespace {

namespace fs = std::filesystem;
using nlohmann::json;
constexpr std::string_view healthy = "healthy";
constexpr std::string_view fault = "drop-data-manifest";
constexpr std::string_view native_error = "Server returned nothing";
constexpr std::int64_t rows_per_cycle = 10'000;
constexpr std::int64_t cents_per_cycle = 50'005'000;

void require(bool condition, std::string_view message) {
  if (!condition)
    throw std::runtime_error(std::string(message));
}

const std::string &string(const json &value, std::string_view key) {
  return value.at(key).get_ref<const std::string &>();
}

std::int64_t integer(const json &value, std::string_view key) {
  const auto &field = value.at(key);
  require(field.is_number_integer() &&
              (!field.is_number_unsigned() ||
               field.get<std::uint64_t>() <=
                   std::numeric_limits<std::int64_t>::max()),
          "Non-integral or out-of-range field: " + std::string(key));
  return field.get<std::int64_t>();
}

std::int64_t snapshot_id(const json &snapshot) {
  const auto id = integer(snapshot, "snapshot_id");
  require(id > 0, "Expected a positive integral snapshot ID");
  return id;
}

bool flag(const json &value, std::string_view key) {
  return value.at(key).get<bool>();
}

bool digits(std::string_view value, std::string_view allowed) {
  return !value.empty() && value.find_first_not_of(allowed) == value.npos;
}

std::string uuid_key(std::string_view id) {
  require(id.size() == 36, "Expected a canonical case/table UUID");
  std::string key;
  for (const auto length : {8, 4, 4, 4, 12}) {
    const auto group = id.substr(0, length);
    require(digits(group, "0123456789abcdef"), "Noncanonical case/table UUID");
    key.append(group);
    id.remove_prefix(length);
    if (!id.empty()) {
      require(id.front() == '-', "Noncanonical case/table UUID");
      id.remove_prefix(1);
    }
  }
  return key;
}

std::string read_file(const fs::path &path) {
  require(fs::is_regular_file(fs::symlink_status(path)),
          "Missing or non-regular evidence: " + path.string());
  const auto size = fs::file_size(path);
  require(size <= 1024 * 1024, "Evidence exceeds 1 MiB: " + path.string());
  std::string data(size, '\0');
  std::ifstream stream(path, std::ios::binary);
  require(stream.read(data.data(), static_cast<std::streamsize>(data.size())) &&
              stream.peek() == std::ifstream::traits_type::eof() &&
              !stream.bad(),
          "Could not read complete evidence: " + path.string());
  return data;
}

json load(const fs::path &path) { return json::parse(read_file(path)); }

fs::path real_directory(const fs::path &path) {
  require(fs::is_directory(fs::symlink_status(path)),
          "Missing or linked evidence directory: " + path.string());
  return path;
}

struct CloseWitness {
  std::string_view prefix;
  using Request = std::pair<std::string, std::string>;
  std::map<Request, std::int64_t> earliest_intents;
  std::vector<std::string> closed;

  void add(const json &event) {
    const auto &action = string(event, "action");
    if (action != "manifest-connection-close-intent" &&
        action != "manifest-connection-closed")
      return;
    if (event.contains("error") && !event.at("error").is_null() &&
        !string(event, "error").empty())
      return;
    const auto at = integer(event, "ns");
    const auto &uri = string(event, "request_uri");
    const auto &host = string(event, "signed_host");
    const auto path = std::string_view(uri).substr(0, uri.find('?'));
    require(path.starts_with(prefix) && path.ends_with(".avro") &&
                string(event, "method") == "GET" && at > 0 && !host.empty(),
            "Invalid data-manifest connection-close witness");
    const auto name = path.substr(prefix.size());
    require(!name.starts_with("snap-") &&
                name.find_first_of("/%\\#\r\n") == name.npos,
            "Connection-close witness is outside the owned data manifests");
    Request request{uri, host};
    if (action == "manifest-connection-close-intent") {
      auto [entry, inserted] =
          earliest_intents.try_emplace(std::move(request), at);
      if (!inserted && at < entry->second)
        entry->second = at;
    } else {
      const auto intent = earliest_intents.find(request);
      require(intent != earliest_intents.end() && intent->second <= at,
              "Connection-close witness lacks a preceding intent");
      closed.emplace_back(path);
    }
  }
};

std::vector<std::string> closed_paths(std::string_view journal,
                                      std::string_view prefix) {
  require(journal.ends_with('\n'), "Empty or torn request witness");
  CloseWitness witness{prefix, {}, {}};
  while (!journal.empty()) {
    const auto end = journal.find('\n');
    witness.add(json::parse(journal.substr(0, end)));
    journal.remove_prefix(end + 1);
  }
  return witness.closed;
}

std::vector<std::string> closed_requests(const json &requests,
                                         std::string_view prefix) {
  require(requests.is_array(), "Requests must be an array");
  CloseWitness witness{prefix, {}, {}};
  for (const auto &request : requests)
    witness.add(request);
  return witness.closed;
}

json decision(Outcome outcome) {
  json result{{"passed", outcome != Outcome::native_abort},
              {"native_query_passed", outcome == Outcome::healthy},
              {"backend_contract_passed", outcome != Outcome::native_abort}};
  if (outcome == Outcome::native_abort)
    result["reproduced_native_abort"] = true;
  if (outcome == Outcome::handled_error)
    result["expected_sql_error"] = true;
  return result;
}

std::string matching_stderr(const fs::path &processes, std::string_view mode,
                            std::string_view run, const json &exit,
                            const json &snapshot) {
  fs::path found;
  for (const auto &entry : fs::directory_iterator(real_directory(processes))) {
    const auto directory = real_directory(entry.path());
    const auto launch = load(directory / "launch.json");
    if (string(launch, "role") != "manifest-" + std::string(mode))
      continue;
    require(found.empty(), "More than one process matches the probe mode");
    require(integer(launch.at("extra"), "RECOVERY_PROBE_SNAPSHOT") > 0,
            "Expected a positive integral launch snapshot ID");
    require(
        string(launch, "run_id") == run &&
            string(launch, "invocation") == directory.filename().string() &&
            launch.at("extra") ==
                json{{"RECOVERY_MANIFEST_MODE", mode},
                     {"RECOVERY_PROBE_METADATA",
                      snapshot.at("metadata_location")},
                     {"RECOVERY_PROBE_SNAPSHOT", snapshot.at("snapshot_id")},
                     {"RECOVERY_PROBE_TABLE_UUID", snapshot.at("table_uuid")}},
        "Process launch does not match the saved snapshot and mode");
    require(load(directory / "ended.json") == exit && !flag(exit, "forced") &&
                !flag(exit, "aborted"),
            "Process exit differs from the saved lane");
    for (const auto &observation : fs::directory_iterator(directory)) {
      if (!observation.path().filename().string().starts_with("observation-"))
        continue;
      const auto directory = real_directory(observation.path());
      const auto state = load(directory / "state.json");
      if (state.at("id") != exit.at("id") ||
          state.at("state") != exit.at("state"))
        continue;
      require(found.empty(), "Ambiguous native process observation");
      require(state.at("image_id") == exit.at("image_id") &&
                  state.at("restart_count") == exit.at("restart_count") &&
                  integer(load(directory / "logs-command.json"), "exit_code") ==
                      0,
              "Process observation differs or its logs were unavailable");
      found = directory / "stderr.log";
    }
    require(!found.empty(), "Missing matching native process observation");
  }
  require(!found.empty(), "Missing native process for saved mode");
  return read_file(found);
}

} // namespace

namespace {
Outcome assess_closed(std::string_view mode, const json &state,
                      const json &report,
                      const std::vector<std::string> &closed,
                      std::string_view stderr_log, std::int64_t rows) {
  require(!flag(state, "Running") && integer(state, "Pid") == 0 &&
              !flag(state, "OOMKilled"),
          "Probe is unfenced or OOM-killed");
  require(rows > 0 && rows % rows_per_cycle == 0 &&
              rows / rows_per_cycle <=
                  std::numeric_limits<std::int64_t>::max() / cents_per_cycle,
          "Row count is unaligned or would overflow the amount oracle");
  const auto exit = integer(state, "ExitCode");
  const bool abort = stderr_log.find("SIGABRT") != stderr_log.npos;
  if (mode == healthy) {
    require(exit == 0 && !report.is_null() && flag(report, "passed") &&
                integer(report, "dropped_requests") == 0 && closed.empty() &&
                !abort && integer(report, "rows") == rows &&
                integer(report, "amount_sum") ==
                    rows / rows_per_cycle * cents_per_cycle,
            "Healthy manifest read/checksum failed");
    return Outcome::healthy;
  }

  require(mode == fault && !closed.empty(),
          "Missing fault or data-manifest closure");
  if (exit == 2 && report.is_null() && abort &&
      stderr_log.find(native_error) != stderr_log.npos)
    return Outcome::native_abort;

  require(exit == 1 && !report.is_null() && !flag(report, "passed") &&
              integer(report, "dropped_requests") > 0 && !abort,
          "Fault produced an unexpected native exit or result");
  const auto &error = string(report, "error");
  require(error.find(native_error) != error.npos &&
              std::ranges::any_of(closed,
                                  [&error](const auto &path) {
                                    return error.find(path) != error.npos;
                                  }),
          "SQL error does not name a witnessed connection closure");
  return Outcome::handled_error;
}

} // namespace

Outcome assess_probe(std::string_view mode, const json &state,
                     const json &report, std::string_view journal,
                     std::string_view stderr_log, std::int64_t rows,
                     std::string_view metadata_prefix) {
  return assess_closed(mode, state, report,
                       closed_paths(journal, metadata_prefix), stderr_log,
                       rows);
}

json score_observation(const json &observation) {
  require(observation.contains("journal") != observation.contains("requests"),
          "Select exactly one request representation");
  const auto &mode = string(observation, "mode");
  const auto &prefix = string(observation, "metadata_prefix");
  const auto closed = observation.contains("journal")
                          ? closed_paths(string(observation, "journal"), prefix)
                          : closed_requests(observation.at("requests"), prefix);
  return decision(assess_closed(
      mode, observation.at("state"), observation.at("report"), closed,
      string(observation, "stderr"), integer(observation, "rows")));
}

json replay_case(const fs::path &path) {
  const auto case_dir =
      real_directory(path.filename().empty() ? path.parent_path() : path);
  const auto run = case_dir.filename().string();
  const auto invocation = load(case_dir / "invocation.json");
  const auto archived = load(case_dir / "result.json");
  const auto &snapshot = invocation.at("snapshot");
  const auto &table = string(snapshot, "table_uuid");
  uuid_key(table);
  const auto prefix =
      "/warehouse/lab/recovery_" + uuid_key(run) + "-" + table + "/metadata/";
  const auto metadata = std::string_view(string(snapshot, "metadata_location"));
  const auto key_prefix = "s3:/" + prefix;
  require(metadata.starts_with(key_prefix) &&
              metadata.ends_with(".metadata.json") &&
              metadata.substr(key_prefix.size()).find_first_of("/%\\?#\r\n") ==
                  metadata.npos &&
              snapshot_id(snapshot) > 0,
          "Invocation snapshot is outside the exact owned table");
  const auto engine = "v" + string(invocation, "engine");
  const auto rows = integer(invocation, "known_rows");
  const std::array modes{healthy, fault};
  const auto &lanes = archived.at("results");
  require(
      lanes.is_array() && lanes.size() == modes.size() &&
          archived.at("error").is_null() &&
          archived.at("cleanup_errors") == json::array(),
      "Replay requires a complete, normally observed pair of probe outcomes");

  json results = json::array();
  for (std::size_t i = 0; i < modes.size(); ++i) {
    const auto mode = modes[i];
    const auto &lane = lanes.at(i);
    const auto &relative = string(lane, "probe");
    const auto stem = "recovery-" + run + "/manifest-probe-";
    require(lane.at("mode") == mode && lane.at("engine") == engine &&
                relative.starts_with(stem) &&
                digits(std::string_view(relative).substr(stem.size()),
                       "0123456789"),
            "Saved lane mode, engine or probe directory differs");
    const auto workload = real_directory(case_dir / ("recovery-" + run));
    const auto probe = real_directory(workload / fs::path(relative).filename());
    const auto started = load(probe / "started.json");
    snapshot_id(started.at("snapshot"));
    require(load(probe / "native-version.json") ==
                    json{{"native_engine_version", engine}} &&
                started.at("run_id") == run && started.at("mode") == mode &&
                started.at("snapshot") == snapshot,
            "Native start evidence differs from the invocation");
    json report;
    if (fs::symlink_status(probe / "result.json").type() !=
        fs::file_type::not_found) {
      report = load(probe / "result.json");
      snapshot_id(report.at("snapshot"));
      require(report.at("run_id") == run && report.at("mode") == mode &&
                  report.at("config_sha256") == started.at("config_sha256") &&
                  report.at("snapshot") == snapshot &&
                  report.at("native_engine_version") == engine,
              "Native result differs from the recorded start");
    }
    const auto &exit = lane.at("native_exit");
    const auto outcome = assess_probe(
        mode, exit.at("state"), report, read_file(probe / "requests.jsonl"),
        matching_stderr(case_dir / "processes", mode, run, exit, snapshot),
        rows, prefix);
    auto result = decision(outcome);
    for (const auto key :
         {"passed", "native_query_passed", "backend_contract_passed",
          "reproduced_native_abort", "expected_sql_error"}) {
      require(lane.contains(key) == result.contains(key) &&
                  (!result.contains(key) || lane.at(key) == result.at(key)),
              "Replayed decision differs from archived lane: " +
                  std::string(key));
    }
    result["mode"] = mode;
    results.push_back(std::move(result));
  }

  const bool passed = flag(results[0], "passed") && flag(results[1], "passed");
  const bool reproduced_abort = results[1].contains("reproduced_native_abort");
  require(flag(archived, "passed") == passed &&
              flag(archived, "reproduced_native_abort") == reproduced_abort,
          "Replayed verdict differs from the archived verdict");
  return json{{"engine", engine},
              {"known_rows", rows},
              {"snapshot_id", snapshot.at("snapshot_id")},
              {"passed", passed},
              {"reproduced_native_abort", reproduced_abort},
              {"results", std::move(results)}};
}

} // namespace manifest
