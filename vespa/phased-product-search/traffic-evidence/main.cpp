#include <algorithm>
#include <array>
#include <cerrno>
#include <cmath>
#include <cstdint>
#include <fcntl.h>
#include <filesystem>
#include <functional>
#include <iostream>
#include <limits>
#include <map>
#include <nlohmann/json.hpp>
#include <optional>
#include <set>
#include <stdexcept>
#include <string>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

namespace {
namespace fs = std::filesystem;
using Json = nlohmann::json;
using Count = std::int64_t;
void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
Count integer(const Json &value) {
  require(
      value.is_number_integer() &&
          (!value.is_number_unsigned() ||
           value.get<std::uint64_t>() <= static_cast<std::uint64_t>(INT64_MAX)),
      "Expected exact signed traffic integer");
  return value.get<Count>();
}
double number(const Json &value) {
  require(value.is_number(), "Expected numeric traffic observation");
  const auto result = value.get<double>();
  require(std::isfinite(result), "Nonfinite traffic observation");
  return result;
}
int compare(const Json &a, const Json &b) {
  if (a.is_number_integer() && b.is_number_integer()) {
    const auto left = integer(a), right = integer(b);
    return (left > right) - (left < right);
  }
  if (a.is_number_integer()) {
    const auto left = integer(a);
    const auto right = number(b);
    if (right >= 0x1p63)
      return -1;
    if (right < -0x1p63)
      return 1;
    const auto whole = static_cast<Count>(right);
    if (left != whole)
      return (left > whole) - (left < whole);
    const auto converted = static_cast<double>(left);
    return (converted > right) - (converted < right);
  }
  if (b.is_number_integer())
    return -compare(b, a);
  const auto left = number(a), right = number(b);
  return (left > right) - (left < right);
}
bool less(const Json &a, const Json &b) { return compare(a, b) < 0; }
Count add(Count a, Count b) {
  require((b >= 0 && a <= INT64_MAX - b) || (b < 0 && a >= INT64_MIN - b),
          "Traffic counter overflow");
  return a + b;
}
Json difference(const Json &a, const Json &b) {
  if (a.is_number_integer() && b.is_number_integer()) {
    const auto left = integer(a), right = integer(b);
    require((right >= 0 && left >= INT64_MIN + right) ||
                (right < 0 && left <= INT64_MAX + right),
            "Traffic time overflow");
    return left - right;
  }
  const auto result = number(a) - number(b);
  require(std::isfinite(result), "Traffic time overflow");
  return result;
}
double rate(std::size_t count, double seconds) {
  const auto value = static_cast<double>(count) / seconds;
  require(std::isfinite(value), "Traffic rate overflow");
  return value;
}
bool truth(const Json &v) {
  if (v.is_null())
    return false;
  if (v.is_boolean())
    return v.get<bool>();
  if (v.is_number())
    return number(v) != 0;
  if (v.is_string())
    return !v.get_ref<const std::string &>().empty();
  return !v.empty();
}
Json maximum(const std::vector<Json> &values, Json fallback = 0) {
  if (values.empty())
    return fallback;
  auto result = values.front();
  for (const auto &v : values)
    if (less(result, v))
      result = v;
  return result;
}

auto mtime(const struct stat &s) {
#ifdef __APPLE__
  return s.st_mtimespec;
#else
  return s.st_mtim;
#endif
}
auto ctime(const struct stat &s) {
#ifdef __APPLE__
  return s.st_ctimespec;
#else
  return s.st_ctim;
#endif
}
bool stamp(const struct stat &a, const struct stat &b) {
  return mtime(a).tv_sec == mtime(b).tv_sec &&
         mtime(a).tv_nsec == mtime(b).tv_nsec &&
         ctime(a).tv_sec == ctime(b).tv_sec &&
         ctime(a).tv_nsec == ctime(b).tv_nsec;
}
void records(const fs::path &path,
             const std::function<void(const Json &)> &consume) {
  struct stat named{};
  if (::lstat(path.c_str(), &named) < 0) {
    require(errno == ENOENT, "Cannot inspect traffic journal");
    return;
  }
  require(S_ISREG(named.st_mode) && fs::canonical(path) == path,
          "Expected unlinked regular traffic journal");
  const int fd =
      ::open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
  require(fd >= 0, "Cannot open traffic journal");
  struct Close {
    int fd;
    ~Close() { ::close(fd); }
  } close{fd};
  struct stat initial{};
  require(::fstat(fd, &initial) == 0 && S_ISREG(initial.st_mode) &&
              initial.st_size >= 0 && initial.st_dev == named.st_dev &&
              initial.st_ino == named.st_ino,
          "Traffic journal changed before capture");
  // Capture exactly the initial byte prefix, like records(). A failed
  // controller can report while an actor is still appending; later bytes belong
  // to a later report.
  auto remaining = initial.st_size;
  std::array<char, 65536> buffer{};
  std::string line;
  while (remaining > 0) {
    ssize_t size;
    do {
      size =
          ::read(fd, buffer.data(), std::min<off_t>(remaining, buffer.size()));
    } while (size < 0 && errno == EINTR);
    require(size > 0, "Truncated traffic journal capture");
    remaining -= size;
    for (ssize_t i = 0; i < size; ++i) {
      if (buffer[i] == '\n') {
        if (!line.empty()) {
          require(line.find('\0') == line.npos, "NUL in traffic frame");
          consume(Json::parse(line));
        }
        line.clear();
      } else {
        require(line.size() < 64 * 1024 * 1024, "Traffic frame exceeds 64 MiB");
        line.push_back(buffer[i]);
      }
    }
  }
  require(line.empty(), "Incomplete durable traffic journal");
  struct stat after{}, current{};
  require(::fstat(fd, &after) == 0 && ::lstat(path.c_str(), &current) == 0 &&
              S_ISREG(current.st_mode) && fs::canonical(path) == path &&
              current.st_dev == initial.st_dev &&
              current.st_ino == initial.st_ino &&
              after.st_size >= initial.st_size &&
              current.st_size >= initial.st_size &&
              (after.st_size > initial.st_size || stamp(initial, after)) &&
              (current.st_size > initial.st_size || stamp(initial, current)),
          "Traffic journal changed during capture");
}

struct Event {
  std::string stage;
  Json time, seconds, age;
  Count rows = 0, attempts = 1;
  bool error = false;
};
Event event(const Json &row, bool writer) {
  Event e;
  e.stage = row.at("stage").get<std::string>();
  e.time = row.at("time");
  number(e.time);
  e.seconds = row.value("seconds", Json());
  e.age = row.value("ack_age_seconds", Json());
  if (writer && (e.stage == "attempt" || e.stage == "ack" ||
                 e.stage == "ambiguous" || e.stage == "rejected")) {
    require(row.at("rows").is_array(), "Expected writer rows");
    e.rows = static_cast<Count>(row.at("rows").size());
  }
  if (!writer) {
    e.attempts = integer(row.value("attempts", Json(1)));
    e.error = truth(row.value("error", Json()));
  }
  return e;
}
struct Request {
  Event first;
  std::set<std::string> outcomes;
};
Json distribution(const std::vector<Json> &seconds) {
  Json result = {{"count", seconds.size()}};
  if (seconds.empty())
    return result;
  std::vector<Json> samples;
  for (const auto &value : seconds) {
    if (value.is_number_integer()) {
      const auto n = integer(value);
      require(n >= INT64_MIN / 1000 && n <= INT64_MAX / 1000,
              "Latency integer overflow");
      samples.emplace_back(n * 1000);
    } else {
      const auto n = number(value) * 1000;
      require(std::isfinite(n), "Latency overflow");
      samples.emplace_back(n);
    }
  }
  std::stable_sort(samples.begin(), samples.end(),
                   [](const auto &a, const auto &b) { return less(a, b); });
  for (const auto p : {50, 99}) {
    const auto rank = static_cast<std::size_t>(
        std::ceil(static_cast<double>(samples.size() * p) / 100));
    result["p" + std::to_string(p) + "_ms"] = samples.at(rank - 1);
  }
  result["max_ms"] = samples.back();
  return result;
}
Json summarize(const fs::path &directory) {
  require(
      directory.is_absolute() && directory == directory.lexically_normal() &&
          fs::canonical(directory) == directory && fs::is_directory(directory),
      "Expected a physical traffic directory");
  std::vector<Event> writes, reads;
  std::vector<Json> marks, times;
  std::map<std::string, std::size_t> request_ids;
  std::vector<Request> requests;
  records(directory / "writer.jsonl", [&](const Json &row) {
    auto e = event(row, true);
    times.push_back(e.time);
    writes.push_back(e);
    if (e.stage == "ack" || e.stage == "ambiguous" || e.stage == "rejected") {
      const auto id = row.value("request_id", Json());
      std::string key;
      if (truth(id)) {
        require(id.is_string(), "Expected writer request ID");
        key = "id:" + id.get<std::string>();
      } else {
        const auto version = integer(row.at("rows").at(0).at("version"));
        key =
            Json::array({version, row.at("server").get<std::string>()}).dump();
      }
      auto [found, inserted] = request_ids.try_emplace(key, requests.size());
      if (inserted)
        requests.push_back(Request{e, {}});
      requests.at(found->second).outcomes.insert(e.stage);
    }
  });
  records(directory / "reader.jsonl", [&](const Json &row) {
    auto e = event(row, false);
    times.push_back(e.time);
    reads.push_back(std::move(e));
  });
  records(directory / "phases.jsonl", [&](const Json &row) {
    number(row.at("time"));
    row.at("phase").get<std::string>();
    marks.push_back(row);
  });
  const auto last = maximum(times);
  if (!marks.empty() && marks.back().at("phase") != "verified" &&
      marks.back().at("phase") != "aborted" &&
      less(marks.back().at("time"), last))
    marks.push_back({{"phase", "last_durable_observation"},
                     {"time", std::nextafter(number(last), INFINITY)}});
  Json phases = Json::object();
  for (std::size_t i = 1; i < marks.size(); ++i) {
    const auto start = marks[i - 1].at("time"), end = marks[i].at("time"),
               duration = difference(end, start);
    const auto seconds = number(duration);
    require(seconds > 0, "Traffic phase duration must be positive");
    auto selected = [&](const Event &e) {
      return !less(e.time, start) && less(e.time, end);
    };
    Json phase = {{"seconds", duration}};
    for (const auto *stage : {"ack", "ambiguous", "rejected"}) {
      Count rows = 0;
      for (const auto &e : writes)
        if (e.stage == stage && selected(e))
          rows = add(rows, e.rows);
      phase[stage] = {
          {"rows", rows},
          {"rows_per_second", rate(static_cast<std::size_t>(rows), seconds)}};
    }
    std::vector<Json> all, good, bad;
    for (const auto &request : requests)
      if (selected(request.first)) {
        all.push_back(request.first.seconds);
        (request.outcomes == std::set<std::string>{"ack"} ? good : bad)
            .push_back(request.first.seconds);
      }
    phase["write_requests"] = distribution(all);
    phase["successful_write_requests"] = distribution(good);
    phase["unresolved_or_rejected_write_requests"] = distribution(bad);
    for (const auto *stage :
         {"search", "search_error", "get", "get_error", "stale"}) {
      std::vector<Json> samples;
      for (const auto &e : reads)
        if (e.stage == stage && selected(e))
          samples.push_back(e.seconds);
      auto value = distribution(samples);
      value["operations_per_second"] = rate(samples.size(), seconds);
      phase[stage] = value;
    }
    for (const auto *stage : {"stale_search_hit", "partial_search_hit"}) {
      Count count = 0;
      for (const auto &e : reads)
        if (e.stage == stage && selected(e))
          ++count;
      phase[stage] = {{"count", count},
                      {"observations_per_second",
                       rate(static_cast<std::size_t>(count), seconds)}};
    }
    Count attempts = 0, failed_attempts = 0;
    std::vector<Json> ages;
    for (const auto &e : reads)
      if (selected(e)) {
        if (e.attempts > 1)
          attempts = add(attempts, e.attempts - 1);
        if ((e.stage == "search" || e.stage == "get" || e.stage == "stale") &&
            e.error)
          ++failed_attempts;
        if (e.stage == "stale")
          ages.push_back(e.age);
      }
    phase["additional_read_attempts"] = attempts;
    phase["successful_operations_with_failed_attempts"] = failed_attempts;
    phase["stale_ack_age"] = distribution(ages);
    phases[marks[i - 1].at("phase").get<std::string>()] = std::move(phase);
  }
  Json gaps = Json::object();
  for (const auto *stage : {"search", "get", "ack"}) {
    const auto &source = std::string_view(stage) == "ack" ? writes : reads;
    std::vector<Json> points, observed;
    if (!marks.empty())
      points.push_back(marks.front().at("time"));
    for (const auto &e : source) {
      observed.push_back(e.time);
      if (e.stage == stage)
        points.push_back(e.time);
    }
    if (!marks.empty() && !points.empty()) {
      auto end = maximum(observed, marks.front().at("time"));
      if (std::string_view(stage) == "ack")
        for (const auto &mark : marks)
          if (mark.at("phase") == "reconcile") {
            end = mark.at("time");
            break;
          }
      points.push_back(end);
    }
    std::vector<Json> intervals;
    for (std::size_t i = 1; i < points.size(); ++i)
      intervals.push_back(difference(points[i], points[i - 1]));
    gaps[stage] = maximum(intervals);
  }
  Json totals = Json::object(), operations = Json::object();
  Count pending = 0;
  for (const auto *stage : {"attempt", "ack", "ambiguous", "rejected"}) {
    Count rows = 0;
    for (const auto &e : writes)
      if (e.stage == stage)
        rows = add(rows, e.rows);
    totals[stage] = rows;
    pending = add(pending, std::string_view(stage) == "attempt" ? rows : -rows);
  }
  for (const auto *stage :
       {"search", "search_error", "get", "get_error", "stale", "wrong",
        "stale_search_hit", "partial_search_hit"}) {
    Count count = 0;
    for (const auto &e : reads)
      if (e.stage == stage)
        ++count;
    operations[stage] = count;
  }
  return {{"phases", phases},
          {"writer_rows", totals},
          {"pending_outcome_rows", pending},
          {"completion_gap_scope",
           "from baseline to writer-stop reconciliation marker (ACK) or last "
           "durable role observation; intentional post-writer-stop "
           "reconciliation excluded"},
          {"read_operations", operations},
          {"longest_successful_completion_gap_seconds", gaps},
          {"write_request_latency_samples", requests.size()},
          {"scope", "rate-limited fault observations; API latency excludes "
                    "local journal fsync; not a capacity benchmark"}};
}
} // namespace
int main(int argc, char **argv) {
  try {
    require(argc == 2,
            "Usage: vespa-traffic-evidence DIRECTORY | --source-sha256");
    if (std::string_view(argv[1]) == "--source-sha256")
      std::cout << TRAFFIC_SOURCE_SHA256 << '\n';
    else
      std::cout << summarize(fs::absolute(argv[1])).dump() << '\n';
    std::cout.flush();
    return std::cout ? 0 : 2;
  } catch (const std::exception &e) {
    std::cerr << "vespa-traffic-evidence: " << e.what() << '\n';
    return 2;
  }
}
