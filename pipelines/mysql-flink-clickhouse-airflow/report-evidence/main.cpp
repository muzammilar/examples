#include <algorithm>
#include <cmath>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <iterator>
#include <limits>
#include <map>
#include <nlohmann/json.hpp>
#include <set>
#include <stdexcept>
#include <string_view>
#include <utility>
#include <vector>

namespace {
namespace fs = std::filesystem;
using nlohmann::json;

void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}

fs::path owned(const fs::path &path, const fs::path &root) {
  const auto relative = path.lexically_relative(root);
  require(!relative.empty() && path == path.lexically_normal() &&
              std::ranges::none_of(
                  relative,
                  [](const auto &component) { return component == ".."; }) &&
              path.string().find('\0') == std::string::npos,
          "case evidence is outside its owned results tree");
  for (auto parent = path; parent != root; parent = parent.parent_path())
    require(!fs::is_symlink(fs::symlink_status(parent)),
            "linked case evidence");
  return path;
}

std::ifstream open_evidence(const fs::path &path, const fs::path &root) {
  const auto file = owned(path, root);
  require(fs::is_regular_file(fs::symlink_status(file)),
          "missing or non-regular case evidence");
  std::ifstream input(file, std::ios::binary);
  require(bool(input), "cannot open case evidence");
  return input;
}

json parse(std::string_view raw) {
  require(raw.find('\0') == raw.npos, "NUL in case evidence");
  using Event = json::parse_event_t;
  std::vector<std::set<std::string>> keys;
  return json::parse(raw, [&](int depth, Event event, json &value) {
    require(depth <= 64, "case evidence nesting exceeds the limit");
    if (event == Event::object_start)
      keys.emplace_back();
    else if (event == Event::key)
      require(keys.back().insert(value.get<std::string>()).second,
              "duplicate case evidence key");
    else if (event == Event::object_end)
      keys.pop_back();
    return true;
  });
}

json load(const fs::path &path, const fs::path &root) {
  auto input = open_evidence(path, root);
  const std::string raw{std::istreambuf_iterator<char>(input), {}};
  require(!input.bad(), "cannot read case evidence");
  return parse(raw);
}

double mean(const std::vector<json> &samples) {
  // Combine sorted samples with Neumaier compensation, matching Python 3.13
  // for the floating-point duration samples emitted by the workload.
  double total = 0;
  double lost = 0;
  for (const auto &sample : samples) {
    const auto value = sample.get<double>();
    const auto next = total + value;
    if (sample.is_number_float())
      lost += std::abs(total) >= std::abs(value) ? (total - next) + value
                                                 : (value - next) + total;
    total = next;
  }
  const auto average = (total + lost) / static_cast<double>(samples.size());
  require(std::isfinite(average), "non-finite operation latency");
  return average;
}

json timing(std::vector<json> samples) {
  if (samples.empty())
    return {{"samples", 0}};
  std::stable_sort(
      samples.begin(), samples.end(), [](const auto &left, const auto &right) {
        return left.template get<double>() < right.template get<double>();
      });
  json result{
      {"samples", samples.size()}, {"unit", "ms"}, {"mean", mean(samples)}};
  for (const auto &[key, fraction] :
       {std::pair{"p50", 0.5}, std::pair{"p95", 0.95}, std::pair{"p99", 0.99},
        std::pair{"p999", 0.999}, std::pair{"max", 1.0}}) {
    const auto rank =
        static_cast<std::size_t>(std::ceil(samples.size() * fraction));
    result[key] = samples[std::min(samples.size(), rank) - 1];
  }
  result["scope"] = "One-sweep diagnostic nearest-rank estimates; sparse tails "
                    "are not stable percentiles";
  return result;
}

void add_sample(std::vector<json> &samples, const json &event,
                const char *field) {
  if (const auto value = event.find(field); value != event.end()) {
    require(value->is_number() && std::isfinite(value->get<double>()) &&
                value->get<double>() >= 0.0,
            "invalid operation latency");
    samples.push_back(*value);
  }
}

struct Operations {
  std::vector<json> latency;
  std::vector<json> ages;
  std::map<std::string, std::uint64_t> outcomes;
  std::set<std::string> anchors;
};

