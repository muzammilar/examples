#include "report.hpp"

#include <algorithm>
#include <array>
#include <charconv>
#include <cmath>
#include <cstdint>
#include <stdexcept>

namespace benchmark_report {
namespace {
using nlohmann::json;

void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}

std::uint64_t integer(std::string_view text) {
  std::uint64_t value{};
  const auto [end, error] =
      std::from_chars(text.data(), text.data() + text.size(), value);
  require(error == std::errc{} && end == text.data() + text.size(),
          "invalid unsigned native case counter");
  return value;
}

double uptime(std::string_view text) {
  require(!text.empty() && text.find_first_not_of("0123456789.") == text.npos,
          "invalid native uptime observation");
  std::size_t end{};
  const auto value = std::stod(std::string(text), &end);
  require(end == text.size() && std::isfinite(value) && value >= 0,
          "invalid native uptime observation");
  return value;
}

struct Line {
  std::string_view text;
  std::size_t offset;
  std::size_t end() const { return offset + text.size() + 1; }
};

std::vector<Line> lines(std::string_view log) {
  require(!log.empty() && log.back() == '\n' && log.find('\0') == log.npos,
          "incomplete or invalid native case log");
  std::vector<Line> result;
  for (std::size_t start = 0; start < log.size();) {
    const auto end = log.find('\n', start);
    result.push_back({log.substr(start, end - start), start});
    start = end + 1;
  }
  return result;
}

Line marker(const std::vector<Line> &log, std::string_view label,
            bool prefix = false) {
  const auto matches = [&](const Line &line) {
    return prefix ? line.text.starts_with(label) : line.text == label;
  };
  const auto found = std::ranges::find_if(log, matches);
  require(found != log.end(), "missing native case log marker");
  require(std::find_if(found + 1, log.end(), matches) == log.end(),
          "duplicate native case log marker");
  return *found;
}

json measurements(const std::vector<Line> &log, Line start, Line finish,
                  std::uint64_t expected) {
  json records = json::array();
  for (const auto &line : log) {
    auto row = line.text;
    if (std::ranges::count(row, '\t') != 4)
      continue;
    require(line.offset > start.offset && line.offset < finish.offset,
            "operation record lies outside the driver window");
    std::array<std::string_view, 5> fields;
    for (std::size_t index = 0; index < fields.size() - 1; ++index) {
      const auto tab = row.find('\t');
      fields[index] = row.substr(0, tab);
      row.remove_prefix(tab + 1);
    }
    fields.back() = row;
    require(!fields[0].empty() && !fields[1].empty(),
            "operation record lacks its phase or query");
    records.push_back({{"phase", fields[0]},
                       {"query", fields[1]},
                       {"elapsed_ns", integer(fields[2])},
                       {"cpu_ns", integer(fields[3])},
                       {"peak_rss_kib", integer(fields[4])}});
    require(records.size() <= expected, "extra operation evidence");
  }
  require(records.size() == expected && !records.empty(),
          "incomplete operation evidence");
  return records;
}
} // namespace

nlohmann::json case_log(const nlohmann::json &request) {
  const auto &body = request.at("log").get_ref<const std::string &>();
  const auto &count = request.at("expected_count");
  require(count.is_number_unsigned(), "expected a nonnegative operation count");
  const auto log = lines(body);
  constexpr std::string_view start_tag = "__START_UPTIME__=",
                             end_tag = "__END_UPTIME__=",
                             cpu_tag = "usage_usec ";
  const auto start = marker(log, start_tag, true),
             finish = marker(log, end_tag, true),
             exit = marker(log, "__EXIT__=", true),
             cpu = marker(log, cpu_tag, true),
             peak = marker(log, "__MEMORY_PEAK__"),
             memory = marker(log, "__MEMORY_EVENTS__"),
             io = marker(log, "__IO_STAT__"),
             end = marker(log, "__END_METRICS__");
  require(start.offset < finish.offset && finish.offset < exit.offset &&
              exit.text == "__EXIT__=0" && exit.offset < cpu.offset &&
              cpu.offset < peak.offset && peak.offset < memory.offset &&
              memory.offset < io.offset && io.offset < end.offset,
          "native case log has an invalid marker sequence or driver exit");
  const auto window = uptime(finish.text.substr(end_tag.size())) -
                      uptime(start.text.substr(start_tag.size()));
  require(window >= 0, "native driver uptime moved backward");
  const std::string_view text(body);
  const auto peak_value = text.substr(peak.end(), memory.offset - peak.end());
  require(!peak_value.empty() && peak_value.back() == '\n',
          "missing peak memory observation");
  auto records = measurements(log, start, finish, count.get<std::uint64_t>());
  std::uint64_t rss = 0;
  for (const auto &record : records)
    rss = std::max(rss, record.at("peak_rss_kib").get<std::uint64_t>());
  return {
      {"records", std::move(records)},
      {"cgroup_peak_memory_bytes",
       integer(peak_value.substr(0, peak_value.size() - 1))},
      {"cgroup_cpu_seconds", integer(cpu.text.substr(cpu_tag.size())) / 1e6},
      {"workload_window_seconds", window},
      {"process_peak_rss_kib", rss},
      {"memory_events", text.substr(memory.end(), io.offset - memory.end())},
      {"io_text", text.substr(io.end(), end.offset - io.end())}};
}
} // namespace benchmark_report
