// Completed operation-history records and recovery observation windows only.
// PostgreSQL/ANN/full-copy verification and mutation transport remain separate.
#include <algorithm>
#include <array>
#include <cerrno>
#include <charconv>
#include <cmath>
#include <cstdint>
#include <fcntl.h>
#include <filesystem>
#include <iostream>
#include <iterator>
#include <limits>
#include <nlohmann/json.hpp>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

namespace {
namespace fs = std::filesystem;
using Json = nlohmann::ordered_json;
constexpr std::size_t frame_limit = 32 * 1024 * 1024;
void require(bool yes, const char *message) {
  if (!yes)
    throw std::runtime_error(message);
}
double number(const Json &value) {
  require(value.is_number(), "Expected numeric history observation");
  if (value.is_number_unsigned())
    require(value.get<std::uint64_t>() <= (1ULL << 53),
            "Integer observation is outside exact binary64 range");
  else if (value.is_number_integer())
    require(value.get<std::int64_t>() >= -(1LL << 53) &&
                value.get<std::int64_t>() <= (1LL << 53),
            "Integer observation is outside exact binary64 range");
  const auto result = value.get<double>();
  require(std::isfinite(result), "Nonfinite history observation");
  return result;
}
Json difference(const Json &a, const Json &b) {
  const auto delta = number(a) - number(b);
  require(std::isfinite(delta), "Nonfinite history interval");
  if (a.is_number_integer() && b.is_number_integer())
    return a.get<std::int64_t>() - b.get<std::int64_t>();
  return delta;
}
std::string text(const Json &value) {
  require(value.is_string(), "Expected history stage string");
  return value.get<std::string>();
}
std::uint64_t count(const Json &value) {
  require(value.is_number_integer() &&
              (value.is_number_unsigned() || value.get<std::int64_t>() >= 0),
          "Expected nonnegative history count");
  return value.get<std::uint64_t>();
}
Json parse(std::string_view raw) {
  require(raw.find('\0') == raw.npos, "Raw NUL in history JSON");
  std::vector<std::set<std::string>> keys;
  auto result =
      Json::parse(raw, [&](int depth, Json::parse_event_t event, Json &value) {
        require(depth <= 64, "History JSON exceeds 64 levels");
        if (event == Json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == Json::parse_event_t::object_end)
          keys.pop_back();
        else if (event == Json::parse_event_t::key)
          require(keys.back().insert(value.get<std::string>()).second,
                  "Duplicate history JSON field");
        else if (event == Json::parse_event_t::value && value.is_number_float())
          number(value);
        return true;
      });
  // Refuse the library's integer-to-double overflow fallback, preserving exact
  // body/version integers instead of publishing rounded values.
  bool quoted = false;
  for (std::size_t i = 0; i < raw.size(); ++i) {
    if (raw[i] == '\\' && quoted) {
      ++i;
      continue;
    }
    if (raw[i] == '"') {
      quoted = !quoted;
      continue;
    }
    if (quoted || (raw[i] != '-' && (raw[i] < '0' || raw[i] > '9')))
      continue;
    const auto start = i;
    while (i + 1 < raw.size() &&
           std::string_view("0123456789.eE+-").find(raw[i + 1]) !=
               std::string_view::npos)
      ++i;
    const auto token = raw.substr(start, i - start + 1);
    if (token.find_first_of(".eE") != token.npos)
      continue;
    std::errc error;
    if (token.front() == '-') {
      std::int64_t n{};
      error = std::from_chars(token.data(), token.data() + token.size(), n).ec;
    } else {
      std::uint64_t n{};
      error = std::from_chars(token.data(), token.data() + token.size(), n).ec;
    }
    require(error == std::errc{},
            "History integer exceeds signed/unsigned 64 bits");
  }
  return result;
}
void unlinked(const fs::path &path) {
  require(path.is_absolute() && path == path.lexically_normal() &&
              path.string().find('\0') == std::string::npos,
          "Expected normalized absolute history path");
  for (const auto &part : path)
    require(part != "..", "Parent traversal in history path");
  for (auto at = path; !at.empty(); at = at.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(at)), "Linked history ancestry");
    if (at == at.root_path())
      break;
  }
}
bool same_times(const struct stat &a, const struct stat &b) {
#ifdef __APPLE__
  const auto am = a.st_mtimespec, ac = a.st_ctimespec, bm = b.st_mtimespec,
             bc = b.st_ctimespec;
#else
  const auto am = a.st_mtim, ac = a.st_ctim, bm = b.st_mtim, bc = b.st_ctim;
#endif
  return am.tv_sec == bm.tv_sec && am.tv_nsec == bm.tv_nsec &&
         ac.tv_sec == bc.tv_sec && ac.tv_nsec == bc.tv_nsec;
}
// Capture the byte prefix visible on an opened regular append journal. Later
// appends do not extend this invocation; an incomplete final record is omitted
// exactly as in the old `line.endswith("\n")` parser.
Json records(const fs::path &root, const fs::path &path) {
  unlinked(root);
  unlinked(path);
  const auto relative = path.lexically_relative(root / "results");
  require(!relative.empty() &&
              std::ranges::none_of(
                  relative, [](const auto &part) { return part == ".."; }),
          "History escaped example results");
  struct stat named{};
  if (::lstat(path.c_str(), &named) < 0) {
    require(errno == ENOENT, "Cannot inspect history journal");
    return Json::array();
  }
  require(S_ISREG(named.st_mode), "History journal is not regular");
  const int fd =
      ::open(path.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
  require(fd >= 0, "Cannot open history journal");
  struct Close {
    int fd;
    ~Close() { ::close(fd); }
  } close{fd};
  struct stat before{};
  require(::fstat(fd, &before) == 0 && S_ISREG(before.st_mode) &&
              before.st_dev == named.st_dev && before.st_ino == named.st_ino &&
              before.st_size >= 0,
          "History journal changed before capture");
  std::array<char, 65536> buffer{};
  std::string line;
  Json result = Json::array();
  bool carriage_return = false;
  off_t offset = 0;
  while (offset < before.st_size) {
    const auto remaining = static_cast<std::uint64_t>(before.st_size - offset);
    const auto wanted = static_cast<std::size_t>(
        std::min<std::uint64_t>(remaining, buffer.size()));
    ssize_t size;
    do {
      size = ::read(fd, buffer.data(), wanted);
    } while (size < 0 && errno == EINTR);
    require(size > 0, "History journal shortened during capture");
    offset += size;
    for (ssize_t i = 0; i < size; ++i) {
      const auto c = buffer[i];
      if (c == '\n' && carriage_return) {
        carriage_return = false;
        continue;
      }
      if (c == '\n' || c == '\r') {
        result.push_back(parse(line));
        line.clear();
        carriage_return = c == '\r';
      } else {
        carriage_return = false;
        require(line.size() < frame_limit, "History record exceeds 32 MiB");
        line += c;
      }
    }
  }
  // TextIO's decoder also validates an unfinished final record. Use the JSON
  // library's strict string encoder to retain that UTF-8 rejection policy.
  if (!line.empty())
    (void)Json(line).dump();
  struct stat after{}, current{};
  require(::fstat(fd, &after) == 0 && ::lstat(path.c_str(), &current) == 0 &&
              before.st_dev == after.st_dev && before.st_ino == after.st_ino &&
              after.st_dev == current.st_dev &&
              after.st_ino == current.st_ino && S_ISREG(current.st_mode) &&
              after.st_size >= before.st_size &&
              current.st_size >= after.st_size &&
              (current.st_size > after.st_size || same_times(after, current)) &&
              (after.st_size > before.st_size || same_times(before, after)),
          "History journal changed during capture");
  unlinked(path);
  return result;
}
Json milliseconds(const Json &seconds) {
  require(number(seconds) >= 0, "Negative history operation duration");
  if (seconds.is_number_integer()) {
    const auto value = count(seconds);
    require(value <= UINT64_MAX / 1000, "Integer history latency overflow");
    return value * 1000;
  }
  const auto result = number(seconds) * 1000;
  require(std::isfinite(result), "History latency overflow");
  return result;
}
Json window(const Json &events, double start, double end) {
  const auto interval = end - start;
  require(std::isfinite(interval) && interval >= 0,
          "Expected finite nonnegative history interval");
  require(events.is_array(), "Expected history record array");
  Json stages = Json::object();
  for (const auto &event : events) {
    const auto time = number(event.at("time"));
    if (time < start || time >= end)
      continue;
    const auto stage = text(event.at("stage"));
    if (!stages.contains(stage))
      stages[stage] = {
          {"requests", 0}, {"rows", 0}, {"latency_ms", Json::array()}};
    auto &row = stages[stage];
    row["requests"] = count(row["requests"]) + 1;
    const auto bodies = event.value("rows", Json::array());
    require(bodies.is_array(), "History rows must be an array");
    const auto total = count(row["rows"]);
    require(bodies.size() <= UINT64_MAX - total, "History row count overflow");
    row["rows"] = total + bodies.size();
    if (event.contains("seconds"))
      row["latency_ms"].push_back(milliseconds(event["seconds"]));
  }
  for (auto &[stage, row] : stages.items()) {
    (void)stage;
    auto values = row.at("latency_ms");
    row.erase("latency_ms");
    std::stable_sort(
        values.begin(), values.end(),
        [](const Json &a, const Json &b) { return number(a) < number(b); });
    if (!values.empty()) {
      const auto size = values.size();
      row["p50_ms"] =
          values[static_cast<std::size_t>(std::ceil(size * 0.5)) - 1];
      row["p99_ms"] =
          values[static_cast<std::size_t>(std::ceil(size * 0.99)) - 1];
      row["max_ms"] = values.back();
      row["latency_samples"] = size;
    }
    const auto seconds = std::max(interval, 0.000001);
    const auto requests = count(row["requests"]) / seconds;
    const auto rows = count(row["rows"]) / seconds;
    require(std::isfinite(requests) && std::isfinite(rows),
            "Nonfinite history rate");
    row["requests_per_second"] = requests;
    row["rows_per_second"] = rows;
  }
  return stages;
}
bool progress(const Json &writer, const Json &reader, double since,
              std::uint64_t successes, bool reader_only) {
  require(successes > 0, "Progress requires a positive success threshold");
  std::uint64_t writes = 0, gets = 0, searches = 0;
  if (!reader_only)
    for (const auto &event : writer) {
      if (text(event.at("stage")) != "ack")
        continue;
      const auto rows = event.value("rows", Json::array());
      require(rows.is_array(), "History ACK rows must be an array");
      const auto seconds = number(event.value("seconds", Json(0)));
      require(seconds >= 0, "Negative history operation duration");
      if (!rows.empty() && number(difference(event.at("time"), Json(seconds))) >= since)
        ++writes;
    }
  for (const auto &event : reader) {
    const auto stage = text(event.at("stage"));
    require(stage != "wrong", reader_only ? "reader found wrong data"
                                          : "reader detected wrong data");
    if (stage != "get" && stage != "search")
      continue;
    const auto seconds = number(event.value("seconds", Json(0)));
    require(seconds >= 0, "Negative history operation duration");
    if (number(difference(event.at("time"), Json(seconds))) >= since) {
      if (stage == "get")
        ++gets;
      if (stage == "search")
        ++searches;
    }
  }
  return (reader_only || writes >= successes) && gets >= successes &&
         searches >= successes;
}
Json gaps(const Json &writer, const Json &reader, const Json &markers) {
  Json result = Json::object();
  for (const auto *stage : {"ack", "get", "search"}) {
    const auto &events = std::string_view(stage) == "ack" ? writer : reader;
    std::vector<Json> times;
    Json first = nullptr;
    for (const auto &event : events) {
      if (text(event.at("stage")) != stage)
        continue;
      number(event.at("time"));
      const auto seconds = number(event.value("seconds", Json(0)));
      require(seconds >= 0, "Negative history operation duration");
      times.push_back(event.at("time"));
      if (first.is_null() && markers.contains("fenced") &&
          number(difference(event.at("time"), Json(seconds))) >=
              number(markers.at("fenced")))
        first = difference(event.at("time"), markers.at("fenced"));
    }
    std::stable_sort(
        times.begin(), times.end(),
        [](const Json &a, const Json &b) { return number(a) < number(b); });
    Json longest = nullptr;
    for (std::size_t i = 1; i < times.size(); ++i) {
      const auto delta = difference(times[i], times[i - 1]);
      if (longest.is_null() || number(delta) > number(longest))
        longest = delta;
    }
    result[stage] = {{"successful_requests", times.size()},
                     {"longest_gap_seconds", longest},
                     {"first_success_after_fencing_seconds", first}};
  }
  return result;
}
} // namespace

