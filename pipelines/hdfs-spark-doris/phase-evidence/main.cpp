// Offline phase accounting for the HDFS/Spark/Doris example; no engine calls.
#include <algorithm>
#include <array>
#include <charconv>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <limits>
#include <map>
#include <nlohmann/json.hpp>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

namespace {
using json = nlohmann::ordered_json;
namespace fs = std::filesystem;
using Count = std::uint64_t;
constexpr std::size_t limit = 8 * 1024 * 1024;
const std::array<const char *, 5> deltas{"cpu_us", "rbytes", "wbytes", "rios",
                                         "wios"};
void need(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
Count count(const json &value) {
  need(value.is_number_unsigned(), "Expected exact nonnegative phase counter");
  return value.get<Count>();
}
Count decimal(std::string_view value) {
  Count result{};
  const auto [end, error] =
      std::from_chars(value.data(), value.data() + value.size(), result);
  need(error == std::errc{} && end == value.data() + value.size(),
       "Invalid native phase counter");
  return result;
}
void add(Count &total, Count amount) {
  need(amount <= std::numeric_limits<Count>::max() - total,
       "Phase counter overflow");
  total += amount;
}
json parse(std::string_view body) {
  need(body.find('\0') == body.npos, "NUL in phase evidence");
  std::vector<std::set<std::string>> keys;
  return json::parse(
      body, [&](int depth, json::parse_event_t event, json &value) {
        need(depth <= 64, "Excessive phase evidence nesting");
        if (event == json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == json::parse_event_t::object_end)
          keys.pop_back();
        else if (event == json::parse_event_t::key)
          need(keys.back().insert(value.get<std::string>()).second,
               "Duplicate phase evidence field");
        return true;
      });
}
std::string strip(std::string value) {
  const auto first = value.find_first_not_of(" \t\r\n\v\f");
  if (first == value.npos)
    return {};
  return value.substr(first, value.find_last_not_of(" \t\r\n\v\f") - first + 1);
}
json cgroups(const std::string &text) {
  std::map<std::string, std::vector<std::string>> sections;
  std::string active;
  std::istringstream input(text);
  for (std::string line; std::getline(input, line);) {
    if (!line.empty() && line.back() == '\r')
      line.pop_back();
    if (line.starts_with("METRIC:")) {
      active = line.substr(7);
      sections.try_emplace(active);
    } else if (!active.empty() && !strip(line).empty())
      sections[active].push_back(line);
  }
  json result = json::object();
  for (const auto &[name, lines] : sections) {
    if (name == "cpu.stat") {
      std::map<std::string, std::string> values;
      for (const auto &line : lines) {
        std::istringstream words(line);
        std::string key, value, extra;
        need(bool(words >> key >> value) && !(words >> extra),
             "Malformed cpu.stat row");
        values[key] = value;
      }
      need(values.contains("usage_usec"), "Missing native usage_usec");
      result["cpu_us"] = decimal(values.at("usage_usec"));
    } else if (name == "memory.current" || name == "memory.peak") {
      need(!lines.empty(), "Missing native memory counter");
      result[name] = decimal(strip(lines.front()));
    } else if (name == "io.stat") {
      for (const auto *key : {"rbytes", "wbytes", "rios", "wios"})
        result[key] = Count{};
      for (const auto &line : lines) {
        std::istringstream words(line);
        std::string token;
        words >>
            token; // Native device identifier, never a byte/operation counter.
        while (words >> token) {
          const auto equal = token.find('=');
          need(equal != token.npos && token.find('=', equal + 1) == token.npos,
               "Malformed native io.stat token");
          const auto key = token.substr(0, equal);
          if (key == "rbytes" || key == "wbytes" || key == "rios" ||
              key == "wios") {
            auto total = count(result[key]);
            add(total, decimal(token.substr(equal + 1)));
            result[key] = total;
          }
        }
      }
    }
  }
  return result;
}
double numeric(const std::string &text) {
  const auto stripped = strip(text);
  need(stripped.find_first_not_of("0123456789.+-eE") == stripped.npos,
       "Expected decimal Docker display metric");
  char *end = nullptr;
  const auto value = std::strtod(stripped.c_str(), &end);
  need(end != stripped.data() && end == stripped.data() + stripped.size() &&
           std::isfinite(value) && value >= 0,
       "Invalid finite Docker display metric");
  return value;
}
double memory(const std::string &text) {
  for (const auto &[unit, multiplier] :
       std::vector<std::pair<std::string, double>>{{"KiB", 1024},
                                                   {"MiB", 1024 * 1024},
                                                   {"GiB", 1024 * 1024 * 1024},
                                                   {"kB", 1000},
                                                   {"MB", 1000 * 1000},
                                                   {"GB", 1000 * 1000 * 1000},
                                                   {"B", 1}})
    if (text.ends_with(unit)) {
      const auto value =
          numeric(text.substr(0, text.size() - unit.size())) * multiplier;
      need(std::isfinite(value), "Memory display overflow");
      return value;
    }
  throw std::runtime_error("Unknown Docker memory unit");
}
void unlinked(const fs::path &path) {
  need(path.is_absolute() && path == path.lexically_normal(),
       "Noncanonical phase evidence path");
  for (auto part = path; part != part.root_path(); part = part.parent_path())
    need(!fs::is_symlink(fs::symlink_status(part)),
         "Linked phase evidence path");
}
std::ifstream open(const fs::path &path) {
  unlinked(path);
  need(fs::is_regular_file(path), "Expected regular phase evidence");
  std::ifstream stream(path, std::ios::binary);
  need(bool(stream), "Cannot read phase evidence");
  return stream;
}
void records(const fs::path &path, const auto &visit) {
  auto stream = open(path);
  std::vector<char> line(limit + 2);
  while (stream.peek() != std::char_traits<char>::eof()) {
    stream.getline(line.data(), static_cast<std::streamsize>(line.size()));
    need(!stream.fail(), "Oversized phase record");
    const auto size =
        static_cast<std::size_t>(stream.gcount()) - (stream.eof() ? 0 : 1);
    need(size <= limit, "Oversized phase record");
    visit(std::string_view(line.data(), size));
  }
  need(stream.eof() && !stream.bad(), "Phase record read failed");
}
std::string bytes(const fs::path &path) {
  auto stream = open(path);
  std::string body;
  std::array<char, 65536> buffer{};
  while (stream.read(buffer.data(), buffer.size()) || stream.gcount()) {
    need(body.size() + static_cast<std::size_t>(stream.gcount()) <= limit,
         "Phase JSON exceeds 8 MiB");
    body.append(buffer.data(), static_cast<std::size_t>(stream.gcount()));
  }
  need(stream.eof() && !stream.bad(), "Phase evidence read failed");
  return body;
}
json document(const fs::path &path) { return parse(bytes(path)); }
// Python's log reader uses errors="replace". Consume valid UTF-8 prefixes and
// replace each ill-formed maximal subpart, including truncated final sequences.
std::string log_text(const std::string &raw) {
  std::string result;
  for (std::size_t i = 0; i < raw.size();) {
    const auto first = static_cast<unsigned char>(raw[i]);
    if (first < 0x80) {
      result += raw[i++];
      continue;
    }
    const std::size_t size = first >= 0xc2 && first <= 0xdf   ? 2
                             : first >= 0xe0 && first <= 0xef ? 3
                             : first >= 0xf0 && first <= 0xf4 ? 4
                                                              : 0;
    std::size_t prefix = 1;
    if (size)
      while (prefix < size && i + prefix < raw.size()) {
        const auto next = static_cast<unsigned char>(raw[i + prefix]);
        if (next < 0x80 || next > 0xbf ||
            (prefix == 1 && ((first == 0xe0 && next < 0xa0) ||
                             (first == 0xed && next > 0x9f) ||
                             (first == 0xf0 && next < 0x90) ||
                             (first == 0xf4 && next > 0x8f))))
          break;
        ++prefix;
      }
    if (size && prefix == size)
      result.append(raw, i, size);
    else
      result += "\xef\xbf\xbd";
    i += size ? prefix : 1;
  }
  return result;
}
std::int64_t started_ns(const std::string &text) {
  static const std::regex pattern(
      R"(^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(Z|[+-]\d{2}:\d{2})$)");
  std::smatch match;
  need(std::regex_match(text, match, pattern),
       "Invalid timezone-qualified container start");
  auto number = [&](int i) {
    return static_cast<int>(decimal(match[i].str()));
  };
  const std::chrono::year_month_day date{
      std::chrono::year(number(1)),
      std::chrono::month(static_cast<unsigned>(number(2))),
      std::chrono::day(static_cast<unsigned>(number(3)))};
  need(number(1) >= 1 && date.ok() && number(4) < 24 && number(5) < 60 &&
           number(6) < 60,
       "Invalid container calendar time");
  auto seconds = std::chrono::duration_cast<std::chrono::seconds>(
                     std::chrono::sys_days(date).time_since_epoch())
                     .count() +
                 number(4) * 3600 + number(5) * 60 + number(6);
  const auto zone = match[8].str();
  if (zone != "Z") {
    const auto hours = decimal(std::string_view(zone).substr(1, 2)),
               minutes = decimal(std::string_view(zone).substr(4, 2));
    need(hours < 24 && minutes < 60, "Invalid container timezone");
    const auto offset = static_cast<std::int64_t>(hours * 3600 + minutes * 60);
    seconds -= zone[0] == '+' ? offset : -offset;
  }
  auto fraction = match[7].str().substr(0, 6);
  fraction.resize(6, '0');
  const auto us =
      seconds * 1000000 + static_cast<std::int64_t>(decimal(fraction));
  const auto ns = static_cast<double>(us) / 1e6 * 1e9;
  need(std::isfinite(ns) && ns >= static_cast<double>(INT64_MIN) &&
           ns < static_cast<double>(INT64_MAX),
       "Container time outside nanosecond range");
  return static_cast<std::int64_t>(ns);
}
json summarize(const fs::path &root, const fs::path &path) {
  unlinked(root);
  unlinked(path);
  const auto relative = path.lexically_relative(root / "results");
  need(fs::is_directory(root) && fs::is_directory(path) && !relative.empty() &&
           *relative.begin() != "..",
       "Phase must remain inside example results");
  const auto before = document(path / "before-cgroups.json");
  auto after = document(path / "after-cgroups.json");
  need(before.is_object() && after.is_object(), "Expected phase cgroup maps");
  std::string scope = "phase end";
  if (after.empty() && fs::exists(path / "pre-stop-cgroups.json")) {
    after = document(path / "pre-stop-cgroups.json");
    need(after.is_object(), "Expected pre-stop cgroup map");
    scope = "through pre-stop snapshot; shutdown tail unavailable";
  }
  const auto start = count(document(path / "status.json").at("started_ns"));
  need(start <= static_cast<Count>(INT64_MAX),
       "Phase time exceeds signed range");
  json delta = json::object(), resets = json::array(), born = json::array(),
       stopped = json::array();
  // Retain dictionary insertion order where it contributes to receipt arrays.
  for (const auto &[identifier, end] : after.items()) {
    const auto role = end.at("role").get<std::string>();
    const auto old = before.find(identifier);
    json a, b;
    const auto fresh = started_ns(end.at("started").get<std::string>());
    if (old == before.end() && fresh >= static_cast<std::int64_t>(start)) {
      a = json::object();
      for (const auto *key : deltas)
        a[key] = Count{};
      b = cgroups(end.at("output").get<std::string>());
      born.push_back(role);
      if (end.at("status") != 0)
        continue;
    } else if (old != before.end() && old->at("started") == end.at("started")) {
      a = cgroups(old->at("output").get<std::string>());
      b = cgroups(end.at("output").get<std::string>());
      if (old->at("status") != 0 || end.at("status") != 0)
        continue;
    } else {
      resets.push_back(role);
      continue;
    }
    for (const auto *key : deltas)
      if (a.contains(key) && b.contains(key) &&
          count(b[key]) >= count(a[key])) {
        auto total = delta.contains(key) ? count(delta[key]) : 0;
        add(total, count(b[key]) - count(a[key]));
        delta[key] = total;
      }
  }
  for (const auto &[identifier, row] : before.items())
    if (!after.contains(identifier))
      stopped.push_back(row.at("role").get<std::string>());
  json memory_samples = json::array(), cpu_samples = json::array();
  records(path / "resources.jsonl", [&](std::string_view line) {
    const auto row = parse(line);
    if (!row.contains("stats"))
      return;
    need(row.at("stats").is_array(), "Expected Docker display sample array");
    json mem = json::array(), cpu = json::array();
    for (const auto &value : row.at("stats")) {
      const auto usage = value.at("MemUsage").get<std::string>();
      mem.push_back(memory(usage.substr(0, usage.find(" / "))));
      auto percent = value.at("CPUPerc").get<std::string>();
      while (percent.ends_with('%'))
        percent.pop_back();
      cpu.push_back(numeric(percent));
    }
    memory_samples.push_back(mem);
    cpu_samples.push_back(cpu);
  });
  json actors = json::array();
  // Directory iteration order matches the original glob order; no implicit
  // sort.
  for (const auto &entry : fs::directory_iterator(path))
    if (entry.path().extension() == ".log") {
      records(entry.path(), [&](std::string_view raw) {
        auto text = log_text(std::string(raw));
        const auto prefixed = text.starts_with("ACTOR_COUNTERS ");
        if (prefixed)
          text.erase(0, 15);
        if (!text.starts_with('{'))
          return;
        json row;
        try {
          row = parse(text);
        } catch (const json::exception &) {
          return;
        } catch (const std::runtime_error &) {
          return;
        }
        json data = row.value("actor_counters", prefixed ? row : json());
        if (data.is_null() || data.empty())
          return;
        need(data.is_object(), "Expected actor cgroup section object");
        std::string sections;
        for (const auto &[key, value] : data.items())
          sections += "METRIC:" + key + "\n" + value.get<std::string>() + "\n";
        actors.push_back({{"log", entry.path().filename().string()},
                          {"counters", cgroups(sections)}});
      });
    }
  return {{"native_retained_role_deltas", delta},
          {"native_delta_scope", scope},
          {"restarted_roles_excluded_from_delta", resets},
          {"roles_stopped_before_final_counter", stopped},
          {"roles_created_within_phase_from_zero", born},
          {"actor_lifetime_counters", actors},
          {"memory_samples", memory_samples},
          {"cpu_samples", cpu_samples},
          {"limitations",
           json::array(
               {"Phase native deltas exclude restarted roles; newly created "
                "roles use their full within-phase counters. Actor lifetimes "
                "are separate.",
                "Docker memory samples use rounded display values and can miss "
                "short peaks; native actor memory.peak is separately retained.",
                "Stopped roles without a final counter are unavailable, not "
                "zero; shutdown work is not inferred.",
                "No physical device service-time measurement."})}};
}
json compact(json raw) {
  json groups = json::object();
  for (const auto &actor : raw.at("actor_lifetime_counters")) {
    const auto name = actor.at("log").get<std::string>();
    const auto role =
        name.find("parquet-verifier") != name.npos ? "parquet-verifier"
        : name.find("orders") != name.npos || name == "driver.log" ? "orders"
                                                                   : "oracle";
    if (!groups.contains(role))
      groups[role] = {{"actors", Count{}},
                      {"counters", json::object()},
                      {"missing_metrics", json::array()}};
    auto &group = groups[role];
    auto actors = count(group["actors"]);
    add(actors, 1);
    group["actors"] = actors;
    for (const auto *key :
         {"cpu_us", "memory.peak", "rbytes", "wbytes", "rios", "wios"}) {
      const auto &values = actor.at("counters");
      if (!values.contains(key)) {
        group["missing_metrics"].push_back({{"log", name}, {"metric", key}});
        continue;
      }
      const auto value = count(values[key]);
      auto total =
          group["counters"].contains(key) ? count(group["counters"][key]) : 0;
      if (std::string_view(key) == "memory.peak")
        total = std::max(total, value);
      else
        add(total, value);
      group["counters"][key] = total;
    }
  }
  raw.erase("actor_lifetime_counters");
  raw["actor_role_totals"] = groups;
  raw["actor_peak_scope"] = "Maximum individual actor memory.peak per role, "
                            "not simultaneous aggregate memory";
  return raw;
}
void validate_phase(const json &request) {
  const auto mode = request.at("phase").get<std::string>();
  const auto &status = request.at("status");
  need(status.at("passed").is_boolean(), "Expected phase Boolean verdict");
  need(request.at("case").is_string() &&
           !request.at("case").get<std::string>().empty(),
       "Expected phase case name");
  if (mode == "datanode-failure" && status.at("passed") == false) {
    const auto &repair = request.at("repair");
    need(repair.is_object() && repair.at("passed") == true &&
             request.at("failed_case") == request.at("case"),
         "Failed DataNode case requires recovery of that exact run");
  } else
    need(status.at("passed") == true, "Newest required phase failed");
}
} // namespace
nlohmann::json verify_topology(std::string_view mode,
                              const nlohmann::json &request);

nlohmann::json verify_fault(std::string_view mode,
                            const nlohmann::json &request);

int main(int argc, char **argv) {
  try {
    need(argc == 2 || argc == 4,
         "Usage: hdfs-phase-evidence parse|memory|compact|validate-phase < "
         "JSON; doris-topology|hdfs-replicas|hdfs-recovered; summarize ROOT PHASE");
    const std::string_view mode(argv[1]);
    json result;
    if (mode == "--source-sha256") {
      need(argc == 2, "Invalid source request");
      std::cout << HDFS_PHASE_SOURCE_SHA256 << '\n';
    } else {
      if (mode == "summarize") {
        need(argc == 4, "Missing phase path");
        result = summarize(fs::absolute(argv[2]), fs::absolute(argv[3]));
      } else {
        need(argc == 2, "Unexpected phase arguments");
        std::string body;
        std::array<char, 65536> buffer{};
        while (std::cin.read(buffer.data(), buffer.size()) ||
               std::cin.gcount()) {
          need(body.size() + static_cast<std::size_t>(std::cin.gcount()) <=
                   limit,
               "Phase request exceeds 8 MiB");
          body.append(buffer.data(),
                      static_cast<std::size_t>(std::cin.gcount()));
        }
        need(std::cin.eof() && !std::cin.bad(), "Phase request read failed");
        const auto request = parse(body);
        if (mode == "parse")
          result = cgroups(request.at("text").get<std::string>());
        else if (mode == "memory")
          result = memory(request.at("value").get<std::string>());
        else if (mode == "compact")
          result = compact(request);
        else if (mode == "validate-phase") {
          validate_phase(request);
          result = true;
        } else if (mode.starts_with("fault-"))
          result = verify_fault(mode, request);
        else
          result = verify_topology(mode, request);
      }
      std::cout << result.dump(2) << '\n';
    }
    std::cout.flush();
    return std::cout ? 0 : 1;
  } catch (const std::exception &error) {
    std::cerr << "hdfs-phase-evidence: " << error.what() << '\n';
    return 2;
  }
}
