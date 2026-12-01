#include <algorithm>
#include <array>
#include <cstdint>
#include <set>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <unordered_map>
#include <vector>

#include <nlohmann/json.hpp>
#include <openssl/sha.h>

namespace {
using Json = nlohmann::ordered_json;
using Body = std::array<std::uint64_t, 4>;

constexpr std::array fields{"id", "customer_id", "amount_cents",
                            "event_second"};

void require(bool valid, std::string_view message) {
  if (!valid) {
    throw std::runtime_error(std::string(message));
  }
}

Json parse_record(const std::string &line) {
  std::vector<std::set<std::string>> keys;
  return Json::parse(line, [&](int, Json::parse_event_t event, Json &value) {
    if (event == Json::parse_event_t::object_start) {
      keys.emplace_back();
    } else if (event == Json::parse_event_t::key) {
      require(keys.back().insert(value.get<std::string>()).second,
              "Duplicate JSON key in source witness");
    } else if (event == Json::parse_event_t::object_end) {
      keys.pop_back();
    }
    return true;
  });
}

std::uint64_t positive(const Json &value) {
  require(value.is_number_unsigned(),
          "Expected an unsigned integer in witness evidence");
  auto number = value.get<std::uint64_t>();
  require(number > 0 && number <= INT64_MAX,
          "Witness value is outside its PostgreSQL range");
  return number;
}

bool lower_hex(std::string_view value, std::size_t length) {
  return value.size() == length &&
         std::all_of(value.begin(), value.end(), [](char digit) {
           return (digit >= '0' && digit <= '9') ||
                  (digit >= 'a' && digit <= 'f');
         });
}

std::string body_digest(const Body &body) {
  const auto value = std::to_string(body[0]) + ':' + std::to_string(body[1]) +
                     ':' + std::to_string(body[2]) + ':' +
                     std::to_string(body[3]);
  std::array<unsigned char, SHA256_DIGEST_LENGTH> bytes{};
  require(SHA256(reinterpret_cast<const unsigned char *>(value.data()),
                 value.size(), bytes.data()) != nullptr,
          "Could not hash source witness body");
  std::string hex;
  hex.reserve(bytes.size() * 2);
  for (const auto byte : bytes) {
    hex += "0123456789abcdef"[byte >> 4];
    hex += "0123456789abcdef"[byte & 15];
  }
  return hex;
}

Body witness_body(const Json &record) {
  Body body{};
  std::transform(fields.begin(), fields.end(), body.begin(),
                 [&](const auto *key) { return positive(record.at(key)); });
  return body;
}

Json verified_replicas(const Json &summaries) {
  require(summaries.is_array(), "Expected replica summaries");
  std::set<std::string> hosts;
  std::string digest;
  std::uint64_t rows = 0;
  auto replicas = Json::array();
  for (const auto &record : summaries) {
    if (record.value("event", "") != "verified") {
      continue;
    }
    const auto host = record.at("host").get<std::string>();
    const auto candidate = record.at("body_sha256").get<std::string>();
    const auto count = positive(record.at("rows"));
    require((host == "ch1" || host == "ch2" || host == "ch3") &&
                hosts.insert(host).second && lower_hex(candidate, 64),
            "Invalid fixed-replica body check");
    require(replicas.empty() || (candidate == digest && count == rows),
            "Fixed-replica bodies disagree");
    digest = candidate;
    rows = count;
    replicas.push_back(record);
  }
  require(replicas.size() == 3, "Incomplete fixed-replica body checks");
  return replicas;
}

using Receipts = std::unordered_map<std::string, Body>;

Receipts source_receipts(const Json &rows) {
  require(rows.is_array(), "Expected PostgreSQL source receipts");
  Receipts receipts;
  for (const auto &row : rows) {
    require(row.is_array() && row.size() == 5,
            "Malformed PostgreSQL source receipt");
    const Body body{positive(row[0]), positive(row[1]), positive(row[2]),
                    positive(row[3])};
    require(receipts.emplace(row[4].get<std::string>(), body).second,
            "Duplicate source receipts");
  }
  return receipts;
}

std::uint64_t verify_history(const Json &history, Receipts &receipts) {
  const auto run = history.at("run").get<std::string>();
  require(lower_hex(run, 32), "Invalid witnessed run identity");
  std::unordered_map<std::uint64_t, Body> pending;
  std::uint64_t acks = 0;
  std::uint64_t intents = 0;
  const auto &journal = history.at("body").get_ref<const std::string &>();
  require(!journal.empty() && journal.back() == '\n' &&
              journal.find('\0') == std::string::npos,
          "Invalid witness journal framing");
  std::istringstream stream(journal);
  std::string line;
  while (std::getline(stream, line)) {
    const auto record = parse_record(line);
    const auto event = record.at("event").get<std::string>();
    require(event == "intent" || event == "ack",
            "Ambiguous source write needs diagnosis");
    const auto sequence = positive(record.at("sequence"));
    const auto receipt = record.at("receipt").get<std::string>();
    require(receipt == run + ':' + std::to_string(sequence),
            "Invalid receipt identity");
    const auto body = witness_body(record);
    require(record.at("sha256") == body_digest(body),
            "Witness checksum differs from declared body");
    if (event == "intent") {
      require(sequence == ++intents, "Repeated or skipped intent sequence");
      pending.emplace(sequence, body);
      continue;
    }
    const auto position = pending.find(sequence);
    require(position != pending.end(), "Invalid ACK history");
    require(position->second == body, "ACK differs from intent");
    const auto source = receipts.find(receipt);
    require(source != receipts.end() && source->second == body,
            "Acknowledged insert/receipt missing or changed");
    pending.erase(position);
    receipts.erase(source);
    acks++;
  }
  require(pending.empty() && acks > 0, "Incomplete source witness");
  return acks;
}
} // namespace

Json reconcile_witness(const Json &request) {
  auto replicas = verified_replicas(request.at("replicas"));
  auto remaining = source_receipts(request.at("receipts"));
  const auto &journals = request.at("histories");
  require(journals.is_array() && !journals.empty(),
          "No external source witness");
  auto histories = Json::array();
  std::set<std::string> runs;
  std::uint64_t total = 0;
  for (const auto &journal : journals) {
    const auto run = journal.at("run").get<std::string>();
    require(runs.insert(run).second, "Duplicate witnessed run");
    const auto acks = verify_history(journal, remaining);
    histories.push_back({{"journal", "results/cases/" + run + "/witness.jsonl"},
                         {"acks", acks}});
    total += acks;
  }
  require(remaining.empty(), "Unwitnessed PostgreSQL live receipts");
  return {{"replicas", std::move(replicas)},
          {"histories", std::move(histories)},
          {"total_acks", total},
          {"wrong_or_missing", 0}};
}

Json verified_cdc_replicas(const Json &rows) { return verified_replicas(rows); }