json operations(const fs::path &path, const fs::path &results,
                const std::string &run) {
  std::map<std::string, Operations> phases;
  std::size_t acks = 0;
  bool read_ok = false;
  for (const auto *role : {"writer", "reader"}) {
    const auto source = owned(path / (std::string(role) + ".jsonl"), results);
    auto input = open_evidence(source, results);
    for (std::string line; std::getline(input, line);) {
      if (!line.starts_with('{'))
        continue;
      const auto row = parse(line);
      const auto event = row.value("event", "");
      if (std::string_view(role) == "writer"
              ? event != "ack"
              : event != "read" && event != "recent-read")
        continue;
      auto &metrics = phases[event + ":" + row.value("phase", "unknown")];
      const auto result = row.value("result", "ack");
      if (event == "ack") {
        require(row.at("receipt").get<std::string>().starts_with(run + ":"),
                "writer acknowledgement belongs to another run");
        ++acks;
      }
      if (event == "read" && result == "ok")
        read_ok = true;
      ++metrics.outcomes[result];
      add_sample(metrics.latency, row, "duration_ms");
      if (result == "visible") {
        const auto &id = row.at("id");
        require(id.is_string() || id.is_number_integer(),
                "invalid read visibility anchor");
        metrics.anchors.insert(id.dump());
        add_sample(metrics.ages, row, "ack_age_ms");
      }
    }
    require(input.eof() && !input.bad(),
            "cannot read complete operation evidence");
  }
  require(acks >= 5 && read_ok, "missing required live writer/reader activity");
  auto summary = json::object();
  for (auto &[phase, metrics] : phases) {
    auto record =
        json{{"operation_latency", timing(std::move(metrics.latency))},
             {"results", metrics.outcomes}};
    if (!metrics.anchors.empty()) {
      record["sampled_first_visibility_upper_bound"] =
          timing(std::move(metrics.ages));
      record["distinct_anchors"] = metrics.anchors.size();
    }
    summary[phase] = std::move(record);
  }
  return summary;
}

json disk_phases(const fs::path &path, const fs::path &root,
                 const fs::path &results) {
  std::vector<fs::path> files;
  for (const auto &entry : fs::directory_iterator(path)) {
    const auto name = entry.path().filename().string();
    if (name.starts_with("disk-") && name.ends_with(".json"))
      files.push_back(entry.path());
  }
  std::ranges::sort(files);
  auto phases = json::array();
  for (const auto &file : files) {
    const auto measured = load(file, results);
    const auto &volumes = measured.at("volumes");
    require(volumes.is_object(), "expected disk-volume observations");
    std::map<std::string, std::uint64_t> by_role;
    for (const auto &volume : volumes) {
      const auto &allocated = volume.at("allocated_bytes");
      require(allocated.is_number_unsigned(),
              "invalid allocated data byte count");
      auto &total = by_role[volume.at("role").get<std::string>()];
      const auto bytes = allocated.get<std::uint64_t>();
      require(bytes <= std::numeric_limits<std::uint64_t>::max() - total,
              "allocated bytes overflow");
      total += bytes;
    }
    phases.push_back(
        {{"evidence", file.lexically_relative(root).generic_string()},
         {"allocated_data_bytes", measured.at("allocated_data_bytes")},
         {"allocated_bytes_by_role", by_role},
         {"external_journal_logical_bytes",
          measured.at("external_journal_logical_bytes")}});
  }
  return phases;
}

void connector(const json &summary) {
  const auto &status = summary.at("pause").at("status");
  const auto &tasks = status.at("tasks");
  require(status.at("connector").at("state") == "PAUSED" && tasks.is_array() &&
              !tasks.empty() &&
              std::ranges::all_of(tasks,
                                  [](const auto &task) {
                                    return task.at("state") == "PAUSED";
                                  }),
          "The actual paused task was not proved");
}

void case_identity(const fs::path &path, const fs::path &results,
                   const json &fixture, const json &run, const json &kind) {
  require(run.is_string() && path.parent_path() == results / "cases" &&
              path.filename().string() == run.get<std::string>(),
          "case path does not match its requested run");
  const auto identity = load(path / "case.json", results);
  require(fixture.is_string() && identity.at("fixture") == fixture &&
              identity.at("kind") == kind && identity.at("run") == run,
          "case manifest does not match its requested fixture, kind and run");
}

