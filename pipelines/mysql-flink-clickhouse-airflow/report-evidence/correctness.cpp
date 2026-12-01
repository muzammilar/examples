#include "evidence.hpp"
#include <array>
#include <charconv>
#include <cstdint>
#include <limits>
#include <map>
#include <memory>
#include <openssl/evp.h>
#include <sstream>

namespace cdc {
std::string_view correctness_source_sha256() noexcept {
  return CDC_REPORT_SOURCE_SHA256;
}
namespace {
using Number = std::int64_t;
Number integer(const json &value) {
  require(
      value.is_number_integer() &&
          (!value.is_number_unsigned() ||
           value.get<std::uint64_t>() <=
               static_cast<std::uint64_t>(std::numeric_limits<Number>::max())),
      "Expected an exact signed integer");
  return value.get<Number>();
}
Number count(const json &value) {
  const auto number = integer(value);
  require(number >= 0, "Expected a nonnegative exact count");
  return number;
}
Number offset(std::string_view value) {
  Number number{};
  const auto [end, error] =
      std::from_chars(value.data(), value.data() + value.size(), number);
  require(error == std::errc{} && end == value.data() + value.size() &&
              number >= 0,
          "Invalid Kafka offset");
  return number;
}
bool hex(std::string_view value, std::size_t length) {
  return value.size() == length &&
         value.find_first_not_of("0123456789abcdef") == value.npos;
}
std::string digest(std::string_view value) {
  std::array<unsigned char, 32> bytes{};
  std::size_t length = 0;
  require(EVP_Q_digest(nullptr, "SHA256", nullptr, value.data(), value.size(),
                       bytes.data(), &length) == 1 &&
              length == bytes.size(),
          "Cannot hash immutable insert body");
  constexpr char digits[] = "0123456789abcdef";
  std::string result;
  for (const auto byte : bytes) {
    result.push_back(digits[byte >> 4]);
    result.push_back(digits[byte & 15]);
  }
  return result;
}
using Offsets = std::map<Number, Number>;
Offsets ends(const json &value) {
  require(value.is_object() && value.size() == 4,
          "Incomplete committed output fence");
  Offsets result;
  for (const auto &[key, position] : value.items()) {
    const auto partition = offset(key);
    require(partition < 4 && result.emplace(partition, count(position)).second,
            "Invalid output fence partition");
  }
  return result;
}
std::vector<std::vector<std::string>> groups(const json &request,
                                             const std::string &group) {
  const auto raw = request.at("raw").get<std::string>();
  std::istringstream input(raw);
  std::vector<std::vector<std::string>> result;
  for (std::string line; std::getline(input, line);) {
    std::istringstream fields(line);
    std::vector<std::string> row;
    for (std::string field; fields >> field;)
      row.push_back(field);
    if (!row.empty() && row[0] == group) {
      require(row.size() >= 6, "Truncated native consumer group row");
      result.push_back(std::move(row));
    }
  }
  return result;
}
json source_group(const json &request) {
  const auto group = request.at("group").get<std::string>();
  require(group == "margins-source-orders" ||
              group == "margins-source-customers",
          "Unknown source group");
  const auto topic = group == "margins-source-orders" ? "cdc.orders.orders"
                                                      : "cdc.orders.customers";
  const Number partitions = group == "margins-source-orders" ? 4 : 1;
  std::set<Number> found;
  bool ready = true;
  for (const auto &row : groups(request, group)) {
    const auto partition = offset(row[2]);
    require(row[1] == topic && partition < partitions &&
                found.insert(partition).second,
            "Unexpected or repeated source partition");
    ready &= offset(row[3]) == offset(row[4]) && offset(row[5]) == 0;
  }
  return ready && found.size() == static_cast<std::size_t>(partitions);
}
json fence_records(const json &request) {
  const auto id = request.at("id").get<std::string>();
  const auto &records = request.at("records");
  require(hex(id, 32) && records.is_array() && records.size() == 4,
          "Incomplete committed output fence");
  json result = json::object();
  for (const auto &row : records) {
    const auto partition = count(row.at("partition"));
    const auto key = std::to_string(partition);
    require(row.at("event") == "fence" && row.at("id") == id && partition < 4 &&
                !result.contains(key),
            "Wrong or repeated committed output fence");
    result[key] = count(row.at("offset"));
  }
  return result;
}
json output_group(const json &request) {
  const auto expected = ends(request.at("ends"));
  Offsets observed;
  for (const auto &row : groups(request, "mysql-margins-capture")) {
    if (row[1] != "margins.enriched")
      continue;
    const auto partition = offset(row[2]);
    require(partition < 4 && observed.emplace(partition, offset(row[3])).second,
            "Unexpected or repeated output partition");
  }
  for (const auto &[partition, position] : expected)
    if (!observed.contains(partition) || observed.at(partition) <= position)
      return false;
  return true;
}
Number sql_count(const json &value) {
  return value.is_string() ? offset(value.get<std::string>()) : count(value);
}

json barriers(const json &request) {
  const auto expected = ends(request.at("ends"));
  require(request.at("rows").is_array(), "Invalid replica barrier rows");
  Offsets observed;
  for (const auto &row : request.at("rows")) {
    const auto partition = sql_count(row.at("partition"));
    require(partition < 4 &&
                observed.emplace(partition, sql_count(row.at("last_offset")))
                    .second,
            "Repeated replica barrier partition");
    if (sql_count(row.at("copies")) != 1)
      return false;
  }
  return observed == expected;
}

json reconcile(const fs::path &root, const json &request) {
  const auto results = root / "results";
  const auto fixture = request.at("fixture").get<std::string>();
  require(hex(fixture, 32), "Invalid current fixture identity");
  const auto &bodies = request.at("replicas");
  require(bodies.is_array() && bodies.size() == 3,
          "Incomplete fixed-replica verification");
  std::set<std::string> hosts, hashes;
  std::set<Number> rows;
  for (const auto &body : bodies) {
    const auto host = body.at("host").get<std::string>();
    const auto sha = body.at("body_sha256").get<std::string>();
    require(body.at("event") == "verified" && hex(sha, 64) &&
                (host == "ch1" || host == "ch2" || host == "ch3") &&
                hosts.insert(host).second,
            "Incomplete fixed-replica verification");
    hashes.insert(sha);
    rows.insert(count(body.at("rows")));
  }
  require(hashes.size() == 1 && rows.size() == 1,
          "Fixed replica body proofs disagree");
  std::map<std::string, json> receipts, inserted;
  const auto sql_rows = [&](const char *field, std::size_t width,
                            auto &target) {
    require(request.at(field).is_array(), "Invalid source SQL receipt rows");
    for (const auto &row : request.at(field)) {
      require(row.is_array() && row.size() == width,
              "Invalid source SQL row width");
      const auto id = row.at(0).template get<std::string>();
      require(!id.empty() &&
                  target.emplace(id, json(row.begin() + 1, row.end())).second,
              "Duplicate source SQL receipt identity");
    }
  };
  sql_rows("receipts", 5, receipts);
  sql_rows("inserted", 6, inserted);
  const auto cases = owned(results / "cases", results);
  require(fs::is_directory(fs::symlink_status(cases)), "No source witness");
  std::vector<fs::path> directories;
  for (const auto &entry : fs::directory_iterator(cases)) {
    require(!entry.is_symlink() && entry.is_directory(),
            "Invalid source witness case path");
    const auto metadata = entry.path() / "case.json";
    require(fs::is_regular_file(fs::symlink_status(owned(metadata, results))),
            "Source witness case lacks identity");
    directories.push_back(entry.path());
  }
  std::sort(directories.begin(), directories.end());
  json histories = json::array();
  std::map<std::string, Number> retained_claims;
  std::map<std::string, std::size_t> observed_counts;
  std::set<std::string> seen;
  std::size_t total = 0;
  std::vector<char> buffer(1024 * 1024 + 1);
  for (const auto &directory : directories) {
    const auto metadata = load(directory / "case.json", results);
    if (metadata.at("fixture") != fixture)
      continue;
    const auto run = directory.filename().string();
    require(hex(run, 32) && metadata.at("run") == run,
            "Source witness belongs to another case");
    const auto previous = owned(directory / "reconciled.json", results);
    if (fs::exists(fs::symlink_status(previous))) {
      const auto saved = load(previous, results);
      require(saved.at("histories").is_array(),
              "Invalid retained history roster");
      for (const auto &claim : saved.at("histories")) {
        const auto reference = claim.at("path").get<std::string>();
        require(!fs::path(reference).is_absolute(),
                "Invalid retained history reference");
        const auto original = owned(root / reference, results);
        require(fs::is_regular_file(fs::symlink_status(original)),
                "Retained witness journal disappeared");
        retained_claims[reference] =
            std::max(retained_claims[reference], count(claim.at("acks")));
      }
    }
    for (const auto *name :
         {"seed.jsonl", "witness.jsonl", "correction.jsonl"}) {
      const auto path = owned(directory / name, results);
      if (!fs::exists(fs::symlink_status(path)))
        continue;
      auto stream = open_evidence(path, results);
      std::map<Number, json> intents;
      std::size_t acks = 0;
      while (stream.peek() != std::char_traits<char>::eof()) {
        stream.getline(buffer.data(),
                       static_cast<std::streamsize>(buffer.size()));
        require(!stream.fail() && !stream.eof(),
                "Incomplete or oversized durable witness frame");
        const auto row = parse(std::string_view(
            buffer.data(), static_cast<std::size_t>(stream.gcount() - 1)));
        const auto key = count(row.value("sequence", json(1)));
        const auto event = row.at("event").get<std::string>();
        require(key > 0, "Invalid durable witness sequence");
        if (event == "intent") {
          require(intents.emplace(key, row).second, "Duplicate intent");
          continue;
        }
        require(event == "ack",
                "Ambiguous mutation requires retained-state diagnosis");
        const auto receipt = row.at("receipt").get<std::string>();
        require(intents.contains(key) && seen.insert(receipt).second,
                "Duplicate or unpaired acknowledgement");
        for (const auto &[field, value] : intents.at(key).items())
          if (field != "event")
            require(row.contains(field) && row.at(field).dump() == value.dump(),
                    "ACK differs from its durable intent");
        json expected;
        if (std::string_view(name) == "witness.jsonl") {
          require(receipt == run + ":" + std::to_string(key),
                  "ACK receipt belongs to another case");
          json body = json::array();
          std::string encoded;
          for (const auto *field : {"id", "customer_id", "amount_cents",
                                    "cost_cents", "event_second"}) {
            const auto value = integer(row.at(field));
            if (!encoded.empty())
              encoded += ':';
            encoded += std::to_string(value);
            body.push_back(value);
          }
          require(row.at("sha256") == digest(encoded) &&
                      inserted.contains(receipt) &&
                      inserted.at(receipt).dump() == body.dump(),
                  "Acknowledged immutable insert body missing or wrong");
          const auto id = count(row.at("id"));
          expected = json::array({"live", id, id, 1});
        } else if (std::string_view(name) == "seed.jsonl") {
          const auto orders = count(row.at("orders"));
          require(orders > 0 && row.at("operation") == "seed",
                  "Invalid acknowledged seed operation");
          expected = json::array({"seed", 1, orders, orders});
        } else {
          require(row.at("operation") == "shipping-correction" &&
                      count(row.at("first_id")) == 10001 &&
                      count(row.at("last_id")) == 11000 &&
                      count(row.at("rows")) == 1000,
                  "Acknowledged shipping correction differs from its declared "
                  "range");
          expected = json::array({"shipping", 10001, 11000, 1000});
        }
        require(receipts.contains(receipt) &&
                    receipts.at(receipt).dump() == expected.dump(),
                "Acknowledged atomic source receipt missing or wrong");
        ++acks;
      }
      require(!stream.bad() && !intents.empty() && intents.size() == acks,
              "Incomplete durable witness");
      histories.push_back(
          {{"path", path.lexically_relative(root).generic_string()},
           {"acks", acks}});
      observed_counts[path.lexically_relative(root).generic_string()] = acks;
      total += acks;
    }
  }
  require(!histories.empty(), "No source witness");
  require(seen.size() == receipts.size(),
          "Source receipt lacks a durable acknowledged witness");
  for (const auto &[reference, acks] : retained_claims)
    require(observed_counts.contains(reference) &&
                observed_counts.at(reference) >= static_cast<std::size_t>(acks),
            "Retained witness journal was truncated or omitted");
  return {{"replicas", bodies},
          {"histories", histories},
          {"total_acknowledged_transactions", total},
          {"wrong_or_missing", 0}};
}
} // namespace
json correctness(const fs::path &root, const json &request) {
  require(root.is_absolute() && fs::canonical(root) == root &&
              !fs::is_symlink(fs::symlink_status(root / "results")),
          "Expected physical example-owned results");
  const auto mode = request.at("mode").get<std::string>();
  if (mode == "source-group")
    return source_group(request);
  if (mode == "fence-records")
    return fence_records(request);
  if (mode == "output-group")
    return output_group(request);
  if (mode == "barriers")
    return barriers(request);
  require(mode == "reconcile", "Unknown correctness evidence mode");
  return reconcile(root, request);
}
} // namespace cdc
