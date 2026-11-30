#include "docker-counter-source/evidence.hpp"
#include "docker-counter-source/resources.hpp"
#include "report.hpp"
#include <algorithm>
#include <cmath>
#include <fstream>
#include <iomanip>
#include <map>
#include <openssl/evp.h>
#include <set>
#include <sstream>

namespace qualification {
namespace {
using nlohmann::json;
namespace fs = std::filesystem;
using recovery_report::detail::count;
using recovery_report::detail::require;

// These archives contain local logs, not arbitrary remote input. Bound each
// file nevertheless, and attest the exact bytes decoded rather than reopening
// to hash.
struct Evidence {
  fs::path root;
  json artifacts = json::object();
  std::string bytes(const fs::path &path) {
    const auto owned = recovery_report::detail::owned(path, root);
    std::ifstream input(owned, std::ios::binary);
    require(bool(input), "cannot read HTTP evidence");
    std::string body;
    char block[65536];
    while (input.read(block, sizeof block) || input.gcount()) {
      require(body.size() + input.gcount() <= 64 * 1024 * 1024,
              "HTTP evidence exceeds 64 MiB");
      body.append(block, input.gcount());
    }
    require(input.eof() && !input.bad(), "HTTP evidence read failed");
    unsigned char hash[EVP_MAX_MD_SIZE];
    unsigned length = 0;
    require(EVP_Digest(body.data(), body.size(), hash, &length, EVP_sha256(),
                       nullptr) == 1,
            "HTTP evidence hash failed");
    std::ostringstream digest;
    digest << std::hex << std::setfill('0');
    for (unsigned i = 0; i < length; ++i)
      digest << std::setw(2) << unsigned(hash[i]);
    const auto key = owned.lexically_relative(root).generic_string();
    if (artifacts.contains(key))
      require(artifacts.at(key) == digest.str(),
              "HTTP evidence changed between reads");
    artifacts[key] = digest.str();
    require(body.find('\0') == std::string::npos, "raw NUL in HTTP evidence");
    return body;
  }
  json load(const fs::path &path) { return json::parse(bytes(path)); }
  json rows(const fs::path &path, bool strict = false) {
    const auto body = bytes(path);
    require(body.empty() || body.back() == '\n', "truncated HTTP journal");
    json result = json::array();
    std::istringstream input(body);
    std::string line;
    while (std::getline(input, line)) {
      if (line.empty()) {
        require(!strict, "empty timed HTTP journal row");
        continue;
      }
      if (!strict && line.front() != '{')
        continue;
      require(line.size() <= 1024 * 1024, "oversized HTTP journal row");
      auto row = json::parse(line);
      require(row.is_object(), "HTTP journal row is not an object");
      result.push_back(std::move(row));
    }
    return result;
  }
};
double number(const json &value) {
  require(value.is_number(), "HTTP metric is not numeric");
  const double result = value.get<double>();
  require(std::isfinite(result) && result >= 0, "invalid HTTP metric");
  return result;
}
std::vector<double> rates(const json &trials, std::string_view backend,
                          std::string_view operation) {
  std::vector<double> values;
  for (const auto &trial : trials)
    if (trial.at("backend") == backend)
      values.push_back(number(trial.at(operation).at("operations_per_s")));
  require(values.size() == 3, "expected three paired HTTP repeats");
  std::sort(values.begin(), values.end());
  return values;
}
json aggregate(const json &trials, bool iqr) {
  json result = json::object();
  for (const auto backend : {"fuse", "http"})
    for (const auto operation : {"write", "read"}) {
      auto v = rates(trials, backend, operation);
      json row{{"median", v[1]}, {"min", v[0]}, {"max", v[2]}};
      // statistics.quantiles(n=4, method="inclusive") for exactly three cells.
      if (iqr) {
        const double spread = (v[1] + v[2]) / 2 - (v[0] + v[1]) / 2;
        require(std::isfinite(spread), "HTTP IQR outside finite range");
        row["iqr"] = spread;
      }
      result[backend][std::string(operation) + "_operations_per_s"] = row;
    }
  return result;
}
void equivalent(const json &actual, const json &expected) {
  require(actual.is_object() && actual.size() == expected.size(),
          "HTTP summary fields changed");
  for (auto it = expected.begin(); it != expected.end(); ++it) {
    const auto &value = actual.at(it.key());
    if (it.value().is_number_float()) {
      const auto a = number(value), b = number(it.value());
      require(std::abs(a - b) <= 1e-12 * std::abs(b),
              "HTTP timing summary differs from journal");
    } else
      require(count(value) == count(it.value()), "HTTP summary count changed");
  }
}
json cgroup(const json &row) {
  std::map<std::string, std::vector<std::string>> sections;
  std::string name, line;
  std::istringstream input(row.at("counters").get<std::string>());
  while (std::getline(input, line)) {
    if (line.starts_with("METRIC:")) {
      name = line.substr(7);
      require(!sections.contains(name), "duplicate cgroup section");
      sections[name] = {};
    } else if (!name.empty())
      sections[name].push_back(line);
  }
  auto integer = [](const std::string &text) {
    require(!text.empty() &&
                std::all_of(text.begin(), text.end(),
                            [](char c) { return c >= '0' && c <= '9'; }),
            "invalid cgroup counter");
    std::size_t used;
    auto result = std::stoull(text, &used);
    require(used == text.size(), "invalid cgroup counter");
    return std::uint64_t(result);
  };
  json result{{"cpu", nullptr},
              {"io", nullptr},
              {"peak", nullptr},
              {"cache", nullptr},
              {"error", row.at("measurement_error")}};
  if (!sections["cpu.stat"].empty()) {
    bool found = false;
    for (const auto &entry : sections["cpu.stat"]) {
      std::istringstream fields(entry);
      std::string key, value, extra;
      require(bool(fields >> key >> value) && !(fields >> extra),
              "invalid cpu.stat");
      if (key == "usage_usec") {
        require(!found, "duplicate CPU usage");
        found = true;
        result["cpu"] = integer(value) / 1e6;
      }
    }
    require(found, "missing CPU usage");
  }
  json io = json::object();
  for (const auto &entry : sections["io.stat"]) {
    std::istringstream fields(entry);
    std::string field;
    fields >> field;
    while (fields >> field) {
      const auto equals = field.find('=');
      require(equals != std::string::npos, "invalid io.stat");
      const auto key = field.substr(0, equals);
      auto total = io.value(key, std::uint64_t(0));
      recovery_report::detail::add(total, integer(field.substr(equals + 1)));
      io[key] = total;
    }
  }
  if (!io.empty())
    result["io"] = io;
  for (const auto &[section, target] :
       {std::pair{"memory.peak", "peak"}, std::pair{"cache_bytes", "cache"}})
    if (!sections[section].empty()) {
      std::istringstream fields(sections[section].front());
      std::string first;
      fields >> first;
      result[target] = integer(first);
    }
  return result;
}
} // namespace
std::string_view http_source_sha256() { return REPORT_SOURCE_SHA256; }

nlohmann::json http_metrics(const nlohmann::json &request) {
  if (request.at("mode") == "aggregate") {
    require(request.at("trials").is_array() && request.at("trials").size() == 6,
            "expected six paired HTTP cells");
    return aggregate(request.at("trials"), false);
  }
  require(request.at("mode") == "summarize", "unknown HTTP metric mode");
  const auto n = count(request.at("count"));
  require(n > 0 && n <= 1024, "HTTP count outside workload bounds");
  const auto event = request.at("event").get<std::string>();
  require(request.at("rows").is_array(), "HTTP rows must be an array");
  std::vector<json> values;
  for (const auto &row : request.at("rows")) {
    require(row.is_object(), "HTTP row must be an object");
    if (row.value("event", "") == event) {
      number(row.at("duration_ms"));
      values.push_back(row.at("duration_ms"));
    }
  }
  require(values.size() == n,
          "Expected exactly the declared successful timed operations");
  std::stable_sort(
      values.begin(), values.end(),
      [](const auto &a, const auto &b) { return number(a) < number(b); });
  // Compensated summation matches current Python's sum within float rounding;
  // archived Python versions can differ in their final rate by a few ULPs.
  double sum = 0, correction = 0;
  for (const auto &item : values) {
    const double value = number(item);
    const double next = sum + value;
    correction += std::abs(sum) >= std::abs(value) ? (sum - next) + value
                                                   : (value - next) + sum;
    sum = next;
  }
  sum += correction;
  require(sum > 0 && std::isfinite(sum), "empty HTTP timed interval");
  auto percentile = [&](double q) {
    return values[std::size_t(std::ceil(n * q)) - 1];
  };
  const double rate = n / (sum / 1000);
  require(std::isfinite(rate) && rate > 0, "HTTP rate outside finite range");
  return {{"count", n},
          {"operations_per_s", rate},
          {"p50_ms", percentile(.5)},
          {"p95_ms", percentile(.95)},
          {"p99_ms", percentile(.99)},
          {"max_ms", values.back()}};
}

nlohmann::json http_report(const std::filesystem::path &root,
                           const nlohmann::json &request) {
  const auto base = fs::canonical(root);
  Evidence evidence{base, json::object()};
  auto path = [&](const char *name) {
    const fs::path relative = request.at(name).get<std::string>();
    require(!relative.is_absolute() &&
                relative.lexically_normal() == relative && !relative.empty() &&
                *relative.begin() == "results",
            "HTTP inputs must be explicit owned results paths");
    return base / relative;
  };
  const auto comparison = path("comparison"), fault = path("fault"),
             observer = path("observer"), before = path("before"),
             after = path("after");
  recovery_report::detail::owned(comparison, base, true);
  recovery_report::detail::owned(fault, base, true);
  require(evidence.load(comparison / "status.json").at("passed") == true &&
              evidence.load(fault / "status.json").at("passed") == true,
          "Comparison and failure/recovery must pass before reporting");
  auto result = evidence.load(comparison / "result.json");
  const auto &trials = result.at("trials");
  require(trials.is_array() && trials.size() == 6 &&
              result.at("same_bytes_per_pair") == true &&
              count(result.at("selected_depth")) == 3,
          "incomplete paired HTTP comparison");
  const auto n = count(result.at("files_per_trial"));
  require(n > 0 && n <= 1024 && count(result.at("payload_bytes")) == 262144,
          "unexpected HTTP workload bounds");
  std::set<std::pair<unsigned, std::string>> cells;
  std::map<unsigned, std::string> runs;
  json resources = json::array();
  std::map<std::string, std::string> sources;
  for (const auto &trial : trials) {
    const auto repeat = count(trial.at("repeat"));
    const auto backend = trial.at("backend").get<std::string>();
    require(repeat >= 1 && repeat <= 3 &&
                (backend == "fuse" || backend == "http") &&
                cells.emplace(repeat, backend).second,
            "duplicate or invalid HTTP trial cell");
    const auto run = trial.at("run").get<std::string>();
    require(!run.empty(), "empty HTTP trial run");
    if (runs.contains(repeat))
      require(runs.at(repeat) == run, "unpaired HTTP run");
    else
      runs[repeat] = run;
    const json order = repeat % 2 ? json::array({"fuse", "http"})
                                  : json::array({"http", "fuse"});
    require(trial.at("order") == order, "HTTP trial order changed");
    for (const auto operation : {"write", "read"}) {
      const auto log =
          comparison / ("repeat-" + std::to_string(repeat)) /
          (backend + (std::string_view(operation) == "write" ? "-seed.log"
                                                             : "-read.log"));
      const auto rows = evidence.rows(log, true);
      const std::string event = std::string_view(operation) == "write" ? "ack"
                                : backend == "fuse" ? "body_read"
                                                    : "read";
      std::set<std::uint64_t> sequences;
      bool source = false;
      for (const auto &row : rows) {
        if (row.value("event", "") == "source") {
          const auto sha = row.at("sha256").get<std::string>();
          require(sha.size() == 64 &&
                      std::all_of(sha.begin(), sha.end(),
                                  [](char c) {
                                    return (c >= '0' && c <= '9') ||
                                           (c >= 'a' && c <= 'f');
                                  }),
                  "invalid workload source SHA");
          require(!source, "duplicate workload source event");
          source = true;
          if (sources.contains(backend))
            require(sources.at(backend) == sha,
                    "workload source changed across HTTP trials");
          else
            sources[backend] = sha;
        }
        if (row.value("event", "") == event) {
          require(row.at("run") == run,
                  "timed operation belongs to another run");
          const auto seq = count(row.at("sequence"));
          require(seq < n && sequences.insert(seq).second,
                  "duplicate or out-of-range timed sequence");
        }
      }
      require(source && sequences.size() == n, "incomplete timed HTTP journal");
      equivalent(trial.at(operation), http_metrics({{"mode", "summarize"},
                                                    {"rows", rows},
                                                    {"event", event},
                                                    {"count", n}}));
    }
  }
  std::set<std::string> unique_runs;
  for (const auto &[repeat, run] : runs) {
    (void)repeat;
    require(unique_runs.insert(run).second, "HTTP repeats reuse a run");
  }
  const auto folded = aggregate(trials, false);
  for (const auto backend : {"fuse", "http"})
    for (const auto operation :
         {"write_operations_per_s", "read_operations_per_s"})
      equivalent(result.at("aggregate").at(backend).at(operation),
                 folded.at(backend).at(operation));
  const auto with_iqr = aggregate(trials, true);
  for (const auto backend : {"fuse", "http"})
    for (const auto operation :
         {"write_operations_per_s", "read_operations_per_s"})
      result["aggregate"][backend][operation]["iqr"] =
          with_iqr.at(backend).at(operation).at("iqr");
  // Preserve every process resource event, including diagnostic extra log
  // files.
  std::vector<fs::path> logs;
  for (const auto &cell : fs::directory_iterator(comparison))
    if (cell.path().filename().string().starts_with("repeat-")) {
      recovery_report::detail::owned(cell.path(), base, true);
      for (const auto &entry : fs::directory_iterator(cell.path()))
        if (entry.path().extension() == ".log")
          logs.push_back(entry.path());
    }
  std::sort(logs.begin(), logs.end());
  for (const auto &log : logs) {
    json usage = json::array();
    for (const auto &row : evidence.rows(log))
      if (row.value("event", "") == "resources")
        usage.push_back(row);
    resources.push_back(
        {{"evidence", log.lexically_relative(base).generic_string()},
         {"resources", usage}});
  }
  result["process_resources"] = resources;
  result["fault"] = evidence.load(fault / "result.json");
  result["fault"]["actors"] = json::object();
  for (const auto role : {"writer", "reader"}) {
    json events = json::object(), errors = json::object(), maximum = nullptr;
    for (const auto &row :
         evidence.rows(fault / (std::string(role) + ".log"))) {
      const auto event = row.at("event").get<std::string>();
      events[event] = events.value(event, 0ULL) + 1;
      if (row.contains("error")) {
        const auto error = row.at("error").get<std::string>();
        errors[error] = errors.value(error, 0ULL) + 1;
      }
      if (row.contains("duration_ms")) {
        const auto value = number(row.at("duration_ms"));
        if (maximum.is_null() || value > maximum.get<double>())
          maximum = row.at("duration_ms");
      }
    }
    result["fault"]["actors"][role] = {
        {"events", events}, {"errors", errors}, {"max_operation_ms", maximum}};
  }
  const auto first = evidence.load(before), last = evidence.load(after);
  result["storage_after"] = last.at("volumes");
  result["native_cgroups"] = json::object();
  for (auto it = last.at("native_cgroups").begin();
       it != last.at("native_cgroups").end(); ++it) {
    const auto old = cgroup(first.at("native_cgroups").at(it.key())),
               now = cgroup(it.value());
    json cpu = nullptr, io = nullptr;
    if (!old.at("cpu").is_null() && !now.at("cpu").is_null()) {
      require(now.at("cpu").get<double>() >= old.at("cpu").get<double>(),
              "native CPU counter reset without epoch proof");
      cpu = now.at("cpu").get<double>() - old.at("cpu").get<double>();
    }
    if (!old.at("io").is_null() && !now.at("io").is_null()) {
      io = json::object();
      for (auto counter = now.at("io").begin(); counter != now.at("io").end();
           ++counter) {
        const auto prior = old.at("io").value(counter.key(), std::uint64_t(0)),
                   next = count(counter.value());
        require(next >= prior, "native I/O counter reset without epoch proof");
        io[counter.key()] = next - prior;
      }
    }
    result["native_cgroups"][it.key()] = {
        {"memory_peak_bytes", now.at("peak")},
        {"cache_apparent_bytes", now.at("cache")},
        {"cpu_core_s_delta", cpu},
        {"block_io_delta", io},
        {"collector_error", now.at("error")}};
  }
  evidence.bytes(observer);
  result["docker_resources"] = recovery_report::resources(base, observer);
  result["classification"] =
      "Level-3 bounded access-path diagnostics on recent writes; physical "
      "cache residency unverified";
  for (const auto text :
       {"Native cgroup deltas include all trials, exact readback and "
        "background work in the snapshot window. They are not per-path costs.",
        "Compression/codec comparison unrun: high-entropy bodies, no enabled "
        "workload codec; allocated/logical ratios include RF3, metadata, "
        "volume and cache allocation.",
        "Timed trials verify exact bodies after each write phase and at the "
        "end; no concurrent periodic readback runs inside the timed write "
        "loops. The live writer/reader fault test is separate.",
        "No physical power-loss or independent-host durability claim. Process "
        "loss is distinct from permanent disk or metadata-quorum loss."})
    result["limits"].push_back(text);
  result["provenance"] = {
      {"comparison", comparison.lexically_relative(base).generic_string()},
      {"fault", fault.lexically_relative(base).generic_string()},
      {"observer", observer.lexically_relative(base).generic_string()},
      {"raw_comparison_sha256",
       evidence.artifacts.at((comparison / "result.json")
                                 .lexically_relative(base)
                                 .generic_string())}};
  std::vector<fs::path> fixtures;
  for (const auto &entry : fs::directory_iterator(base / "results/native-http"))
    if (entry.path().filename().string().starts_with("retired-fixture-") &&
        entry.path().extension() == ".json")
      fixtures.push_back(entry.path());
  std::sort(fixtures.begin(), fixtures.end());
  for (const auto &fixture_path : fixtures) {
    const auto fixture = evidence.load(fixture_path);
    const auto parent = fixture.at("parent_fixture").get<std::string>();
    require(!parent.empty() && parent.find_first_not_of("0123456789abcdef") ==
                                   std::string::npos,
            "invalid retired fixture identity");
    const auto receipt = base / "results" / ("destroyed-" + parent + ".json");
    bool matches = true;
    for (const auto &run : unique_runs)
      if (std::find(fixture.at("runs").begin(), fixture.at("runs").end(),
                    run) == fixture.at("runs").end())
        matches = false;
    if (matches && fs::exists(receipt))
      result["cleanup"] = evidence.load(receipt);
  }
  // resources() streams the observer separately; recheck all input hashes
  // before publishing. These are archived disk-source receipts, not old runtime
  // identity.
  const auto artifacts = evidence.artifacts;
  for (auto it = artifacts.begin(); it != artifacts.end(); ++it) {
    evidence.bytes(base / it.key());
    require(evidence.artifacts.at(it.key()) == it.value(),
            "HTTP evidence changed during curation");
  }
  result["provenance"]["native_curator"] = {
      {"source_sha256", REPORT_SOURCE_SHA256},
      {"workload_sources_observed", sources},
      {"artifacts_sha256", artifacts},
      {"scope", "Offline curation of retained bytes; historical controller "
                "identity unknown; native cgroup epochs unavailable"}};
  return result;
}
} // namespace qualification