void backfill(json &summary, const fs::path &root, const fs::path &results) {
  const auto &receipt = summary.at("backfill");
  const auto source =
      owned(root / receipt.at("evidence").get<std::string>(), results);
  case_identity(source, results, summary.at("status").at("fixture"),
                receipt.at("signal"), "incremental-backfill");
  require(receipt.at("request_rows_after_retry").dump() == "1",
          "backfill retry did not preserve a single signal");
  const auto notices = load(source / "backfill-notifications.json", results);
  require(notices.is_array(), "invalid Debezium notification history");
  std::map<std::string, std::uint64_t> counts;
  auto selected = json::array();
  for (const auto &notice : notices) {
    const auto type = notice.at("type").get<std::string>();
    ++counts[type];
    if (type == "STARTED" || type == "TABLE_SCAN_COMPLETED" ||
        type == "COMPLETED")
      selected.push_back(notice);
  }
  require(counts.contains("STARTED") && counts.contains("COMPLETED") &&
              std::ranges::any_of(selected,
                                  [](const auto &notice) {
                                    return notice.at("type") ==
                                               "TABLE_SCAN_COMPLETED" &&
                                           notice.at("status") == "SUCCEEDED";
                                  }),
          "incomplete incremental snapshot notification history");
  const auto tasks = load(source / "margin_backfill-tasks.json", results);
  std::set<std::string> task_ids;
  require(tasks.is_array(), "invalid incremental snapshot task evidence");
  for (const auto &task : tasks) {
    require(task.at("state") == "success" &&
                task_ids.insert(task.at("task_id").get<std::string>()).second,
            "incremental snapshot task failed or was duplicated");
  }
  require(task_ids == std::set<std::string>{"observe_native_completion",
                                            "request_incremental_snapshot"},
          "incomplete incremental snapshot tasks");
  summary["backfill_notification_counts"] = counts;
  summary["backfill_notifications"] = std::move(selected);
  summary["backfill_dag_tasks"] = tasks;
}

json case_report(const fs::path &root, const json &request) {
  require(fs::is_directory(root) && fs::canonical(root) == root,
          "report requires its real checkout directory");
  const auto results = owned(root / "results", root);
  const auto relative = request.at("evidence").get<std::string>();
  const auto path = owned(root / relative, results);
  require(path.parent_path() == results / "cases",
          "invalid production case directory");
  const auto status = load(path / "status.json", results);
  const auto kind = status.at("kind");
  require(status.at("passed") == true &&
              status.dump() == request.at("status").dump() &&
              (kind == "read-committed-control" ||
               kind == "connector-lifecycle" || kind == "backfill-recovery" ||
               kind == "worker-recovery"),
          "selected case identity or passing status changed");
  case_identity(path, results, status.at("fixture"), status.at("run"), kind);
  json result{{"status", status},
              {"evidence", path.lexically_relative(root).generic_string()},
              {"operations", json::object()},
              {"executed_source_manifest",
               load(path / "source-manifest.json", results)}};
  if (kind == "read-committed-control") {
    result["isolation"] = load(path / "isolation.json", results);
    return result;
  }
  require(status.at("actor_exit_codes").dump() ==
                  R"({"reader":0,"writer":0})" &&
              status.at("cleanup_errors") == json::array(),
          "case actors did not exit cleanly");
  result["operations"] = operations(path, results, status.at("run"));
  for (const auto *name : {"reconciled", "durability", "compression",
                           "replicas", "disk-settled", "reconciliation-dag"})
    result[name] = load(path / (std::string(name) + ".json"), results);
  result["disk_phases"] = disk_phases(path, root, results);
  for (const auto *name :
       {"pause", "resume", "schema-change", "backfill",
        "initial-snapshot-preserved", "connect-held", "connect-recovery",
        "taskmanager1-held", "taskmanager1-recovery"}) {
    const auto file = owned(path / (std::string(name) + ".json"), results);
    if (fs::exists(file))
      result[name] = load(file, results);
  }
  if (kind == "connector-lifecycle")
    connector(result);
  if (kind == "backfill-recovery")
    backfill(result, root, results);
  return result;
}
} // namespace

int main(int argc, char **argv) {
  try {
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      std::cout << CDC_REPORT_SOURCE_SHA256 << '\n' << std::flush;
      return std::cout ? 0 : 1;
    }
    require(argc == 2, "usage: cdc-report-evidence CHECKOUT < case.json");
    const std::string raw{std::istreambuf_iterator<char>(std::cin), {}};
    require(!std::cin.bad(), "cannot read case request");
    std::cout << case_report(fs::path(argv[1]), parse(raw)).dump() << '\n'
              << std::flush;
    return std::cout ? 0 : 1;
  } catch (const std::exception &error) {
    std::cerr << "cdc-report-evidence: " << error.what() << '\n';
    return 2;
  }
}