int main(int argc, char **argv) {
  try {
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      std::cout << PGVECTOR_HISTORY_SOURCE_SHA256 << '\n';
      return 0;
    }
    require(argc == 3,
            "usage: pgvector-history-evidence MODE OWNED_ROOT < FACTS.json");
    const std::string_view mode = argv[1];
    const fs::path root = argv[2];
    unlinked(root);
    require(fs::canonical(root) == root, "Expected physical history root");
    std::string body;
    for (char c; std::cin.get(c);) {
      require(body.size() < frame_limit, "History request exceeds 32 MiB");
      body += c;
    }
    require(std::cin.eof() && !std::cin.bad(), "History request read failed");
    const auto request = parse(body);
    Json result;
    if (mode == "records")
      result = records(root, text(request.at("path")));
    else if (mode == "window")
      result = window(request.at("events"), number(request.at("start")),
                      number(request.at("end")));
    else {
      const fs::path path = text(request.at("case"));
      const auto reader = records(root, path / "reader.jsonl");
      if (mode == "reader-progress")
        result = progress(Json::array(), reader, number(request.at("since")), 3,
                          true);
      else {
        const auto writer = records(root, path / "writer.jsonl");
        if (mode == "progress")
          result = progress(writer, reader, number(request.at("since")),
                            count(request.at("successes")), false);
        else if (mode == "summary") {
          const auto &markers = request.at("markers");
          require(markers.is_object(),
                  "Expected ordered history phase markers");
          Json windows = Json::object();
          for (auto i = markers.begin(); i != markers.end(); ++i) {
            const auto next = std::next(i);
            const auto start = number(i.value());
            const auto end = number(next == markers.end() ? request.at("ended")
                                                          : next.value());
            windows[i.key()] = {{"seconds", difference(next == markers.end()
                                                           ? request.at("ended")
                                                           : next.value(),
                                                       i.value())},
                                {"writes", window(writer, start, end)},
                                {"reads", window(reader, start, end)}};
          }
          result = {
              {"windows", windows},
              {"observed_completion_gaps", gaps(writer, reader, markers)}};
        } else
          throw std::runtime_error("Unknown history operation");
      }
    }
    std::cout << result.dump() << '\n' << std::flush;
    return std::cout ? 0 : 1;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 2;
  }
}
