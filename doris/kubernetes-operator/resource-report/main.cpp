// Offline reduction of the operator example's captured kubelet and cgroup
// evidence.
#include "curation.hpp"
#include <algorithm>
#include <array>
#include <charconv>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <limits>
#include <map>
#include <nlohmann/json.hpp>
#include <optional>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

namespace {
using nlohmann::json;
namespace fs = std::filesystem;
using Count = std::uint64_t;
constexpr std::size_t limit = 4 * 1024 * 1024;
void need(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
Count count(const json &value) {
  need(value.is_number_unsigned(), "Expected exact nonnegative counter");
  return value.get<Count>();
}
Count integer(std::string_view value) {
  Count result{};
  const auto [end, error] =
      std::from_chars(value.data(), value.data() + value.size(), result);
  need(error == std::errc{} && end == value.data() + value.size(),
       "Invalid native counter");
  return result;
}
void add(Count &total, Count value) {
  need(value <= std::numeric_limits<Count>::max() - total,
       "Resource counter overflow");
  total += value;
}
json parse(std::string_view raw) {
  need(raw.find('\0') == raw.npos, "NUL in resource evidence");
  std::vector<std::set<std::string>> keys;
  return json::parse(
      raw, [&](int depth, json::parse_event_t event, json &value) {
        need(depth <= 64, "Excessive resource nesting");
        if (event == json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == json::parse_event_t::object_end)
          keys.pop_back();
        else if (event == json::parse_event_t::key)
          need(keys.back().insert(value.get<std::string>()).second,
               "Duplicate resource field");
        return true;
      });
}
void unlinked(const fs::path &path) {
  need(path.is_absolute() && path == path.lexically_normal(),
       "Noncanonical evidence path");
  for (auto p = path; p != p.root_path(); p = p.parent_path())
    need(!fs::is_symlink(fs::symlink_status(p)), "Linked resource evidence");
}
void owned(const fs::path &root, const fs::path &path) {
  unlinked(root);
  unlinked(path);
  const auto relative = path.lexically_relative(root / "results");
  need(fs::is_directory(root) && !relative.empty() && *relative.begin() != "..",
       "Evidence outside example results");
}
std::ifstream open(const fs::path &path) {
  unlinked(path);
  need(fs::is_regular_file(path), "Expected regular resource evidence");
  std::ifstream stream(path, std::ios::binary);
  need(bool(stream), "Cannot open resource evidence");
  return stream;
}
std::string read(const fs::path &path) {
  auto stream = open(path);
  std::string value;
  std::array<char, 65536> buffer{};
  while (stream.read(buffer.data(), buffer.size()) || stream.gcount()) {
    need(value.size() + static_cast<std::size_t>(stream.gcount()) <= limit,
         "Oversized native resource receipt");
    value.append(buffer.data(), static_cast<std::size_t>(stream.gcount()));
  }
  need(stream.eof() && !stream.bad(), "Native resource read failed");
  return value;
}
std::optional<Count> optional_count(const json &object, const char *name) {
  const auto found = object.find(name);
  if (found == object.end() || found->is_null())
    return {};
  return count(*found);
}
json object(const json &value, const char *name) {
  const auto found = value.find(name);
  if (found == value.end())
    return json::object();
  need(found->is_object(), "Expected kubelet resource object");
  return *found;
}
// Kubelet timestamps are RFC3339. Match datetime.fromisoformat().timestamp():
// discard fractional digits beyond microseconds, then round the integer total
// once.
std::optional<double> timestamp(const json &cpu) {
  const auto found = cpu.find("time");
  if (found == cpu.end() || found->is_null() || *found == "")
    return {};
  const auto text = found->get<std::string>();
  static const std::regex pattern(
      R"(^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(Z|[+-]\d{2}:\d{2})$)");
  std::smatch match;
  need(std::regex_match(text, match, pattern),
       "Expected timezone-qualified RFC3339 kubelet time");
  auto number = [&](int field) {
    return static_cast<int>(integer(match[field].str()));
  };
  const std::chrono::year_month_day date{
      std::chrono::year(number(1)),
      std::chrono::month(static_cast<unsigned>(number(2))),
      std::chrono::day(static_cast<unsigned>(number(3)))};
  need(number(1) >= 1 && date.ok() && number(4) < 24 && number(5) < 60 &&
           number(6) < 60,
       "Invalid kubelet calendar time");
  auto seconds = std::chrono::duration_cast<std::chrono::seconds>(
                     std::chrono::sys_days(date).time_since_epoch())
                     .count() +
                 number(4) * 3600 + number(5) * 60 + number(6);
  const auto zone = match[8].str();
  if (zone != "Z") {
    const auto hours = integer(std::string_view(zone).substr(1, 2));
    const auto minutes = integer(std::string_view(zone).substr(4, 2));
    need(hours < 24 && minutes < 60, "Invalid kubelet timezone");
    const auto offset = static_cast<std::int64_t>(hours * 3600 + minutes * 60);
    seconds -= zone[0] == '+' ? offset : -offset;
  }
  auto fraction = match[7].str().substr(0, 6);
  fraction.resize(6, '0');
  const auto microseconds =
      seconds * 1000000 + static_cast<std::int64_t>(integer(fraction));
  return static_cast<double>(microseconds) / 1e6;
}
struct Point {
  std::optional<double> time;
  std::optional<Count> cpu;
};
struct Actor {
  std::string name, uid;
  std::optional<Point> previous;
  std::optional<Count> working_set, rss;
  Count samples{}, cpu{}, resets{}, suppressed{};
  std::vector<double> rates;
};
void maximum(std::optional<Count> &peak, std::optional<Count> value) {
  if (value && (!peak || *peak < *value))
    peak = value;
}
json history(const fs::path &root, const fs::path &path) {
  owned(root, path);
  auto stream = open(path);
  std::vector<char> line(limit + 2);
  std::vector<Actor> actors;
  std::map<std::string, std::size_t> positions;
  while (stream.peek() != std::char_traits<char>::eof()) {
    stream.getline(line.data(), static_cast<std::streamsize>(line.size()));
    need(!stream.fail() && !stream.eof(),
         "Oversized or incomplete kubelet record");
    const auto size = static_cast<std::size_t>(stream.gcount()) - 1;
    need(size <= limit, "Oversized kubelet record");
    const auto row = parse(std::string_view(line.data(), size));
    need(row.at("nodes").is_array(), "Expected kubelet nodes");
    for (const auto &node : row.at("nodes")) {
      const auto pods = node.value("pods", json::array());
      need(pods.is_array(), "Expected kubelet pods");
      for (const auto &pod : pods) {
        const auto uid = pod.at("podRef").at("uid").get<std::string>();
        const auto name = pod.at("podRef").at("name").get<std::string>();
        need(!uid.empty() && !name.empty(), "Missing pod identity");
        if (!positions.contains(uid)) {
          positions[uid] = actors.size();
          Actor actor;
          actor.name = name;
          actor.uid = uid;
          actors.push_back(std::move(actor));
        }
        auto &actor = actors.at(positions.at(uid));
        need(actor.name == name, "Pod UID changed name");
        const auto cpu = object(pod, "cpu"), memory = object(pod, "memory");
        const Point now{timestamp(cpu),
                        optional_count(cpu, "usageCoreNanoSeconds")};
        ++actor.samples;
        maximum(actor.working_set, optional_count(memory, "workingSetBytes"));
        maximum(actor.rss, optional_count(memory, "rssBytes"));
        if (actor.previous) {
          const auto &before = *actor.previous;
          // Suppression precedes reset accounting, exactly as in the old
          // publisher.
          if (!before.time || !now.time || !before.cpu || !now.cpu ||
              *now.time - *before.time < 0.05)
            ++actor.suppressed;
          else if (*now.cpu < *before.cpu)
            ++actor.resets;
          else {
            const auto delta = *now.cpu - *before.cpu;
            add(actor.cpu, delta);
            const auto rate =
                static_cast<double>(delta) / (*now.time - *before.time) / 1e7;
            need(std::isfinite(rate), "Nonfinite kubelet CPU rate");
            actor.rates.push_back(rate);
          }
        }
        actor.previous = now;
      }
    }
  }
  need(stream.eof() && !stream.bad(), "Kubelet stream read failed");
  json summaries = json::array();
  for (const auto &actor : actors) {
    summaries.push_back(
        {{"pod", actor.name},
         {"pod_uid", actor.uid},
         {"samples", actor.samples},
         {"observed_cpu_core_seconds_lower_bound",
          static_cast<double>(actor.cpu) / 1e9},
         {"cpu_interval_rates", actor.rates},
         {"sampled_cpu_peak_pct_one_core",
          actor.rates.empty() ? json()
                              : json(*std::max_element(actor.rates.begin(),
                                                       actor.rates.end()))},
         {"sampled_working_set_max_bytes",
          actor.working_set ? json(*actor.working_set) : json()},
         {"sampled_rss_max_bytes", actor.rss ? json(*actor.rss) : json()},
         {"observed_cpu_counter_resets", actor.resets},
         {"suppressed_stale_or_invalid_cpu_intervals", actor.suppressed}});
  }
  return {{"history", path.lexically_relative(root).string()},
          {"actors", summaries}};
}
Count match_count(const std::string &text, const std::regex &pattern) {
  std::smatch match;
  need(std::regex_search(text, match, pattern),
       "Missing native cgroup counter");
  return integer(match[1].str());
}
json native(const fs::path &root, const fs::path &directory) {
  owned(root, directory);
  need(fs::is_directory(directory), "Expected native capture directory");
  json storage = json::object(), cgroups = json::object();
  std::set<std::string> expected;
  for (const auto *kind : {"fe", "be"})
    for (int i = 0; i < 3; ++i)
      expected.insert(std::string("orders-") + kind + '-' + std::to_string(i));
  for (const auto &entry : fs::directory_iterator(directory)) {
    const auto name = entry.path().filename().string();
    for (const auto *suffix : {"-disk.txt", "-cgroup.txt"})
      if (name.ends_with(suffix)) {
        const auto role = name.substr(
            0, name.size() - std::char_traits<char>::length(suffix));
        need(expected.contains(role), "Unknown native resource role");
        const auto raw = read(entry.path());
        need(raw.find('\0') == raw.npos, "NUL in native resource receipt");
        if (std::string_view(suffix) == "-disk.txt") {
          std::istringstream lines(raw);
          std::string first, second, logical, allocated;
          need(bool(std::getline(lines, first)) &&
                   bool(std::getline(lines, second)),
               "Missing native disk rows");
          std::istringstream a(first), b(second);
          need(bool(a >> logical) && bool(b >> allocated),
               "Missing native disk counter");
          const auto kib = integer(allocated);
          need(kib <= std::numeric_limits<Count>::max() / 1024,
               "Allocated storage overflow");
          storage[role] = {{"logical_directory_bytes", integer(logical)},
                           {"allocated_directory_bytes", kib * 1024}};
        } else {
          json io = nullptr;
          if (std::regex_search(raw, std::regex(R"(\brbytes=)"))) {
            io = {{"rbytes", Count{}},
                  {"wbytes", Count{}},
                  {"rios", Count{}},
                  {"wios", Count{}}};
            const std::regex metric(R"(\b(rbytes|wbytes|rios|wios)=([^\s]+))");
            for (auto item =
                     std::sregex_iterator(raw.begin(), raw.end(), metric);
                 item != std::sregex_iterator(); ++item) {
              const auto key = (*item)[1].str();
              auto value = count(io[key]);
              add(value, integer((*item)[2].str()));
              io[key] = value;
            }
          }
          cgroups[role] = {
              {"current_container_cpu_core_seconds",
               static_cast<double>(
                   match_count(raw, std::regex(R"(^usage_usec ([^\r\n]+)\r?$)",
                                               std::regex::multiline))) /
                   1e6},
              {"current_container_native_charged_memory_peak_bytes",
               match_count(raw,
                           std::regex(R"(^memory\.peak\r?\n([^\r\n]+)\r?$)",
                                      std::regex::multiline))},
              {"current_container_lifetime_io", io}};
        }
      }
  }
  need(storage.size() == expected.size() && cgroups.size() == expected.size(),
       "Missing native resource roles");
  return {{"storage", storage}, {"cgroups", cgroups}};
}
} // namespace
namespace operator_evidence {
nlohmann::json json_text(std::string_view text) { return parse(text); }
std::string text_file(const fs::path &path) {
  try {
    const auto raw = read(path);
    std::string text;
    text.reserve(raw.size());
    for (std::size_t i = 0; i < raw.size(); ++i) {
      if (raw[i] == '\r') {
        text += '\n';
        if (i + 1 < raw.size() && raw[i + 1] == '\n')
          ++i;
      } else
        text += raw[i];
    }
    return text;
  } catch (const std::exception &error) {
    throw std::runtime_error(path.string() + ": " + error.what());
  }
}
nlohmann::json json_file(const fs::path &path) {
  return parse(text_file(path));
}
nlohmann::json native_resources(const fs::path &root, const fs::path &path) {
  return native(root, path);
}
nlohmann::json resource_history(const fs::path &root, const fs::path &path) {
  return history(root, path);
}
} // namespace operator_evidence
nlohmann::json verify_topology(const nlohmann::json &request);
nlohmann::json verify_recovery(const nlohmann::json &request);

int main(int argc, char **argv) {
  try {
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256")
      std::cout << DORIS_OPERATOR_RESOURCE_SOURCE_SHA256 << '\n';
    else if (argc == 4 && std::string_view(argv[1]) == "curate") {
      const auto root = fs::path(argv[2]);
      unlinked(root);
      need(fs::canonical(root) == root, "Expected physical operator checkout");
      std::cout << operator_evidence::curate(root, argv[3]).dump(2) << '\n';
    } else if (argc == 2 && (std::string_view(argv[1]) == "topology" ||
                             std::string_view(argv[1]) == "recovery")) {
      constexpr std::size_t limit = 2 * 1024 * 1024;
      std::string frame(limit + 1, '\0');
      std::cin.read(frame.data(), static_cast<std::streamsize>(frame.size()));
      frame.resize(static_cast<std::size_t>(std::cin.gcount()));
      need(!std::cin.bad() && frame.size() <= limit &&
               frame.find('\0') == frame.npos,
           "Invalid Doris evidence request frame");
      const auto request = json::parse(frame);
      const auto value = std::string_view(argv[1]) == "topology"
                             ? verify_topology(request)
                             : verify_recovery(request);
      std::cout << value.dump() << '\n';
    } else {
      need(argc == 4, "Usage: doris-operator-resources history|native ROOT "
                      "PATH | topology | recovery | curate ROOT TESTED_AT");
      const auto root = fs::absolute(argv[2]), path = fs::absolute(argv[3]);
      json result;
      if (std::string_view(argv[1]) == "history")
        result = history(root, path);
      else {
        need(std::string_view(argv[1]) == "native", "Unknown resource mode");
        result = native(root, path);
      }
      std::cout << result.dump(2) << '\n';
    }
    std::cout.flush();
    return std::cout ? 0 : 1;
  } catch (const std::exception &error) {
    std::cerr << "doris-operator-resources: " << error.what() << '\n';
    return 2;
  }
}
