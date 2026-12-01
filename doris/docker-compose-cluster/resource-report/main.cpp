#include "recovery.hpp"

#include <algorithm>
#include <array>
#include <charconv>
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
void need(bool okay, const char *message) {
  if (!okay)
    throw std::runtime_error(message);
}
Count count(const json &v) {
  need(v.is_number_unsigned(), "expected exact nonnegative counter");
  return v.get<Count>();
}
Count count(std::string_view v) {
  Count result{};
  const auto [end, error] =
      std::from_chars(v.data(), v.data() + v.size(), result);
  need(error == std::errc{} && end == v.data() + v.size(),
       "invalid native counter");
  return result;
}
void add(Count &total, Count value) {
  need(value <= std::numeric_limits<Count>::max() - total,
       "resource counter overflow");
  total += value;
}
} // namespace

nlohmann::json doris::parse(std::string_view raw) {
  need(raw.find('\0') == raw.npos, "NUL in resource evidence");
  std::vector<std::set<std::string>> keys;
  return json::parse(
      raw, [&](int depth, json::parse_event_t event, json &value) {
        need(depth <= 32, "resource evidence nesting exceeds 32");
        if (event == json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == json::parse_event_t::object_end)
          keys.pop_back();
        else if (event == json::parse_event_t::key)
          need(keys.back().insert(value.get<std::string>()).second,
               "duplicate resource field");
        return true;
      });
}

