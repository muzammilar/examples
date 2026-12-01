#include <algorithm>
#include <array>
#include <charconv>
#include <cstdint>
#include <iostream>
#include <limits>
#include <map>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <utility>

#include <nlohmann/json.hpp>

nlohmann::ordered_json reconcile_witness(const nlohmann::ordered_json &request);

namespace {
using Json = nlohmann::ordered_json;
using Partition = std::pair<std::string, std::uint64_t>;
using Offsets = std::map<Partition, std::uint64_t>;

struct Topic {
  std::string_view name;
  std::string_view group;
  std::uint64_t partitions;
};

constexpr std::array topics{
    Topic{"cdc.public.customers", "postgres-handoff-customers", 1},
    Topic{"cdc.public.orders", "postgres-handoff-orders", 4},
};

std::uint64_t decimal(std::string_view field) {
  constexpr auto max_offset =
      static_cast<std::uint64_t>(std::numeric_limits<std::int64_t>::max());
  std::uint64_t value = 0;
  const auto [end, error] =
      std::from_chars(field.data(), field.data() + field.size(), value);
  if (error != std::errc{} || end != field.data() + field.size() ||
      value > max_offset) {
    throw std::runtime_error("Invalid Kafka offset or partition");
  }
  return value;
}

std::uint64_t integer(const Json &field) {
  if (field.is_number_unsigned()) {
    return field.get<std::uint64_t>();
  }
  if (field.is_string()) {
    return decimal(field.get_ref<const std::string &>());
  }
  throw std::runtime_error("Invalid ClickHouse offset or partition");
}

void add(Offsets &seen, const Topic &topic, std::string_view name,
         std::uint64_t part, std::uint64_t offset) {
  if (name != topic.name || part >= topic.partitions ||
      !seen.emplace(Partition{topic.name, part}, offset).second) {
    throw std::runtime_error("Unexpected or repeated topic partition");
  }
}

Offsets broker_ends(const Json &input) {
  Offsets ends;
  for (const auto &topic : topics) {
    std::istringstream stream(input.at(topic.name).get<std::string>());
    std::string line;
    const auto before = ends.size();
    while (std::getline(stream, line)) {
      const auto first = line.find(':');
      const auto second =
          first == std::string::npos ? first : line.find(':', first + 1);
      if (second == std::string::npos) {
        throw std::runtime_error("Invalid Kafka broker offset line");
      }
      const std::string_view row(line);
      add(ends, topic, row.substr(0, first),
          decimal(row.substr(first + 1, second - first - 1)),
          decimal(row.substr(second + 1)));
    }
    if (ends.size() - before != topic.partitions) {
      throw std::runtime_error("Incomplete Kafka broker partition roster");
    }
  }
  return ends;
}

bool history_matches(const Json &rows, const Offsets &ends) {
  if (!rows.is_array()) {
    throw std::runtime_error("Expected a ClickHouse partition array");
  }
  Offsets history;
  bool complete = true;
  for (const auto &row : rows) {
    const auto name = row.at("topic").get<std::string>();
    const auto part = integer(row.at("partition"));
    const auto end = integer(row.at("end"));
    const auto count = integer(row.at("positions"));
    if (!ends.contains({name, part}) ||
        !history.emplace(Partition{name, part}, end).second) {
      throw std::runtime_error(
          "Unexpected or repeated ClickHouse topic partition");
    }
    complete = complete && count == end;
  }
  return complete && history == ends;
}

void require_group_offsets(const Json &groups, const Offsets &ends) {
  Offsets committed;
  for (const auto &topic : topics) {
    std::istringstream stream(groups.at(topic.group).get<std::string>());
    std::string line;
    while (std::getline(stream, line)) {
      std::istringstream fields(line);
      std::string group, name, part, current, latest, lag;
      if (!(fields >> group) || group == "GROUP") {
        continue;
      }
      if (group != topic.group ||
          !(fields >> name >> part >> current >> latest >> lag)) {
        throw std::runtime_error("Invalid native consumer group row");
      }
      const auto offset = decimal(current);
      if (offset != decimal(latest) || decimal(lag) != 0) {
        throw std::runtime_error("Native consumer group has nonzero lag");
      }
      add(committed, topic, name, decimal(part), offset);
    }
  }
  if (committed != ends) {
    throw std::runtime_error(
        "Native consumer offsets did not reach the exact broker fence");
  }
}

nlohmann::ordered_json fence(const Offsets &ends) {
  auto positions = nlohmann::ordered_json::array();
  for (const auto &[key, end] : ends) {
    positions.push_back(
        {{"topic", key.first}, {"partition", key.second}, {"end", end}});
  }
  return {{"positions", std::move(positions)}};
}

Json read_request(std::size_t max_request_bytes) {
  std::string frame(max_request_bytes + 1, '\0');
  std::cin.read(frame.data(), static_cast<std::streamsize>(frame.size()));
  frame.resize(static_cast<std::size_t>(std::cin.gcount()));
  if (std::cin.bad() || frame.size() > max_request_bytes ||
      frame.find('\0') != std::string::npos) {
    throw std::runtime_error("Invalid CDC evidence request frame");
  }
  return Json::parse(frame);
}
} // namespace

nlohmann::ordered_json
checked_cdc_group_fence(const nlohmann::ordered_json &request) {
  const auto ends = broker_ends(request.at("ends"));
  require_group_offsets(request.at("groups"), ends);
  return fence(ends);
}
nlohmann::ordered_json report_admission(const nlohmann::ordered_json &request,
                                        bool recheck);

int main(int argc, char **argv) {
  try {
    const std::string_view action = argc == 2 ? argv[1] : "";
    if (action == "--source-sha256") {
      std::cout << CDC_EVIDENCE_SOURCE_SHA256 << '\n';
      return 0;
    }
    if (action == "report-admission" || action == "report-bindings") {
      std::cout << report_admission(read_request(16 * 1024 * 1024),
                                    action == "report-bindings")
                       .dump()
                << '\n';
      return 0;
    }
    if (action == "witness") {
      std::cout << reconcile_witness(read_request(16 * 1024 * 1024)).dump()
                << '\n';
      return 0;
    }
    if (action != "ends" && action != "history" && action != "groups") {
      throw std::runtime_error("Expected ends, history, groups or witness");
    }
    const auto input = read_request(64 * 1024);
    const auto ends = broker_ends(input.at("ends"));
    if (action == "history") {
      std::cout << Json(history_matches(input.at("history"), ends)).dump()
                << '\n';
      return 0;
    }
    if (action == "groups") {
      require_group_offsets(input.at("groups"), ends);
    }
    std::cout << fence(ends).dump() << '\n';
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
