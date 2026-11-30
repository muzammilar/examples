#include "report.hpp"
#include <algorithm>
#include <array>
#include <cmath>
#include <fstream>
#include <iomanip>
#include <map>
#include <openssl/evp.h>
#include <set>
#include <sstream>
#include <stdexcept>
#include <tuple>

namespace benchmark_report {
namespace fs = std::filesystem;
using nlohmann::json;
std::string_view source_sha256() noexcept {
  return BENCHMARK_REPORT_SOURCE_SHA256;
}
namespace {
void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
std::uint64_t count(const json &value) {
  require(value.is_number_integer() &&
              (value.is_number_unsigned() || value.get<std::int64_t>() >= 0),
          "invalid publication integer");
  return value.get<std::uint64_t>();
}
double time(const json &value) {
  require(value.is_number(), "invalid trial p50 latency");
  const auto n = value.get<double>();
  require(std::isfinite(n) && n >= 0, "invalid trial p50 latency");
  return n;
}
bool sha256(const std::string &text) {
  return text.size() == 64 &&
         text.find_first_not_of("0123456789abcdef") == text.npos;
}
fs::path owned(const fs::path &path, const fs::path &root) {
  const auto p = fs::absolute(path).lexically_normal();
  const auto relative = p.lexically_relative(root);
  require(!relative.empty() &&
              (*relative.begin() == "results" || *relative.begin() == ".build"),
          "publication input escaped owned results/build space");
  for (auto parent = p;; parent = parent.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(parent)),
            "linked publication input");
    if (parent == parent.root_path())
      break;
  }
  return p;
}
std::string hash(const std::string &body) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
  unsigned length = 0;
  require(EVP_Digest(body.data(), body.size(), bytes.data(), &length,
                     EVP_sha256(), nullptr) == 1,
          "publication digest failed");
  std::ostringstream text;
  text << std::hex << std::setfill('0');
  for (unsigned i = 0; i < length; ++i)
    text << std::setw(2) << unsigned(bytes[i]);
  return text.str();
}
class Inputs {
  fs::path root;
  std::map<fs::path, std::string> hashes;
  std::map<fs::path, std::vector<fs::path>> inventories;
  std::string bytes(const fs::path &path) const {
    const auto p = owned(path, root);
    require(fs::is_regular_file(p), "missing/non-regular publication input");
    std::ifstream stream(p, std::ios::binary);
    require(bool(stream), "cannot read publication input");
    std::string body;
    std::array<char, 65536> block{};
    while (stream.read(block.data(), block.size()) || stream.gcount()) {
      require(body.size() + static_cast<std::size_t>(stream.gcount()) <=
                  32 * 1024 * 1024,
              "publication input exceeds 32 MiB");
      body.append(block.data(), static_cast<std::size_t>(stream.gcount()));
    }
    require(stream.eof() && !stream.bad(), "publication input read failed");
    return body;
  }
  std::vector<fs::path> scan(const fs::path &run) const {
    std::vector<fs::path> paths;
    for (const auto &entry : fs::directory_iterator(run))
      if (entry.path().filename().string().ends_with("-result.json"))
        paths.push_back(owned(entry.path(), root));
    std::sort(paths.begin(), paths.end());
    return paths;
  }

public:
  explicit Inputs(fs::path owner) : root(std::move(owner)) {}
  json get(const fs::path &path) {
    const auto body = bytes(path);
    const auto [it, inserted] = hashes.emplace(path, hash(body));
    require(inserted || it->second == hash(body), "publication inputs changed");
    return json::parse(body);
  }
  std::vector<fs::path> cases(const fs::path &run) {
    const auto paths = scan(run);
    inventories[run] = paths;
    return paths;
  }
  void finish() const {
    for (const auto &[path, digest] : hashes)
      require(hash(bytes(path)) == digest, "publication inputs changed");
    for (const auto &[run, paths] : inventories)
      require(scan(run) == paths, "publication case inventory changed");
  }
};
using Cell = std::pair<std::string, std::string>;
Cell cell(const json &value) {
  const auto language = value.at("language").get<std::string>(),
             engine = value.at("engine").get<std::string>();
  require(std::set<std::string>{"python", "cpp", "rust"}.contains(language) &&
              std::set<std::string>{"rayforce", "duckdb"}.contains(engine),
          "unknown publication cell");
  return {language, engine};
}
} // namespace
json publish(const fs::path &owner, const std::vector<fs::path> &runs) {
  const auto root = fs::absolute(owner).lexically_normal();
  require(runs.size() == 2,
          "publication requires two explicit owned run paths");
  Inputs input(root);
  json profiles = json::array();
  std::set<fs::path> seen_runs;
  bool original_counts = true, original_fixture = true;
  std::set<std::string> fingerprints, images, environments;
  std::set<std::pair<std::uint64_t, std::uint64_t>> dimensions;
  for (const auto &path : runs) {
    const auto run = owned(path, root);
    require(fs::is_directory(run) && seen_runs.insert(run).second,
            "missing or repeated publication run");
    const auto setup = input.get(run / "setup.json");
    const auto trials = count(setup.at("trials")),
               repeats = count(setup.at("repeats"));
    require(trials >= 2 && trials <= 10 && repeats >= 2 && repeats <= 1000,
            "unsupported publication trial/repeat counts");
    original_counts = original_counts && trials == 3 && repeats == 15;
    const auto threads = count(setup.at("threads"));
    require(threads >= 1 && threads <= 4,
            "unsupported publication thread count");
    const auto &hashes = setup.at("fixture").at("sha256");
    require(hashes.is_object(), "missing fixture SHA256 inventory");
    for (const auto key : {"trades.csv", "customers.csv", "expected.json"})
      require(hashes.contains(key) && hashes.at(key).is_string() &&
                  sha256(hashes.at(key).get<std::string>()),
              "missing fixture SHA256 inventory");
    fingerprints.insert(hashes.dump());
    dimensions.emplace(count(setup.at("fixture").at("rows")),
                       count(setup.at("fixture").at("customers")));
    original_fixture = original_fixture &&
                       count(setup.at("fixture").at("rows")) == 2000000 &&
                       count(setup.at("fixture").at("customers")) == 10000;
    json cases = json::array();
    std::map<Cell, std::set<std::uint64_t>> cells;
    for (const auto &file : input.cases(run)) {
      auto value = input.get(file);
      const auto key = cell(value);
      const auto trial = count(value.at("trial"));
      require(trial >= 1 && trial <= trials && cells[key].insert(trial).second,
              "duplicate or unexpected publication trial");
      require(value.at("cpus").is_number() &&
                  value.at("cpus").get<double>() ==
                      static_cast<double>(threads) &&
                  count(value.at("memory_limit_bytes")) ==
                      4ULL * 1024 * 1024 * 1024,
              "report requires equal CPU/thread and four-GiB caps");
      const auto image = value.at("image").get<std::string>();
      require(image.starts_with("sha256:") && sha256(image.substr(7)),
              "missing executable image identity");
      images.insert(image);
      require(value.at("sampled_resources").at("available") == true,
              "resource sampling missing from a reported trial");
      value.erase("records");
      cases.push_back(value);
    }
    require(cells.size() == 6 && cases.size() == 6 * trials,
            "incomplete publication case inventory");
    auto summary = input.get(run / "summary.json");
    require(summary.is_array() && summary.size() == 30,
            "incomplete publication query summary");
    std::set<std::tuple<std::string, std::string, std::string>> summaries;
    for (auto &value : summary) {
      const auto key = cell(value);
      const auto query = value.at("query").get<std::string>();
      require(std::set<std::string>{"totals", "filtered", "symbols",
                                    "customers", "join"}
                      .contains(query) &&
                  summaries.emplace(key.first, key.second, query).second,
              "duplicate or unexpected query summary");
      const auto &samples = value.at("trials");
      require(samples.is_array() && samples.size() == trials,
              "incomplete query trial summary");
      std::set<std::uint64_t> ids;
      std::vector<json> values;
      for (const auto &sample : samples) {
        const auto trial = count(sample.at("trial"));
        require(cells.at(key).contains(trial) && ids.insert(trial).second,
                "duplicate or unexpected query trial");
        time(sample.at("p50_ms"));
        values.push_back(sample.at("p50_ms"));
      }
      std::sort(values.begin(), values.end(),
                [](const json &a, const json &b) { return time(a) < time(b); });
      const auto quartile = [&](std::size_t i) {
        const auto m = (values.size() - 1) * i, j = m / 4, d = m % 4;
        return (time(values.at(j)) * (4 - d) + time(values.at(j + 1)) * d) / 4;
      };
      const auto middle = values.size() / 2;
      const auto median =
          values.size() % 2
              ? time(values.at(middle))
              : (time(values.at(middle - 1)) + time(values.at(middle))) / 2;
      require(time(value.at("median_trial_p50_ms")) == median,
              "query median differs from trial p50 values");
      value["min_trial_p50_ms"] = values.front();
      value["max_trial_p50_ms"] = values.back();
      const auto spread = quartile(3) - quartile(1);
      require(std::isfinite(spread) && spread >= 0, "invalid trial p50 spread");
      value["iqr_trial_p50_ms"] = spread;
    }
    json environment = json::object();
    for (const auto key : {"Architecture", "NCPU", "MemTotal", "KernelVersion",
                           "ServerVersion", "OperatingSystem"})
      environment[key] = setup.at("docker_info").at(key);
    environments.insert(environment.dump());
    profiles.push_back(
        {{"run_id", run.filename().string()},
         {"date_utc", setup.at("date_utc")},
         {"threads", setup.at("threads")},
         {"repeats", setup.at("repeats")},
         {"trials", setup.at("trials")},
         {"fixture", setup.at("fixture")},
         {"environment", environment},
         {"storage", setup.at("storage")},
         {"sources", setup.at("sources")},
         {"source_sha256", setup.at("source_sha256")},
         {"cases", cases},
         {"query_summary", summary},
         {"controller", input.get(run / "controller-resources.json")}});
  }
  require(fingerprints.size() == 1 && dimensions.size() == 1 &&
              images.size() == 1 && environments.size() == 1,
          "comparison inputs and executable image must be identical");
  input.finish();
  const std::string counts =
      original_counts ? "Three fresh processes per cell; warm 15-query samples"
                      : "Fresh-process trial and warm-query repeat counts are "
                        "declared per profile";
  const std::string fixture =
      original_fixture
          ? "two million seeded trades and ten thousand customers. "
          : "seeded trade and customer counts are declared per profile. ";
  return {
      {"format_version", 1},
      {"profiles", profiles},
      {"scope", "Same native engines and C ABI in Python, C++ and Rust; " +
                    fixture + counts +
                    ", not sustained capacity, OS-cold storage, persistence or "
                    "native-language implementation comparisons."},
      {"limits",
       "Cgroup I/O can omit host-side Docker file sharing. Sample means/peaks "
       "can miss fast transitions; native cgroup/RSS peaks are separate. "
       "Native storage compression is not applicable: both engines are in "
       "memory and /tmp is tmpfs. Host controller CPU and peak RSS are "
       "separate; controller average RSS/time series and Docker daemon/VM "
       "costs are not collected."}};
}
} // namespace benchmark_report