namespace {
using doris::parse;

json read_receipt(std::istream &stream) {
  std::string input;
  std::array<char, 65536> buffer{};
  while (stream.read(buffer.data(), buffer.size()) || stream.gcount()) {
    const auto count = static_cast<std::size_t>(stream.gcount());
    need(input.size() + count <= limit, "oversized native receipt");
    input.append(buffer.data(), count);
  }
  need(stream.eof() && !stream.bad(), "native receipt read failed");
  return parse(input);
}
json object(const json &v, const char *name) {
  const auto item = v.find(name);
  if (item == v.end())
    return json::object();
  need(item->is_object(), "expected a resource counter object");
  return *item;
}
Count optional_count(const json &v, const char *name) {
  const auto item = v.find(name);
  return item == v.end() ? 0 : count(*item);
}
void ancestry(const fs::path &path) {
  need(path.is_absolute() && path == path.lexically_normal(),
       "noncanonical evidence path");
  for (auto part = path; part != part.root_path(); part = part.parent_path())
    need(!fs::is_symlink(fs::symlink_status(part)), "linked resource evidence");
}
std::ifstream open_stream(const fs::path &root, const fs::path &path) {
  ancestry(root);
  ancestry(path);
  need(fs::is_directory(root), "missing example root");
  const auto relative = path.lexically_relative(root / "results");
  need(!relative.empty() && *relative.begin() != ".." &&
           fs::is_regular_file(path),
       "resource stream must be a regular file in this example's results");
  std::ifstream input(path, std::ios::binary);
  need(bool(input), "cannot open resource stream");
  return input;
}
Count disk(const json &stats, std::string_view direction) {
  const auto block = object(stats, "blkio_stats");
  const auto values = block.value("io_service_bytes_recursive", json());
  need(values.is_null() || values.is_array(), "expected native block counters");
  Count total = 0;
  for (const auto &v : values) {
    auto operation = v.at("op").get<std::string>();
    std::ranges::transform(operation, operation.begin(), [](unsigned char ch) {
      return ch >= 'A' && ch <= 'Z' ? static_cast<char>(ch - 'A' + 'a')
                                    : static_cast<char>(ch);
    });
    if (operation == direction)
      add(total, count(v.at("value")));
  }
  return total;
}
using Counters = std::array<Count, 5>;
Counters counters(const json &stats) {
  Counters result{
      count(stats.at("cpu_stats").at("cpu_usage").at("total_usage")),
      disk(stats, "read"), disk(stats, "write"), 0, 0};
  const auto networks = stats.value("networks", json());
  need(networks.is_null() || networks.is_object(), "expected network counters");
  for (const auto &interface : networks) {
    add(result[3], count(interface.at("rx_bytes")));
    add(result[4], count(interface.at("tx_bytes")));
  }
  return result;
}
json resources(const fs::path &root, const fs::path &path) {
  auto input = open_stream(root, path);
  std::vector<char> line(limit + 2);
  std::optional<json> header, first, last;
  std::map<std::string, Counters> previous;
  std::set<std::string> observed;
  Counters totals{};
  Count peak_memory = 0, samples = 0;
  while (input.peek() != std::char_traits<char>::eof()) {
    input.getline(line.data(), static_cast<std::streamsize>(line.size()));
    need(!input.fail() && !input.eof(),
         "oversized or incomplete resource record");
    const auto size = static_cast<std::size_t>(input.gcount()) - 1;
    need(size <= limit, "oversized resource record");
    const auto row = parse(std::string_view(line.data(), size));
    if (!header) {
      need(row.at("type") == "environment", "missing resource environment");
      header = row;
      continue;
    }
    if (row.value("type", std::string()) != "resources")
      continue;
    const auto elapsed = row.at("elapsed_s");
    need(elapsed.is_number() && std::isfinite(elapsed.get<double>()) &&
             elapsed.get<double>() >= 0 && (!last || elapsed >= *last),
         "invalid or decreasing resource clock");
    if (!first)
      first = elapsed;
    last = elapsed;
    ++samples;
    Count memory = 0;
    std::set<std::string> ids;
    need(row.at("actors").is_array(), "expected resource actor array");
    for (const auto &actor : row.at("actors")) {
      const auto stats = actor.find("counters");
      if (stats == actor.end() || stats->is_null() || stats->empty())
        continue;
      need(stats->is_object(), "expected actor counters");
      const auto cpu = stats->find("cpu_stats");
      if (cpu == stats->end() || cpu->is_null() || cpu->empty())
        continue;
      const auto id = actor.at("id").get<std::string>();
      need(!id.empty() && ids.insert(id).second,
           "duplicate or empty actor identity");
      need(actor.at("names").is_array(), "expected actor names");
      for (const auto &name : actor.at("names"))
        observed.insert(name.get<std::string>());
      add(memory, optional_count(object(*stats, "memory_stats"), "usage"));
      const auto now = counters(*stats);
      if (const auto old = previous.find(id); old != previous.end())
        for (std::size_t i = 0; i < totals.size(); ++i)
          // A reset supplies no observed delta; do not count its fresh counter.
          add(totals[i],
              now[i] >= old->second[i] ? now[i] - old->second[i] : 0);
      previous[id] = now;
    }
    peak_memory = std::max(peak_memory, memory);
  }
  need(input.eof() && !input.bad() && header.has_value(),
       "incomplete resource evidence");
  json duration = 0;
  if (samples > 1) {
    if (first->is_number_integer() && last->is_number_integer()) {
      need(count(*last) <=
               static_cast<Count>(std::numeric_limits<std::int64_t>::max()),
           "resource clock exceeds signed range");
      duration = static_cast<std::int64_t>(count(*last) - count(*first));
    } else
      duration = last->get<double>() - first->get<double>();
  }
  const auto seconds = duration.get<double>();
  const auto cpu_seconds = static_cast<double>(totals[0]) / 1e9;
  const auto cpu_rate = seconds ? cpu_seconds / seconds * 100 : 0;
  const auto read_rate = seconds ? static_cast<double>(totals[1]) / seconds : 0;
  const auto write_rate =
      seconds ? static_cast<double>(totals[2]) / seconds : 0;
  need(std::isfinite(cpu_rate) && std::isfinite(read_rate) &&
           std::isfinite(write_rate),
       "nonfinite derived resource rate");
  return {{"command", header->at("command")},
          {"history", path.lexically_relative(root).string()},
          {"environment", header->at("environment")},
          {"samples", samples},
          {"observation_s", duration},
          {"average_cpu_pct_of_one_core_lower_bound",
           seconds ? json(cpu_rate) : json()},
          {"sampled_actors", observed},
          {"sampled_total_memory_peak_bytes_including_page_cache", peak_memory},
          {"observed_deltas_lower_bound",
           {{"cpu_core_seconds", cpu_seconds},
            {"block_read_bytes", totals[1]},
            {"block_write_bytes", totals[2]},
            {"network_receive_bytes", totals[3]},
            {"network_transmit_bytes", totals[4]}}},
          {"observed_block_read_bytes_per_s_lower_bound",
           seconds ? json(read_rate) : json()},
          {"observed_block_write_bytes_per_s_lower_bound",
           seconds ? json(write_rate) : json()}};
}
json storage(const json &final) {
  need(final.is_object(), "expected final native role receipts");
  json roles = json::object(), config = json::object();
  std::set<std::string> required{"fe1", "fe2", "fe3", "be1", "be2", "be3"},
      seen;
  const std::set<std::string> configs{
      "be1_effective_config", "be2_effective_config", "be3_effective_config"};
  const std::regex metric{R"(\b(rbytes|wbytes|rios|wios)=([^\s]+))"};
  Count total = 0;
  for (const auto &[role, value] : final.items()) {
    if (configs.contains(role)) {
      config[role] = value;
      continue;
    }
    need(required.contains(role) && seen.insert(role).second,
         "unknown native storage role");
    const auto text = value.get<std::string>();
    need(text.find('\0') == text.npos, "NUL in native role receipt");
    std::istringstream lines(text.substr(0, text.find('\n')));
    std::string allocated;
    need(bool(lines >> allocated), "missing allocated role storage");
    const auto bytes = count(std::string_view(allocated));
    json io{{"rbytes", Count{}},
            {"wbytes", Count{}},
            {"rios", Count{}},
            {"wios", Count{}}};
    for (auto item = std::sregex_iterator(text.begin(), text.end(), metric);
         item != std::sregex_iterator(); ++item) {
      const auto key = (*item)[1].str();
      auto value = count(io[key]);
      add(value, count(std::string_view((*item)[2].first, (*item)[2].second)));
      io[key] = value;
    }
    roles[role] = {
        {"allocated_role_storage_bytes", bytes},
        {"lifetime_block_counters_since_current_container_start", io}};
    add(total, bytes);
  }
  need(seen == required && config.size() == configs.size(),
       "missing native role or backend config");
  return {{"storage", roles},
          {"native_effective_backend_config", config},
          {"storage_bytes", total}};
}
} // namespace
int main(int argc, char **argv) {
  try {
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256")
      std::cout << DORIS_RESOURCE_SOURCE_SHA256 << '\n';
    else if (argc == 2 && std::string_view(argv[1]) == "outage-attempt")
      std::cout << doris::outage_attempt(read_receipt(std::cin)).dump() << '\n';
    else if (argc == 2 && std::string_view(argv[1]) == "backend-outage") {
      doris::verify_backend_outage(read_receipt(std::cin));
      std::cout << "true\n";
    } else {
      need(argc == 4,
           "usage: doris-resource-report resources|storage|topology ROOT FILE");
      const std::string_view mode(argv[1]);
      const auto root = fs::absolute(argv[2]), path = fs::absolute(argv[3]);
      if (mode == "resources")
        std::cout << resources(root, path).dump(2) << '\n';
      else {
        need(mode == "storage" || mode == "topology",
             "unknown report operation");
        auto stream = open_stream(root, path);
        const auto receipt = read_receipt(stream);
        std::cout << (mode == "storage" ? storage(receipt)
                                        : doris::topology(receipt))
                         .dump(2)
                  << '\n';
      }
    }
    std::cout.flush();
    return std::cout ? 0 : 1;
  } catch (const std::exception &error) {
    std::cerr << "doris-resource-report: " << error.what() << '\n';
    return 2;
  }
}
