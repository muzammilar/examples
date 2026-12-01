#include <algorithm>
#include <array>
#include <charconv>
#include <cstdint>
#include <iostream>
#include <limits>
#include <nlohmann/json.hpp>
#include <optional>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

namespace {
using nlohmann::json;
using Id = std::uint64_t;
void need(bool okay, const char *message) {
  if (!okay)
    throw std::runtime_error(message);
}
Id integer(const json &value) {
  need(value.is_number_unsigned(),
       "expected exact nonnegative placement integer");
  return value.get<Id>();
}
std::set<Id> workers(const json &value) {
  need(value.is_array(), "expected worker group array");
  std::set<Id> result;
  for (const auto &v : value)
    need(result.insert(integer(v)).second, "duplicate worker group");
  need(result == std::set<Id>{1, 2, 3} || result == std::set<Id>{1, 2, 3, 4, 5},
       "expected three or five native worker groups");
  return result;
}
void rows(const json &value, bool local) {
  need(value.is_array() && !value.empty() && value.size() <= 30,
       "expected 30 unique colocated native shard placements across every "
       "worker group");
  std::set<Id> all;
  std::optional<Id> group;
  for (const auto &row : value) {
    need(row.is_object() && row.size() == 4 && row.contains("orders") &&
             row.contains("customers") && row.contains("profiles") &&
             row.contains("group"),
         "unexpected placement row fields");
    const auto current = integer(row.at("group"));
    need(current >= 1 && current <= 5 &&
             (!local || !group || *group == current),
         "native shard placements mix or misidentify worker groups");
    group = current;
    for (const auto *table : {"orders", "customers", "profiles"}) {
      const auto id = integer(row.at(table));
      need(id > 0 &&
               id <=
                   static_cast<Id>(std::numeric_limits<std::int64_t>::max()) &&
               all.insert(id).second,
           "duplicate, invalid or nonunique native shard placements");
    }
  }
}
void validate(const json &placements, const json &members) {
  rows(placements, false);
  std::set<Id> actual;
  for (const auto &row : placements)
    actual.insert(integer(row.at("group")));
  need(placements.size() == 30 && actual == workers(members),
       "expected 30 unique colocated native shard placements across every "
       "worker group");
}

Id rebalance_id(const json &reply) {
  const auto text = reply.get<std::string>();
  std::int64_t job{};
  const auto [end, error] =
      std::from_chars(text.data(), text.data() + text.size(), job);
  need(error == std::errc{} && end == text.data() + text.size() && job > 0,
       "Citus did not return a positive rebalance job ID");
  return static_cast<Id>(job);
}

void rebalance_finished(const json &request) {
  const auto id = integer(request.at("job"));
  const auto &status = request.at("status");
  need(id > 0 && status.is_array() && status.size() == 1,
       "expected the exact native rebalance job status");
  const auto &job = status.front();
  need(integer(job.at("job_id")) == id && job.at("state") == "finished" &&
           job.at("job_type") == "rebalance" &&
           !job.at("started_at").get<std::string>().empty() &&
           !job.at("finished_at").get<std::string>().empty(),
       "recorded native rebalance job did not finish");
}

void scale_placements(const json &request) {
  const auto &direction = request.at("direction");
  need(direction == "scale-out" || direction == "scale-in",
       "unknown Citus scaling direction");
  const bool expanding = direction == "scale-out";
  const json baseline = {1ULL, 2ULL, 3ULL},
             expanded = {1ULL, 2ULL, 3ULL, 4ULL, 5ULL};
  const auto &before = request.at("before"), &after = request.at("after");
  validate(before, expanding ? baseline : expanded);
  validate(after, expanding ? expanded : baseline);
  for (const auto &original : before) {
    const auto found = std::ranges::find_if(after, [&](const auto &row) {
      return row.at("orders") == original.at("orders");
    });
    need(found != after.end() &&
             found->at("customers") == original.at("customers") &&
             found->at("profiles") == original.at("profiles"),
         "scaling changed a logical colocated shard identity");
  }
}

void drained_member(const json &request) {
  const auto &before = request.at("before"), &after = request.at("after");
  const auto id = after.at("id").get<std::string>();
  const auto &state = after.at("state");
  const auto start = state.at("StartedAt").get<std::string>();
  const auto finish = state.at("FinishedAt").get<std::string>();
  need(id.size() == 64 && id.find_first_not_of("0123456789abcdef") == id.npos &&
           before.at("id") == id && before.at("start") == start &&
           !start.empty() && !finish.empty() &&
           finish != "0001-01-01T00:00:00Z" && state.at("Status") == "exited" &&
           state.at("Running") == false && state.at("Paused") == false &&
           state.at("Restarting") == false && state.at("Dead") == false &&
           integer(state.at("Pid")) == 0,
       "removed group process stopped without its original container identity");
}
std::string id(const json &value) { return std::to_string(integer(value)); }
json physical(const json &local) {
  rows(local, true);
  std::string owned = "[";
  for (const auto &row : local) {
    if (owned.size() > 1)
      owned += ", ";
    owned += id(row.at("orders"));
  }
  owned += "]";
  json result = {{"OWNED_SHARDS", owned}};
  struct Table {
    const char *variable;
    const char *name;
    const char *key;
    const char *columns;
  };
  for (const auto &table :
       {Table{"ORDER_QUERY", "orders", "orders", "op_id,customer_id,amount"},
        Table{"CUSTOMER_QUERY", "customers", "customers", "customer_id,name"},
        Table{"PROFILE_QUERY", "customer_profiles", "profiles",
              "customer_id,version,display_name"}}) {
    std::string query;
    for (const auto &row : local) {
      if (!query.empty())
        query += " UNION ALL ";
      query += "SELECT " + std::string(table.columns) + "," +
               id(row.at("orders")) + "::bigint FROM public." + table.name +
               "_" + id(row.at(table.key));
    }
    result[table.variable] = query;
  }
  return result;
}
std::vector<std::string> inventory(const json &local) {
  rows(local, true);
  std::vector<std::string> result;
  for (const auto &row : local) {
    result.push_back("orders_" + id(row.at("orders")));
    result.push_back("customers_" + id(row.at("customers")));
    result.push_back("customer_profiles_" + id(row.at("profiles")));
  }
  std::ranges::sort(result);
  return result;
}
void inventory_check(const json &request) {
  const auto &local = request.at("local");
  const auto expected = inventory(local);
  const auto group = id(local[0].at("group"));
  const auto node = request.at("node").get<std::string>();
  need(node == "s" + group + "n0" || node == "s" + group + "n1" ||
           node == "s" + group + "n2",
       "physical inventory node differs from worker group");
  need(request.at("actual").is_array(), "expected physical inventory array");
  auto actual = request.at("actual").get<std::vector<std::string>>();
  std::ranges::sort(actual);
  if (actual != expected)
    throw std::runtime_error(
        "physical shard inventory differs, including orphan tables: " + node);
}
void complete(const json &request) {
  const auto &report = request.at("report"), &native = report.at("native"),
             &mapping = report.at("placements");
  need(native.is_object(), "missing full verification native groups");
  json members = json::array();
  for (const auto *key : {"1", "2", "3", "4", "5"})
    if (native.contains(key))
      members.push_back(static_cast<Id>(key[0] - '0'));
  const auto groups = workers(members);
  need(native.contains("0") && native.size() == groups.size() + 1,
       "wrong full verification group roster");
  validate(mapping, members);
  need(mapping.dump() == request.at("final_placements").dump(),
       "ownership changed during full physical verification");
  std::vector<std::array<Id, 3>> triples;
  for (const auto &row : mapping)
    for (const auto *table : {"orders", "customers", "profiles"})
      triples.push_back({integer(row.at(table)), integer(row.at("group")), 1});
  std::ranges::sort(triples);
  const auto expected_metadata = json(triples);
  const auto &metadata = report.at("coordinator_metadata");
  need(metadata.is_object() && metadata.size() == 3,
       "incomplete coordinator metadata roster");
  for (const auto *node : {"s0n0", "s0n1", "s0n2"})
    need(metadata.contains(node) &&
             metadata.at(node).dump() == expected_metadata.dump(),
         "coordinator metadata differs from native placements");
  const auto &copies = report.at("copies");
  need(copies.is_object() && copies.size() == 1 + groups.size() * 3,
       "incomplete physical copy roster");
  auto check = [&](const std::string &node, int group) {
    need(copies.contains(node), "missing physical verification copy");
    const auto &copy = copies.at(node);
    const auto &observed = copy.at("expected_group");
    const bool matches =
        group < 0 ? observed.type() == json::value_t::number_integer &&
                        observed.get<std::int64_t>() == group
                  : observed.is_number_unsigned() &&
                        observed.get<Id>() == static_cast<Id>(group);
    need(matches, "physical verifier report belongs to another group");
    for (const auto *field :
         {"missing_acknowledged", "wrong_values", "wrong_shard",
          "unexpected_rows", "duplicate_ids", "partial_transactions"})
      if (integer(copy.at(field)) != 0)
        throw std::runtime_error(
            "physical verifier retained a failed correctness counter: " + node +
            "/" + field);
  };
  check("router", -1);
  for (const auto group : groups)
    for (int replica = 0; replica < 3; ++replica)
      check("s" + std::to_string(group) + "n" + std::to_string(replica),
            static_cast<int>(group));
}
json parse(std::string_view raw) {
  need(raw.find('\0') == raw.npos, "NUL in placement evidence");
  std::vector<std::set<std::string>> keys;
  return json::parse(
      raw, [&](int depth, json::parse_event_t event, json &value) {
        need(depth <= 32, "placement evidence nesting exceeds 32");
        if (event == json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == json::parse_event_t::object_end)
          keys.pop_back();
        else if (event == json::parse_event_t::key)
          need(keys.back().insert(value.get<std::string>()).second,
               "duplicate placement evidence field");
        return true;
      });
}
} // namespace
nlohmann::json wal_group(const nlohmann::json &request);

