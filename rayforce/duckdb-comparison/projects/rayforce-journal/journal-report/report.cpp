#include "report.hpp"
#include <algorithm>
#include <array>
#include <cmath>
#include <fstream>
#include <iomanip>
#include <map>
#include <memory>
#include <openssl/evp.h>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
namespace journal_report {
std::string_view source_sha256() { return JOURNAL_SOURCE_SHA256; }
namespace {
namespace fs = std::filesystem;
using nlohmann::json;
void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
std::uint64_t integer(const json &v) {
  require(v.is_number_integer() &&
              (v.is_number_unsigned() || v.get<std::int64_t>() >= 0),
          "invalid nonnegative counter");
  return v.get<std::uint64_t>();
}
void add(std::uint64_t &a, std::uint64_t b) {
  require(b <= UINT64_MAX - a, "counter overflow");
  a += b;
}
double number(const json &v) {
  require(v.is_number(), "invalid numeric measurement");
  const auto n = v.get<double>();
  require(std::isfinite(n), "non-finite measurement");
  return n;
}
std::uint64_t decimal(const std::string &text) {
  require(!text.empty() && text.find_first_not_of("0123456789") == text.npos,
          "invalid native integer");
  return std::stoull(text);
}
std::string encoded(const unsigned char *bytes, unsigned count) {
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < count; ++i)
    out << std::setw(2) << unsigned(bytes[i]);
  return out.str();
}
std::string hash(const std::string &bytes) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> result{};
  unsigned size = 0;
  require(EVP_Digest(bytes.data(), bytes.size(), result.data(), &size,
                     EVP_sha256(), nullptr) == 1,
          "SHA failed");
  return encoded(result.data(), size);
}
class Evidence {
  fs::path root;
  std::map<fs::path, std::string> used;

public:
  explicit Evidence(const fs::path &path) : root(fs::canonical(path)) {}
  fs::path owned(const fs::path &path, bool directory = false) const {
    const auto absolute = fs::absolute(path).lexically_normal(),
               relative = absolute.lexically_relative(root);
    require(!relative.empty() && *relative.begin() != "..",
            "evidence escaped example");
    for (auto p = absolute;; p = p.parent_path()) {
      require(!fs::is_symlink(fs::symlink_status(p)), "linked evidence");
      if (p == p.root_path())
        break;
    }
    require(directory ? fs::is_directory(absolute)
                      : fs::is_regular_file(absolute),
            "missing/non-regular evidence");
    return absolute;
  }
  std::string digest(const fs::path &path) const {
    std::ifstream input(owned(path), std::ios::binary);
    require(bool(input), "cannot hash evidence");
    using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
    Context context(EVP_MD_CTX_new(), EVP_MD_CTX_free);
    require(context &&
                EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) == 1,
            "SHA initialization failed");
    std::array<char, 65536> block{};
    while (input.read(block.data(), block.size()) || input.gcount())
      require(EVP_DigestUpdate(context.get(), block.data(), input.gcount()) ==
                  1,
              "SHA update failed");
    require(input.eof() && !input.bad(), "evidence read failed");
    std::array<unsigned char, EVP_MAX_MD_SIZE> output{};
    unsigned size = 0;
    require(EVP_DigestFinal_ex(context.get(), output.data(), &size) == 1,
            "SHA finalization failed");
    return encoded(output.data(), size);
  }
  std::string sha(const fs::path &path) {
    const auto p = owned(path);
    if (!used.contains(p))
      used[p] = digest(p);
    return used.at(p);
  }
  std::string bytes(const fs::path &path) {
    const auto p = owned(path);
    const auto expected = sha(p);
    std::ifstream input(p, std::ios::binary);
    require(bool(input), "cannot read evidence");
    std::string body;
    std::array<char, 65536> block{};
    while (input.read(block.data(), block.size()) || input.gcount()) {
      require(body.size() + input.gcount() <= 256 * 1024 * 1024,
              "journal evidence exceeds 256 MiB");
      body.append(block.data(), input.gcount());
    }
    require(input.eof() && !input.bad() && hash(body) == expected,
            "evidence changed before parsing");
    return body;
  }
  std::string text(const fs::path &path) {
    const auto raw = bytes(path);
    std::string result;
    result.reserve(raw.size());
    for (std::size_t i = 0; i < raw.size(); ++i) {
      if (raw[i] == '\r') {
        result += '\n';
        if (i + 1 < raw.size() && raw[i + 1] == '\n')
          ++i;
      } else
        result += raw[i];
    }
    return result;
  }
  json get(const fs::path &path) { return json::parse(bytes(path)); }
  fs::path local(const fs::path &base, const std::string &name) const {
    const fs::path relative(name);
    require(!relative.empty() && !relative.is_absolute() &&
                std::find(relative.begin(), relative.end(), "..") ==
                    relative.end(),
            "invalid relative evidence path");
    return owned(base / relative);
  }
  void finish() const {
    for (const auto &[p, expected] : used)
      require(digest(p) == expected, "evidence changed during reduction");
  }
};
json io_counters(const std::string &text) {
  if (text.find_first_not_of(" \r\n\t") != text.npos &&
      text.substr(text.find_first_not_of(" \r\n\t"),
                  text.find_last_not_of(" \r\n\t") -
                      text.find_first_not_of(" \r\n\t") + 1) == "unavailable")
    return {{"available", false}, {"reason", "io.stat was not exposed"}};
  json devices = json::object(),
       totals{{"rbytes", 0}, {"wbytes", 0}, {"rios", 0}, {"wios", 0}};
  std::istringstream input(text);
  for (std::string line; std::getline(input, line);) {
    std::istringstream fields(line);
    std::string device;
    if (!(fields >> device))
      continue;
    const auto colon = device.find(':');
    require(colon != device.npos &&
                device.find(':', colon + 1) == device.npos &&
                !devices.contains(device),
            "invalid or duplicate io.stat device");
    decimal(device.substr(0, colon));
    decimal(device.substr(colon + 1));
    std::map<std::string, std::string> raw;
    for (std::string token; fields >> token;) {
      const auto equal = token.find('=');
      require(equal != token.npos &&
                  raw.emplace(token.substr(0, equal), token.substr(equal + 1))
                      .second,
              "invalid/duplicate io.stat counter");
    }
    bool any = false;
    for (const auto &[name, value] : totals.items()) {
      (void)value;
      any |= raw.contains(name);
    }
    json values;
    for (const auto &[name, unused] : totals.items()) {
      (void)unused;
      require(!any || raw.contains(name), "incomplete io.stat counters");
      const auto n = any ? decimal(raw.at(name)) : 0;
      values[name] = n;
    }
    for (const auto &[name, n] : values.items()) {
      auto total = integer(totals.at(name));
      add(total, integer(n));
      totals[name] = total;
    }
    devices[device] = values;
  }
  return {{"available", true},
          {"devices", devices},
          {"raw", text},
          {"totals", totals},
          {"scope",
           "Whole-container kernel block-I/O accounting, including wrapper. "
           "Empty counters/cached reads do not establish zero physical host "
           "I/O; Docker Desktop file sharing can perform work outside this "
           "cgroup. Not logical engine bytes, device latency or queue depth."}};
}
std::uint64_t match(const std::string &text, const std::regex &pattern) {
  std::smatch found;
  require(std::regex_search(text, found, pattern),
          "missing native process counter");
  return decimal(found[1]);
}
std::vector<fs::path> inspections(const fs::path &root) {
  std::vector<fs::path> paths;
  for (const auto &entry : fs::directory_iterator(root)) {
    const auto name = entry.path().filename().string();
    if (name.ends_with("-inspect.json") && name != "contender-inspect.json")
      paths.push_back(entry.path());
  }
  std::sort(paths.begin(), paths.end());
  return paths;
}
json state_sizes(Evidence &files, const fs::path &state) {
  json result = json::object();
  for (const auto &entry :
       fs::recursive_directory_iterator(files.owned(state, true))) {
    if (entry.is_directory() && !entry.is_symlink())
      continue;
    const auto file = files.owned(entry.path());
    result[file.lexically_relative(state).generic_string()] =
        fs::file_size(file);
  }
  return result;
}
struct Previous {
  std::string phase, generation;
  json sample;
};
struct Cell {
  double cpu = 0, window = 0, peak = 0;
  std::uint64_t memory = 0, samples = 0, maximum = 0;
  json network = nullptr;
};
struct Completions {
  std::uint64_t first = UINT64_MAX, last = 0, success = 0, failure = 0;
};
} // namespace
json reduce(const fs::path &root_label, const fs::path &case_label) {
  const auto root = fs::canonical(root_label);
  Evidence files(root);
  const auto path = files.owned(
      case_label.is_absolute() ? case_label : root / case_label, true);
  const auto relative = path.lexically_relative(root / "results/journal-live");
  require(!relative.empty() && *relative.begin() != "..",
          "select an owned journal-live result directory");
  const auto result = files.get(path / "result.json"),
             setup = files.get(path / "setup.json"),
             costs = files.get(path / "costs.json");
  require(result.at("passed") == true &&
              result.at("finalized_after_cleanup") == true &&
              costs.at("cleanup_errors").is_array() &&
              costs.at("cleanup_errors").empty(),
          "run/cleanup did not pass");
  require(setup.at("source_sha256").is_object() &&
              !setup.at("source_sha256").empty() &&
              setup.at("fixture").at("sha256").is_object() &&
              !setup.at("fixture").at("sha256").empty(),
          "missing source/fixture hash inventory");
  for (const auto &[name, sha] : setup.at("source_sha256").items())
    require(files.sha(files.local(root, name)) == sha.get<std::string>(),
            "tested source differs");
  for (const auto &[name, sha] : setup.at("fixture").at("sha256").items())
    require(files.sha(files.local(root / "results/data", name)) ==
                sha.get<std::string>(),
            "fixture changed");
  const auto scenario = setup.value("scenario", std::string("process-crash"));
  json fencing = nullptr;
  std::vector<json> kills;
  if (scenario == "writer-lock") {
    fencing = files.get(path / "fencing-proof.json");
    require(fencing.at("passed") == true && fencing.at("attempts").is_array() &&
                fencing.at("attempts").size() == 10,
            "missing native lock rejection proof");
    std::set<std::uint64_t> attempts;
    for (const auto &attempt : fencing.at("attempts")) {
      const auto id = integer(attempt.at("attempt"));
      require(id < 10 && attempts.insert(id).second &&
                  attempt.at("rejected_by_lock") == true,
              "missing or duplicate native lock rejection proof");
    }
  } else if (scenario == "process-crash") {
    for (unsigned cycle = 1; cycle <= 2; ++cycle) {
      const auto killed =
          files.get(path / ("cycle-" + std::to_string(cycle) + "-killed.json"));
      require(killed.at("State").at("Running") == false &&
                  integer(killed.at("State").at("ExitCode")) == 137,
              "missing kill proof");
      kills.push_back(killed);
    }
  } else
    throw std::runtime_error("unknown journal scenario");
  json native = json::object();
  std::set<std::string> images;
  const auto selected = inspections(path);
  const std::set<std::string> expected_roles{"server", "control", "writer",
                                             "reader"};
  for (const auto &inspection : selected) {
    const auto records = files.get(inspection);
    const auto name = inspection.filename().string();
    require(records.is_object() && records.size() == expected_roles.size(),
            "incomplete native actor roster");
    for (const auto &role : expected_roles)
      require(records.contains(role), "incomplete native actor roster");
    for (const auto &[role, info] : records.items()) {
      const auto image = info.at("Image").get<std::string>();
      require(!image.empty(), "missing native image identity");
      images.insert(image);
      const std::uint64_t expected =
          role == "server" ? 4ULL * 1024 * 1024 * 1024 : 512ULL * 1024 * 1024;
      const auto &config = info.at("HostConfig");
      require(integer(config.at("Memory")) == expected &&
                  integer(config.at("MemorySwap")) == expected &&
                  integer(config.at("NanoCpus")) == 1000000000,
              "effective resource budget differs");
      require(fs::path(role).filename() == role, "invalid native role");
      const auto text = files.text(path / (name.substr(0, name.size() - 13) +
                                           "-" + role + "-native.txt"));
      const auto generation =
          info.at("State").at("StartedAt").get<std::string>();
      require(!generation.empty(), "missing native process generation");
      auto &entry = native[role][generation];
      if (entry.is_null())
        entry = {
            {"cpu_core_seconds", 0},       {"user_core_seconds", 0},
            {"system_core_seconds", 0},    {"cgroup_peak_bytes", 0},
            {"process_peak_rss_bytes", 0}, {"io_checkpoints", json::object()}};
      for (const auto &[field, key] :
           std::array<std::pair<const char *, const char *>, 3>{
               {{"usage_usec", "cpu_core_seconds"},
                {"user_usec", "user_core_seconds"},
                {"system_usec", "system_core_seconds"}}}) {
        const std::regex pattern(std::string("(?:^|\\n)") + field +
                                 " ([0-9]+)(?:\\r?\\n|$)");
        entry[key] =
            std::max(number(entry.at(key)), match(text, pattern) / 1e6);
      }
      const auto marker = text.find("__MEMORY__\n"), io = text.find("__IO__\n");
      require(marker != text.npos && io != text.npos, "missing native section");
      const auto memory = decimal(
          text.substr(marker + 11,
                      text.find_first_of("\r\n", marker + 11) - (marker + 11)));
      entry["cgroup_peak_bytes"] =
          std::max(integer(entry.at("cgroup_peak_bytes")), memory);
      const auto rss =
          match(text, std::regex(R"((?:^|\n)VmHWM:\s+([0-9]+) kB(?:\r?\n|$))"));
      require(rss <= UINT64_MAX / 1024, "RSS overflow");
      entry["process_peak_rss_bytes"] =
          std::max(integer(entry.at("process_peak_rss_bytes")), rss * 1024);
      entry["io_checkpoints"][name] = io_counters(text.substr(io + 7));
    }
  }
  require(images.size() == 1, "actor/server images differ");
  for (std::size_t cycle = 0; cycle < kills.size(); ++cycle) {
    const auto before = files
                            .get(path / ("cycle-" + std::to_string(cycle + 1) +
                                         "-before-inspect.json"))
                            .at("server");
    const auto &killed = kills.at(cycle);
    require(before.at("State").at("Running") == true &&
                before.at("Id").is_string() &&
                !before.at("Id").get<std::string>().empty() &&
                killed.at("Id") == before.at("Id") &&
                killed.at("Image") == before.at("Image") &&
                killed.at("State").at("StartedAt") ==
                    before.at("State").at("StartedAt"),
            "kill proof differs from native server checkpoint");
    if (cycle)
      require(killed.at("Id") == kills.at(0).at("Id") &&
                  killed.at("State").at("StartedAt") !=
                      kills.at(0).at("State").at("StartedAt"),
              "second kill did not observe a new server generation");
  }
  std::map<std::string, std::map<std::string, Cell>> cells;
  std::map<std::string, Previous> previous;
  std::set<std::string> sampled_roles;
  std::uint64_t disk_max = 0;
  std::istringstream samples(files.text(path / "resources.jsonl"));
  for (std::string line; std::getline(samples, line);) {
    if (!line.empty() && line.back() == '\r')
      line.pop_back();
    const auto snapshot = json::parse(line);
    std::uint64_t total = 0;
    for (const auto &[name, file] : snapshot.at("disk").at("files").items())
      if (name.starts_with("journal"))
        add(total, integer(file.at("bytes")));
    disk_max = std::max(disk_max, total);
    const auto phase = snapshot.at("phase").get<std::string>();
    for (const auto &[role, observation] : snapshot.at("roles").items()) {
      const auto value = observation.value("sample", json());
      if (value.is_null())
        continue;
      require(value.is_object(), "invalid actor resource sample");
      const auto stamp = number(value.at("time"));
      require(stamp >= 0, "negative resource sample time");
      const auto now = integer(value.at("cpu_ns"));
      require(expected_roles.contains(role), "unknown sampled actor role");
      sampled_roles.insert(role);
      auto &cell = cells[phase][role];
      const auto memory = integer(value.at("charged_memory_bytes"));
      add(cell.memory, memory);
      add(cell.samples, 1);
      cell.maximum = std::max(cell.maximum, memory);
      cell.network = value.at("network_bytes");
      const auto generation = observation.at("started_at").get<std::string>();
      require(native.at(role).contains(generation),
              "sampled process generation has no native checkpoint");
      if (previous.contains(role)) {
        const auto &prior = previous.at(role);
        if (prior.phase == phase && prior.generation == generation) {
          const double elapsed = stamp - number(prior.sample.at("time"));
          const auto before = integer(prior.sample.at("cpu_ns"));
          require(elapsed > 0 && now >= before,
                  "resource counters moved backwards");
          const double cpu = (now - before) / 1e9;
          cell.cpu += cpu;
          cell.window += elapsed;
          cell.peak = std::max(cell.peak, 100 * cpu / elapsed);
        }
      }
      previous[role] = {phase, generation, value};
    }
  }
  require(sampled_roles == expected_roles,
          "incomplete actor resource observations");
  json phases = json::object();
  for (const auto &[phase, roles] : cells)
    for (const auto &[role, cell] : roles) {
      // Declared actor budgets keep sample-memory sums exactly representable.
      require(cell.memory <= 9007199254740992ULL,
              "memory sample sum exceeds exact range");
      const json average = cell.memory % cell.samples == 0
                               ? json(cell.memory / cell.samples)
                               : json(double(cell.memory) / cell.samples);
      phases[phase][role] = {
          {"cpu_observed_core_seconds", cell.cpu},
          {"cpu_observed_window_s", cell.window},
          {"cpu_utilization_peak_percent_one_core_100", cell.peak},
          {"network_bytes_at_last_sample", cell.network},
          {"sample_count", cell.samples},
          {"sampled_memory_mean_bytes", average},
          {"sampled_memory_max_bytes", cell.maximum},
          {"cpu_utilization_mean_percent_one_core_100",
           cell.window ? json(100 * cell.cpu / cell.window) : json(nullptr)}};
    }
  std::map<std::string, Completions> completions;
  std::istringstream history(files.text(path / "history.jsonl"));
  for (std::string line; std::getline(history, line);) {
    const auto event = json::parse(line);
    const auto kind = event.at("kind").get<std::string>();
    if (kind != "read" && kind != "write")
      continue;
    auto &cell = completions[event.at("phase").get<std::string>() + "/" + kind];
    const auto invoked = integer(event.at("invocation_ns")),
               completed = integer(event.at("monotonic_ns"));
    require(completed >= invoked, "operation completion precedes invocation");
    cell.first = std::min(cell.first, invoked);
    cell.last = std::max(cell.last, completed);
    if (event.at("status") == "ok")
      add(cell.success, 1);
    else
      add(cell.failure, 1);
  }
  require(!completions.empty(), "missing operation observations");
  bool reads = false, writes = false;
  for (const auto &[key, cell] : completions) {
    (void)cell;
    reads |= key.ends_with("/read");
    writes |= key.ends_with("/write");
  }
  require(reads && writes, "missing reader/writer observations");
  json rates = json::object();
  for (const auto &[key, cell] : completions) {
    require(cell.last > cell.first,
            "nonpositive completion observation window");
    const double duration = (cell.last - cell.first) / 1e9;
    rates[key] = {{"observed_window_s", duration},
                  {"successful_per_second", cell.success / duration},
                  {"failed_per_second", cell.failure / duration},
                  {"scope",
                   "First invocation to last fsynced completion for this "
                   "actor/phase; closed-loop offered load, not capacity"}};
  }
  json initialization = nullptr, exported_sizes = nullptr;
  if (setup.value("storage", std::string()) == "volume") {
    initialization = files.get(path / "volume-initialization.json");
    const auto exported = files.get(path / "volume-export.json");
    require(integer(exported.at("monotonic_ns")) > 0 &&
                exported.at("files").is_object() &&
                !exported.at("files").empty() &&
                exported.at("raced_paths").is_array() &&
                exported.at("raced_paths").empty(),
            "incomplete native volume export receipt");
    std::uint64_t logical = 0, allocated = 0;
    exported_sizes = json::object();
    bool journal = false;
    for (const auto &[name, value] : exported.at("files").items()) {
      const auto file = files.local(path / "state", name);
      const auto size = integer(value.at("bytes"));
      require(fs::file_size(file) == size, "exported native file size differs");
      add(logical, size);
      add(allocated, integer(value.at("allocated_bytes")));
      exported_sizes[name] = size;
      journal |= name == "journal.log" || name == "journal.qdb";
    }
    require(journal && logical == integer(exported.at("logical_bytes")) &&
                allocated == integer(exported.at("allocated_bytes")) &&
                state_sizes(files, path / "state") == exported_sizes,
            "native volume export inventory/totals differ");
    const auto fence = files.get(path / "volume-export-fenced.json");
    const auto generation =
        fence.at("State").at("StartedAt").get<std::string>();
    require(native.at("server").contains(generation),
            "export fence has an unknown server generation");
    bool same_server = false;
    for (const auto &inspection : selected) {
      const auto server = files.get(inspection).at("server");
      if (server.at("State").at("StartedAt") == generation &&
          server.at("Id") == fence.at("Id") &&
          server.at("Image") == fence.at("Image"))
        same_server = true;
    }
    require(same_server, "export fence belongs to another native server");
    require(files.get(path / "volume-export-fenced.json")
                    .at("State")
                    .at("Running") == false,
            "native volume was not fenced/exported");
  }
  if (!fencing.is_null())
    require(images.contains(fencing.at("image_id").get<std::string>()),
            "contender used another image");
  json report = {
      {"source_directory", path.lexically_relative(root).generic_string()},
      {"setup", setup},
      {"result", result},
      {"costs", costs},
      {"fencing", fencing},
      {"volume_initialization", initialization},
      {"image_id", *images.begin()},
      {"native_generation_counters", native},
      {"phase_sample_summaries", phases},
      {"observed_completion_rates", rates},
      {"history_sha256", files.sha(path / "history.jsonl")},
      {"resource_history_sha256", files.sha(path / "resources.jsonl")},
      {"sampled_native_file_bytes_max", disk_max},
      {"scope",
       "One synchronous Rayforce declared-scenario correctness experiment, not "
       "a DuckDB comparison or capacity benchmark. Native checkpoint counters "
       "are observed lower bounds on full lifetime CPU/I/O costs and observed "
       "memory peaks. Checkpoint exec overhead is included. Phase sample "
       "intervals crossing phase/generation boundaries are excluded. Memory "
       "means are sample means. Network values are cumulative generation "
       "counters, not per-phase traffic. Missing I/O/device latency and "
       "physical host I/O remain unavailable."},
      {"unrun",
       {"repeated matched DuckDB/Rayforce recovery-performance trials",
        "asynchronous journal and explicit sync watermark",
        "interrupted snapshot publication",
        "torn tails and interior corruption",
        "online backup/restore availability",
        "bounded disk/CPU/memory pressure",
        "repeated sustained capacity and verified OS-cold matrices"}},
      {"publisher_sha256", source_sha256()}};
  files.finish();
  if (!exported_sizes.is_null())
    require(state_sizes(files, path / "state") == exported_sizes,
            "native export changed during reduction");
  require(inspections(path) == selected, "native inspection inventory changed");
  return report;
}
} // namespace journal_report
