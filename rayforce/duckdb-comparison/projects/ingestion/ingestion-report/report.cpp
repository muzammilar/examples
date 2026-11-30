#include "report.hpp"
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <fstream>
#include <limits>
#include <openssl/evp.h>
#include <set>
#include <stdexcept>
#include <tuple>
#include <vector>

namespace ingestion_report {
std::string_view source_sha256() noexcept { return INGESTION_REPORT_SHA256; }
namespace {
[[noreturn]] void fail(const std::string &message) {
  throw std::runtime_error(message);
}
std::string text(const json &value) {
  if (!value.is_string() || value.get_ref<const std::string &>().empty())
    fail("expected a nonempty string");
  return value.get<std::string>();
}
std::uint64_t integer(const json &value) {
  if (value.is_number_unsigned())
    return value.get<std::uint64_t>();
  if (value.is_number_integer() && value.get<std::int64_t>() >= 0)
    return static_cast<std::uint64_t>(value.get<std::int64_t>());
  fail("expected an exact nonnegative integer");
}
double number(const json &value) {
  if (!value.is_number())
    fail("expected a finite nonnegative measurement");
  const auto result = value.get<double>();
  if (!std::isfinite(result) || result < 0)
    fail("invalid measurement");
  return result;
}
bool hex(const std::string &value, std::size_t length) {
  return value.size() == length &&
         std::all_of(value.begin(), value.end(), [](char c) {
           return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
         });
}
void identifier(const std::string &id) {
  if (!hex(id, 32))
    fail("invalid ingestion run/case ID");
}
void real(const fs::path &path, bool directory) {
  const auto absolute = fs::absolute(path);
  if (absolute.lexically_normal() != absolute)
    fail("noncanonical evidence path");
  for (auto p = absolute; !p.empty(); p = p.parent_path()) {
    if (fs::is_symlink(fs::symlink_status(p)))
      fail("linked evidence/source path");
    if (p == p.root_path())
      break;
  }
  const auto status = fs::symlink_status(absolute);
  if (directory ? !fs::is_directory(status) : !fs::is_regular_file(status))
    fail("missing or non-regular evidence/source: " + path.string());
}
std::vector<std::string> choices(const json &values,
                                 const std::set<std::string> &allowed) {
  if (!values.is_array() || values.empty())
    fail("empty matrix dimension");
  std::vector<std::string> result;
  std::set<std::string> seen;
  for (const auto &value : values) {
    auto s = text(value);
    if (!allowed.contains(s) || !seen.insert(s).second)
      fail("invalid/duplicate matrix dimension");
    result.push_back(std::move(s));
  }
  return result;
}
struct Matrix {
  std::vector<std::string> methods, languages;
  std::vector<std::uint64_t> batches;
  std::uint64_t trials;
};
Matrix matrix(const json &setup) {
  Matrix m{choices(setup.at("methods"), {"query", "native", "columnar"}),
           choices(setup.at("languages"), {"python", "cpp", "rust"}),
           {},
           integer(setup.at("trials"))};
  if (m.trials < 1 || m.trials > 10)
    fail("invalid trial count");
  std::set<std::uint64_t> seen;
  if (!setup.at("batches").is_array() || setup.at("batches").empty())
    fail("empty batches");
  for (const auto &value : setup.at("batches")) {
    const auto n = integer(value);
    if (n < 1 || n > 10000 || !seen.insert(n).second)
      fail("invalid/duplicate batch size");
    m.batches.push_back(n);
  }
  return m;
}
using Cell = std::tuple<std::string, std::uint64_t, std::string, std::string,
                        std::uint64_t>;
void complete(const Matrix &m, const json &cases) {
  if (!cases.is_array())
    fail("expected matrix case array");
  const auto expected =
      2 * m.methods.size() * m.batches.size() * m.languages.size() * m.trials;
  if (cases.size() != expected)
    fail("missing or unexpected matrix trial");
  std::set<Cell> observed;
  for (const auto &c : cases) {
    Cell key{text(c.at("method")), integer(c.at("batch_size")),
             text(c.at("language")), text(c.at("engine")),
             integer(c.at("trial"))};
    const auto &[method, batch, language, engine, trial] = key;
    if (std::find(m.methods.begin(), m.methods.end(), method) ==
            m.methods.end() ||
        std::find(m.batches.begin(), m.batches.end(), batch) ==
            m.batches.end() ||
        std::find(m.languages.begin(), m.languages.end(), language) ==
            m.languages.end() ||
        (engine != "rayforce" && engine != "duckdb") || trial < 1 ||
        trial > m.trials)
      fail("unexpected matrix trial");
    if (!observed.insert(key).second)
      fail("missing or duplicate matrix trial");
  }
}
json median(std::vector<json> values) {
  std::sort(values.begin(), values.end(),
            [](const json &a, const json &b) { return number(a) < number(b); });
  const auto n = values.size();
  if (n % 2)
    return values[n / 2];
  const auto result = (number(values[n / 2 - 1]) + number(values[n / 2])) / 2;
  if (!std::isfinite(result))
    fail("median measurement overflow");
  return result;
}
struct Run {
  json setup, report;
  Matrix dimensions;
};
Run load(const fs::path &owner, const std::string &id) {
  identifier(id);
  const auto root = owner / "results/ingestion" / id;
  real(root, true);
  for (const auto &entry : fs::directory_iterator(root)) {
    if (entry.is_symlink())
      fail("linked ingestion evidence");
    if (entry.is_directory() &&
        fs::symlink_status(entry.path() / "failure.json").type() !=
            fs::file_type::not_found)
      fail("run contains an unqualified failed case");
  }
  auto setup = parse(read(root / "setup.json"));
  auto report = parse(read(root / "result.json"));
  if (report.at("passed") != true)
    fail("run is incomplete or failed");
  auto dimensions = matrix(setup);
  complete(dimensions, report.at("cases"));
  return {std::move(setup), std::move(report), std::move(dimensions)};
}
std::uint64_t add(std::uint64_t a, std::uint64_t b) {
  if (b > std::numeric_limits<std::uint64_t>::max() - a)
    fail("receipt counter overflow");
  return a + b;
}
struct Budget {
  std::string image;
  double cpus = 0;
  bool operator==(const Budget &) const = default;
};
Budget admit(const Run &run) {
  const auto &setup = run.setup;
  const auto threads = integer(setup.at("threads"));
  const auto rows = integer(setup.at("mutation_rows"));
  if (threads < 1 || threads > 4 || rows < 1)
    fail("invalid ingestion budget/input");
  const auto &expected = setup.at("expected_export");
  if (!hex(text(expected.at("sha256")), 64) ||
      integer(expected.at("rows")) !=
          add(integer(setup.at("fixture").at("rows")), rows))
    fail("invalid expected full-body export");
  std::set<std::string> ids;
  Budget budget;
  for (const auto &c : run.report.at("cases")) {
    const auto id = text(c.at("case"));
    identifier(id);
    if (!ids.insert(id).second)
      fail("duplicate case identity");
    const auto &native = c.at("native");
    const auto current = text(native.at("image"));
    if (!current.starts_with("sha256:") || !hex(current.substr(7), 64))
      fail("invalid executable image identity");
    const auto cpus = number(native.at("cpus"));
    if (budget.image.empty())
      budget = {current, cpus};
    if (budget.image != current || budget.cpus != cpus || cpus < 1 || cpus > 4 ||
        integer(native.at("memory_limit_bytes")) != 4ULL * 1024 * 1024 * 1024 ||
        native.at("language") != c.at("language") ||
        native.at("engine") != c.at("engine") ||
        integer(native.at("trial")) != integer(c.at("trial")) ||
        native.at("sampled_resources").at("available") != true)
      fail("competing trials have different images/resource budgets or "
           "unavailable samples");
    const auto &snapshot = c.at("snapshot");
    if (snapshot.at("sha256") != expected.at("sha256") ||
        integer(snapshot.at("bytes")) != integer(expected.at("bytes")) ||
        integer(snapshot.at("verified_rows")) != integer(expected.at("rows")) ||
        integer(c.at("writes").at("acknowledged_rows")) != rows)
      fail("snapshot/ACK oracle does not match");
    const auto &phases = c.at("phases");
    const auto rejection =
        c.at("method") == "columnar" ? "reject-columnar" : "reject-append";
    if (integer(phases.at(rejection).at("operations")) != 4 ||
        integer(phases.at("probe").at("operations")) != 3 ||
        integer(phases.at("export").at("operations")) != 1)
      fail("missing native rejection, point-probe or export qualification");
  }
  return budget;
}
const char *limits =
    "Single-writer in-memory timing comparison, not sustained capacity or "
    "durability. Rayforce typed path uses public C vector/table/environment "
    "APIs plus constant Rayfall dispatch; DuckDB Appender paths flush each "
    "requested batch before ACK. DuckDB transaction/MVCC work remains enabled; "
    "Rayforce environment mutation does not establish equivalent SQL "
    "isolation. Prepared SQL is not evaluated here; measured paths are listed "
    "in setup.methods. Host gzip is verification-snapshot compressibility, not "
    "native engine compression. CPU/memory cover import, writes, probes and "
    "export; phase/window costs are separate. Docker daemon/VM overhead and "
    "controller average RSS are not measured.";
} // namespace
std::string digest(std::string_view bytes) {
  unsigned char hash[EVP_MAX_MD_SIZE];
  unsigned length = 0;
  if (EVP_Digest(bytes.data(), bytes.size(), hash, &length, EVP_sha256(),
                 nullptr) != 1)
    fail("SHA256 failed");
  const char *digits = "0123456789abcdef";
  std::string result;
  for (unsigned i = 0; i < length; ++i) {
    result += digits[hash[i] >> 4];
    result += digits[hash[i] & 15];
  }
  return result;
}
std::string read(const fs::path &path) {
  real(path, false);
  std::ifstream input(path, std::ios::binary);
  std::string bytes;
  char block[65536];
  while (input.read(block, sizeof block) || input.gcount()) {
    if (bytes.size() + static_cast<std::size_t>(input.gcount()) >
        64 * 1024 * 1024)
      fail("input exceeds 64 MiB");
    bytes.append(block, static_cast<std::size_t>(input.gcount()));
  }
  if (!input.eof() || input.bad())
    fail("input read failed: " + path.string());
  return bytes;
}
json parse(const std::string &bytes) {
  if (bytes.find('\0') != bytes.npos)
    fail("NUL in JSON input");
  std::vector<std::set<std::string>> keys;
  return json::parse(
      bytes, [&](int depth, json::parse_event_t event, json &value) {
        if (depth > 64)
          fail("JSON nesting exceeds 64");
        if (event == json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == json::parse_event_t::key &&
                 !keys.back().insert(value.get<std::string>()).second)
          fail("duplicate JSON key");
        else if (event == json::parse_event_t::object_end)
          keys.pop_back();
        return true;
      });
}
void check_sources(const fs::path &owner) {
  real(owner, true);
  const auto root = owner / "projects/ingestion/ingestion-report";
  std::string manifest;
  for (const auto *name :
       {"CMakeLists.txt", "main.cpp", "report.cpp", "report.hpp"})
    manifest += std::string(name) + ":" + digest(read(root / name)) + "\n";
  if (digest(manifest) != source_sha256())
    fail("ingestion reporter is stale; run make build-report-json");
}
json summarize(const json &setup, const json &cases) {
  const auto m = matrix(setup);
  complete(m, cases);
  if (m.trials < 2)
    fail("summary requires at least two trials");
  json output = json::array();
  for (const auto &method : m.methods)
    for (auto batch : m.batches)
      for (const auto &language : m.languages)
        for (const auto *engine : {"rayforce", "duckdb"}) {
          std::vector<const json *> group;
          for (const auto &c : cases)
            if (c.at("method") == method &&
                integer(c.at("batch_size")) == batch &&
                c.at("language") == language && c.at("engine") == engine)
              group.push_back(&c);
          json summary{{"method", method},
                       {"batch_size", batch},
                       {"language", language},
                       {"engine", engine}};
          const auto sample = [&](auto project) {
            std::vector<json> values;
            for (const auto *c : group) {
              auto value = project(*c);
              number(value);
              values.push_back(std::move(value));
            }
            return values;
          };
          auto rates = sample([](const json &c) {
            return c.at("writes").at("rows_per_second");
          });
          std::sort(rates.begin(), rates.end(),
                    [](const auto &a, const auto &b) {
                      return number(a) < number(b);
                    });
          const auto quartile = [&](std::size_t i) {
            const auto position = i * (rates.size() - 1);
            const auto low = position / 4, remainder = position % 4;
            return (number(rates[low]) * static_cast<double>(4 - remainder) +
                    number(rates[low + 1]) * static_cast<double>(remainder)) /
                   4;
          };
          summary["median_rows_per_second"] = median(rates);
          summary["min_rows_per_second"] = rates.front();
          summary["max_rows_per_second"] = rates.back();
          summary["iqr_rows_per_second"] = quartile(3) - quartile(1);
          for (const auto *name :
               {"request_p50_ms", "request_p99_ms", "window_cpu_seconds"}) {
            const auto key = std::string(name) == "window_cpu_seconds"
                                 ? "median_ingestion_cpu_seconds"
                                 : "median_" + std::string(name);
            summary[key] = median(
                sample([&](const json &c) { return c.at("writes").at(name); }));
          }
          for (const auto *name :
               {"cgroup_cpu_seconds", "cpu_utilization_percent_one_core_100"}) {
            const auto key = std::string(name) == "cgroup_cpu_seconds"
                                 ? "median_cpu_core_seconds"
                                 : "median_" + std::string(name);
            summary[key] = median(
                sample([&](const json &c) { return c.at("native").at(name); }));
          }
          for (const auto *phase : {"load", "export"})
            summary["median_" +
                    std::string(phase == std::string_view("load") ? "import"
                                                                  : phase) +
                    "_ms"] = median(sample([&](const json &c) -> json {
              return number(c.at("phases").at(phase).at("wall_seconds")) * 1000;
            }));
          summary["median_process_peak_rss_mib"] =
              median(sample([](const json &c) -> json {
                return number(c.at("native").at("process_peak_rss_kib")) / 1024;
              }));
          summary["median_charged_memory_mean_mib"] =
              median(sample([](const json &c) -> json {
                return number(c.at("native")
                                  .at("sampled_resources")
                                  .at("sampled_mean_charged_memory_bytes")) /
                       1048576;
              }));
          summary["median_cgroup_peak_memory_mib"] =
              median(sample([](const json &c) -> json {
                return number(c.at("native").at("cgroup_peak_memory_bytes")) /
                       1048576;
              }));
          output.push_back(std::move(summary));
        }
  return output;
}
json publish(const fs::path &owner, const std::string &benchmark,
             const std::string &correctness) {
  const auto measured = load(owner, benchmark),
             checked = load(owner, correctness);
  if (measured.dimensions.trials < 3)
    fail("comparison requires at least three trials");
  const auto &fixture = measured.setup.at("fixture"),
             &reference = checked.setup.at("fixture");
  for (const auto *name : {"trades.csv", "customers.csv", "expected.json"}) {
    const auto hash = text(fixture.at("sha256").at(name));
    if (!hex(hash, 64) || reference.at("sha256").at(name) != hash)
      fail("comparison requires the same correctness fixture");
  }
  if (fixture.at("sha256") != reference.at("sha256") ||
      integer(fixture.at("rows")) != integer(reference.at("rows")) ||
      integer(fixture.at("customers")) != integer(reference.at("customers")))
    fail("fixture dimensions differ");
  for (const auto *dimension : {"methods", "batches", "languages"})
    for (const auto &value : measured.setup.at(dimension))
      if (std::find(checked.setup.at(dimension).begin(),
                    checked.setup.at(dimension).end(),
                    value) == checked.setup.at(dimension).end())
        fail("correctness does not cover the measured paths/batches/languages");
  if (admit(measured) != admit(checked) ||
      integer(measured.setup.at("threads")) !=
          integer(checked.setup.at("threads")))
    fail("competing trials have different images/resource budgets");
  json correctness_summary{{"run_id", correctness},
                           {"passed_cells", checked.report.at("cases").size()},
                           {"new_rows", 0},
                           {"full_snapshot_rows", 0},
                           {"native_argument_rejections", 0}};
  std::uint64_t rows = 0, snapshots = 0, rejections = 0;
  for (const auto &c : checked.report.at("cases")) {
    rows = add(rows, integer(c.at("writes").at("acknowledged_rows")));
    snapshots = add(snapshots, integer(c.at("snapshot").at("verified_rows")));
    for (const auto *phase : {"reject-append", "reject-columnar"})
      if (c.at("phases").contains(phase))
        rejections =
            add(rejections, integer(c.at("phases").at(phase).at("operations")));
  }
  correctness_summary["new_rows"] = rows;
  correctness_summary["full_snapshot_rows"] = snapshots;
  correctness_summary["native_argument_rejections"] = rejections;
  auto setup = measured.setup;
  const auto info = setup.at("docker_info");
  setup.erase("docker_info");
  json environment;
  for (const auto *key : {"Architecture", "NCPU", "MemTotal", "KernelVersion",
                          "ServerVersion", "OperatingSystem"})
    environment[key] = info.at(key);
  return {{"format_version", 1},
          {"run_id", benchmark},
          {"date_utc", measured.setup.at("date_utc")},
          {"setup", setup},
          {"environment", environment},
          {"correctness", correctness_summary},
          {"summaries", summarize(measured.setup, measured.report.at("cases"))},
          {"cases", measured.report.at("cases")},
          {"controller", measured.report.at("controller")},
          {"limits", limits}};
}
} // namespace ingestion_report