int main(int argc, char **argv) {
  try {
    need(argc == 2,
         "usage: citus-placement-audit "
         "validate|physical|inventory|complete|wal-group|"
         "rebalance-id|rebalance-finished|scale-placements|drained-member");
    const std::string_view mode(argv[1]);
    if (mode == "--source-sha256")
      std::cout << CITUS_PLACEMENT_SOURCE_SHA256 << '\n';
    else {
      std::string body;
      std::array<char, 65536> buffer{};
      while (std::cin.read(buffer.data(), buffer.size()) || std::cin.gcount()) {
        need(body.size() + static_cast<std::size_t>(std::cin.gcount()) <=
                 8 * 1024 * 1024,
             "placement request exceeds 8 MiB");
        body.append(buffer.data(), static_cast<std::size_t>(std::cin.gcount()));
      }
      need(std::cin.eof() && !std::cin.bad(), "placement request read failed");
      const auto request = parse(body);
      json result = true;
      if (mode == "validate")
        validate(request.at("placements"), request.at("workers"));
      else if (mode == "physical")
        result = physical(request.at("local"));
      else if (mode == "inventory") {
        inventory_check(request);
        result = physical(request.at("local"));
      } else if (mode == "wal-group") {
        result = wal_group(request);
      } else if (mode == "rebalance-id") {
        result = rebalance_id(request.at("reply"));
      } else if (mode == "rebalance-finished") {
        rebalance_finished(request);
      } else if (mode == "scale-placements") {
        scale_placements(request);
      } else if (mode == "drained-member") {
        drained_member(request);
      } else {
        need(mode == "complete", "unknown placement audit operation");
        complete(request);
      }
      std::cout << result.dump() << '\n';
    }
    std::cout.flush();
    return std::cout ? 0 : 1;
  } catch (const std::exception &error) {
    std::cerr << "citus-placement-audit: " << error.what() << '\n';
    return 2;
  }
}
