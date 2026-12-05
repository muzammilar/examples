#include "history.hpp"
#include "prelaunch.hpp"
#include <algorithm>
#include <array>
#include <charconv>
#include <cerrno>
#include <unistd.h>
#include <fstream>
#include <iomanip>
#include <limits>
#include <map>
#include <memory>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#ifdef __APPLE__
#define COMMON_DIGEST_FOR_OPENSSL
#include <CommonCrypto/CommonDigest.h>
#else
#include <openssl/evp.h>
#endif
namespace ducklab {
std::string_view history_source_sha256() noexcept {
  return DUCKLAB_SOURCE_DIGEST;
}
namespace {
[[noreturn]] void fail(const std::string &message) {
  throw std::runtime_error(message);
}
class Digest {
#ifdef __APPLE__
  CC_SHA256_CTX context{};
#else
  std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)> context{
      EVP_MD_CTX_new(), EVP_MD_CTX_free};
#endif
public:
  Digest() {
#ifdef __APPLE__
    CC_SHA256_Init(&context);
#else
    if (!context ||
        EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) != 1)
      fail("SHA256 initialization failed");
#endif
  }
  void update(const char *data, std::size_t size) {
#ifdef __APPLE__
    CC_SHA256_Update(&context, data, static_cast<CC_LONG>(size));
#else
    if (EVP_DigestUpdate(context.get(), data, size) != 1)
      fail("SHA256 update failed");
#endif
  }
  std::string finish() {
    std::array<unsigned char, 32> bytes{};
#ifdef __APPLE__
    CC_SHA256_Final(bytes.data(), &context);
#else
    unsigned int length = 0;
    if (EVP_DigestFinal_ex(context.get(), bytes.data(), &length) != 1 ||
        length != bytes.size())
      fail("SHA256 finalization failed");
#endif
    std::ostringstream out;
    for (auto byte : bytes)
      out << std::hex << std::setfill('0') << std::setw(2)
          << static_cast<int>(byte);
    return out.str();
  }
};
std::ifstream open(const fs::path &path) {
  std::ifstream stream(path, std::ios::binary);
  if (!stream)
    fail("cannot open " + path.string());
  return stream;
}
std::int64_t integer(const std::string &value) {
  std::int64_t result{};
  auto [end, error] =
      std::from_chars(value.data(), value.data() + value.size(), result);
  if (error != std::errc{} || end != value.data() + value.size())
    fail("invalid CSV integer");
  return result;
}
std::int64_t number(const json &object, const char *field) {
  const auto &value = object.at(field);
  if (!value.is_number_integer() ||
      (value.is_number_unsigned() &&
       value.get<std::uint64_t>() >
           std::uint64_t(std::numeric_limits<std::int64_t>::max())))
    fail("expected bounded integer: " + std::string(field));
  return value.get<std::int64_t>();
}
std::vector<fs::path> matching(const fs::path &root,
                               const std::regex &expression) {
  std::vector<fs::path> result;
  for (const auto &entry : fs::directory_iterator(root))
    if (entry.is_regular_file() &&
        std::regex_match(entry.path().filename().string(), expression))
      result.push_back(entry.path());
  std::sort(result.begin(), result.end());
  return result;
}
std::string label_pattern(const std::string &label) {
  if (!std::regex_match(label, std::regex("[a-z][a-z0-9-]*")))
    fail("invalid legacy label");
  return label + "-.*";
}

class CsvInput {
  std::ifstream stream;
  Digest digest;
  std::uint64_t bytes = 0;

public:
  explicit CsvInput(const fs::path &path) : stream(open(path)) {}

  bool read(std::string &line) {
    if (!std::getline(stream, line)) {
      if (!stream.eof() || stream.bad())
        fail("CSV read failed");
      return false;
    }
    // Hash the bytes this parser actually consumed, including CRLF and a
    // possibly unterminated final line.
    digest.update(line.data(), line.size());
    bytes += line.size();
    if (!stream.eof()) {
      digest.update("\n", 1);
      ++bytes;
    }
    return true;
  }

  json metadata() {
    return {{"csv_sha256", digest.finish()}, {"csv_bytes", bytes}};
  }
};

// Exports contain only integer and hexadecimal bodies. Reject quoted/general
// CSV rather than silently misparse an unsupported field; DuckDB COPY uses
// CRLF.
std::vector<std::string> csv_row(CsvInput &stream) {
  std::string line;
  if (!stream.read(line))
    return {};
  if (!line.empty() && line.back() == '\r')
    line.pop_back();
  if (line.find_first_of("\"\r") != std::string::npos)
    fail("unsupported CSV field encoding");
  std::vector<std::string> result;
  std::size_t start = 0;
  for (;;) {
    auto end = line.find(',', start);
    result.push_back(
        line.substr(start, end == std::string::npos ? end : end - start));
    if (end == std::string::npos)
      return result;
    start = end + 1;
  }
}
void header(CsvInput &stream, bool payload) {
  std::vector<std::string> expected{"event_id", "customer_id", "amount_cents"};
  if (payload)
    expected.push_back("payload");
  expected.insert(expected.end(), {"batch_start", "batch_end"});
  if (csv_row(stream) != expected)
    fail("unexpected export columns");
}
struct Intent {
  json event;
  json outcome;
  std::int64_t count = 0;
};
using Intents = std::map<std::int64_t, Intent>;
Intents write_intents(const fs::path &root, const json &config) {
  const auto clients = number(config, "clients"),
             batch = number(config, "batch_rows"),
             seed = number(config, "rows");
  if (clients < 1 || clients > 8 || batch < 1 || batch > 10000 || seed < 1 ||
      seed > 100000000)
    fail("invalid workload limits");
  auto paths = matching(root, std::regex("writer-.*[.]jsonl"));
  if (paths.size() != static_cast<std::size_t>(clients))
    fail("missing or unexpected writer history");
  Intents intents;
  for (std::int64_t worker = 0; worker < clients; ++worker) {
    const auto path = root / ("writer-" + std::to_string(worker) + ".jsonl");
    std::set<std::int64_t> pending;
    std::int64_t seq = 0;
    for (const auto &event : events(path)) {
      const auto first = number(event, "first"), end = number(event, "end");
      if (event.at("kind") == "intent") {
        ++seq;
        if (seq > (std::numeric_limits<std::int64_t>::max() - seed) /
                      (clients * batch))
          fail("intent ID overflow");
        const auto expected = seed + ((seq - 1) * clients + worker) * batch;
        if (first != expected || end != first + batch ||
            number(event, "seq") != seq || number(event, "worker") != worker ||
            intents.contains(first))
          fail("duplicate/invalid mutation intent");
        intents.emplace(first, Intent{event, nullptr, 0});
        pending.insert(first);
      } else {
        if (!pending.erase(first) ||
            end != number(intents.at(first).event, "end"))
          fail("outcome without matching intent");
        const auto kind = event.at("kind").get<std::string>();
        if (kind != "ok" && kind != "fail" && kind != "ambiguous")
          fail("unknown writer outcome");
        intents.at(first).outcome = event;
      }
    }
    if (!pending.empty())
      fail("writer stopped without every intent outcome");
  }
  return intents;
}
bool contains(const json &labels, const std::string &label) {
  return std::find(labels.begin(), labels.end(), label) != labels.end();
}
using LegacyRange = std::pair<std::int64_t, std::int64_t>;

std::map<LegacyRange, std::string> legacy_acknowledgements(const fs::path &root,
                                                           const json &labels) {
  std::map<LegacyRange, std::string> acknowledged;
  for (const auto &label_json : labels) {
    auto label = label_json.get<std::string>();
    for (const auto &path :
         matching(root, std::regex(label_pattern(label) + "[.]jsonl")))
      for (const auto &event : events(path)) {
        LegacyRange key{number(event, "first_id"), number(event, "end_id")};
        if (key.first < 0 || key.second <= key.first ||
            !acknowledged.emplace(key, label).second)
          fail("duplicate/invalid legacy acknowledgement");
      }
  }
  return acknowledged;
}

void replica_witnesses(const fs::path &root, std::int64_t rows) {
  const auto replica = load(root / "replica-test.json");
  const auto batch = number(replica, "batch_rows");
  if (rows != number(replica, "configured_rows") || batch < 1 ||
      batch > rows / 20 || rows > std::numeric_limits<std::int64_t>::max() / 3)
    fail("replica archive parameters differ from witnessed workload");

  auto coverage = [&](const std::string &label, std::int64_t first,
                      std::int64_t end, bool complete) {
    std::int64_t cursor = first, count = 0;
    for (const auto &[range, phase] :
         legacy_acknowledgements(root, json::array({label}))) {
      (void)phase;
      const auto [lo, hi] = range;
      if (lo < cursor || hi > end || (complete && lo != cursor))
        fail("invalid replica " + label + " acknowledgement coverage");
      cursor = hi;
      count += hi - lo;
    }
    if (complete && cursor != end)
      fail("incomplete replica " + label + " acknowledgement coverage");
    return count;
  };

  const auto seed = rows / 2, live = 3 * rows / 4;
  coverage("seed", 0, seed, true);
  coverage("live", seed, live, true);
  const auto faults = coverage("fault", live, rows, false);
  if (faults < 2 * batch ||
      faults != number(replica.at("promoted").at("missing_by_phase"), "fault"))
    fail("replica fault acknowledgements differ from promotion witness");
  coverage("promoted", rows, rows + 10 * batch, true);
}
} // namespace
void verify_replica_witnesses(const fs::path &root, std::int64_t rows) {
  replica_witnesses(root, rows);
}
json load(const fs::path &path) {
  auto stream = open(path);
  return json::parse(stream);
}
std::string sha256(const std::string &value) {
  Digest digest;
  digest.update(value.data(), value.size());
  return digest.finish();
}
std::string sha256_file(const fs::path &path) {
  auto stream = open(path);
  Digest digest;
  std::array<char, 65536> block{};
  while (stream.read(block.data(), block.size()) || stream.gcount())
    digest.update(block.data(), stream.gcount());
  if (!stream.eof())
    fail("hash read failed: " + path.string());
  return digest.finish();
}
std::vector<json> events(const fs::path &path) {
  auto stream = open(path);
  std::vector<json> result;
  std::string line;
  while (std::getline(stream, line)) {
    if (stream.eof())
      fail("incomplete history: " + path.string());
    if (line.find('\0') != line.npos)
      fail("invalid history record bytes: " + path.string());
    result.push_back(json::parse(line));
  }
  if (!stream.eof())
    fail("history read failed: " + path.string());
  return result;
}
json body(std::int64_t id, std::int64_t first, std::int64_t end,
          std::int64_t customers) {
  if (id < 0 || customers < 1)
    fail("invalid event identity/customers");
  return json::array({id, id % customers, id % 10000 + 1,
                      sha256(std::to_string(id)), first, end});
}
json reconcile(const fs::path &csv, const fs::path &root, const json &config) {
  auto intents = write_intents(root, config);
  const auto seed = number(config, "rows"),
             customers = number(config, "customers");
  if (customers < 1 || customers > seed)
    fail("invalid customers");
  std::int64_t previous = -1, rows = 0, seed_count = 0;
  CsvInput stream(csv);
  header(stream, true);
  for (auto row = csv_row(stream); !row.empty(); row = csv_row(stream)) {
    if (row.size() != 6)
      fail("wrong export field count");
    const auto id = integer(row[0]), first = integer(row[4]),
               end = integer(row[5]);
    if (id <= previous)
      fail("duplicate or unordered event");
    previous = id;
    ++rows;
    if (id < seed) {
      if (id != rows - 1 || first != 0 || end != seed)
        fail("seed body missing or wrong batch");
      ++seed_count;
    } else {
      auto intent = intents.find(first);
      if (intent == intents.end() ||
          number(intent->second.event, "end") != end || id < first || id >= end)
        fail("event outside witnessed intents");
      ++intent->second.count;
    }
    if (json::array({id, integer(row[1]), integer(row[2]), row[3], first,
                     end}) != body(id, first, end, customers))
      fail("wrong event body");
  }
  if (seed_count != seed)
    fail("seed rows missing");
  std::int64_t ack_batches = 0, ack_rows = 0, unack = 0;
  for (const auto &[first, intent] : intents) {
    auto expected = number(intent.event, "end") - first;
    if (intent.count != 0 && intent.count != expected)
      fail("partially committed batch");
    if (intent.outcome.at("kind") == "ok") {
      ++ack_batches;
      ack_rows += expected;
      if (intent.count != expected)
        fail("acknowledged batch missing");
    } else {
      unack += intent.count != 0;
      if (intent.outcome.at("kind") == "fail" && intent.count)
        fail("known pre-submission failure produced rows");
    }
  }
  std::int64_t watermark_before = 0, reads = 0;
  for (const auto &event : events(root / "reader.jsonl")) {
    if (event.at("kind") == "mismatch")
      fail("reader observed wrong acknowledged data");
    if (event.at("kind") != "ok")
      continue;
    ++reads;
    std::vector<json> expected{body(0, 0, seed, customers),
                               body(seed - 1, 0, seed, customers)};
    const auto &watermark = event.at("acknowledged_ended_ns");
    const auto value =
        watermark.is_null() ? 0 : number(event, "acknowledged_ended_ns");
    if (value < watermark_before)
      fail("reader acknowledgement watermark moved backward");
    watermark_before = value;
    if (!watermark.is_null()) {
      const Intent *selected = nullptr;
      for (const auto &[first, intent] : intents) {
        (void)first;
        if (intent.outcome.at("kind") == "ok" &&
            number(intent.outcome, "ended_ns") == value &&
            value < number(event, "started_ns")) {
          if (selected)
            fail("ambiguous acknowledgement watermark");
          selected = &intent;
        }
      }
      if (!selected)
        fail("read targets unwitnessed acknowledgement");
      const auto first = number(selected->event, "first"),
                 end = number(selected->event, "end");
      expected.push_back(body(first, first, end, customers));
      expected.push_back(body(end - 1, first, end, customers));
    }
    std::sort(expected.begin(), expected.end());
    if (event.at("actual") != json(expected) ||
        event.at("expected") != json(expected))
      fail("reader history differs from independent oracle");
  }
  json result = stream.metadata();
  result.update({{"rows_verified", rows},
                 {"seed_rows_verified", seed},
                 {"mutation_intents", intents.size()},
                 {"acknowledged_batches", ack_batches},
                 {"acknowledged_rows", ack_rows},
                 {"applied_unacknowledged_batches", unack},
                 {"acknowledged_missing", 0},
                 {"wrong_duplicate_partial_or_unexpected_rows", 0},
                 {"successful_reads_verified", reads}});
  return result;
}
json reconcile_legacy(const fs::path &csv, const fs::path &root,
                      const json &options) {
  const auto customers = number(options, "customers");
  if (customers < 1)
    fail("invalid customers");
  const auto acknowledged = legacy_acknowledgements(root, options.at("labels"));
  std::map<LegacyRange, std::string> possible;
  for (const auto &label_json : options.value("error_labels", json::array())) {
    auto label = label_json.get<std::string>();
    for (const auto &path :
         matching(root, std::regex(label_pattern(label) + "-errors[.]json")))
      for (const auto &event : load(path))
        if (event.at("outcome") == "ambiguous") {
          LegacyRange key{number(event, "first_id"), number(event, "end_id")};
          if (key.first < 0 || key.second <= key.first)
            fail("invalid ambiguous legacy range");
          possible[key] = label;
        }
  }
  std::map<LegacyRange, std::int64_t> counts;
  for (const auto &[key, label] : acknowledged) {
    (void)label;
    counts[key] = 0;
  }
  for (const auto &[key, label] : possible) {
    (void)label;
    counts[key] = 0;
  }
  CsvInput stream(csv);
  header(stream, false);
  std::int64_t previous = -1, rows = 0, ack_rows = 0, unack = 0;
  for (auto row = csv_row(stream); !row.empty(); row = csv_row(stream)) {
    if (row.size() != 5)
      fail("wrong legacy field count");
    auto id = integer(row[0]), first = integer(row[3]), end = integer(row[4]);
    LegacyRange key{first, end};
    if (id <= previous || !counts.contains(key) || id < first || id >= end ||
        integer(row[1]) != id % customers || integer(row[2]) != id % 10000 + 1)
      fail("wrong, duplicated or unexpected legacy body");
    previous = id;
    ++rows;
    ++counts.at(key);
  }
  json missing = json::object();
  for (const auto &[key, count] : counts) {
    auto required = key.second - key.first;
    if (count != 0 && count != required)
      fail("partial legacy batch");
    auto ack = acknowledged.find(key);
    if (ack != acknowledged.end()) {
      ack_rows += required;
      if (count != required) {
        missing[ack->second] =
            missing.value(ack->second, std::int64_t(0)) + required;
        if (!contains(options.value("missing_labels", json::array()),
                      ack->second))
          fail("legacy acknowledged rows missing");
      }
    } else if (count)
      ++unack;
  }
  json result = stream.metadata();
  result.update({{"rows_verified", rows},
                 {"acknowledged_rows", ack_rows},
                 {"missing_acknowledged_by_label", missing},
                 {"applied_unacknowledged_batches", unack},
                 {"wrong_duplicate_or_partial_rows", 0}});
  return result;
}
std::string sha256_descriptor(int descriptor, std::uint64_t expected_bytes) {
  Digest digest;
  std::array<char,65536> buffer{};
  std::uint64_t consumed=0;
  for (;;) {
    const auto count=::read(descriptor,buffer.data(),buffer.size());
    if (count==0) break;
    if (count<0 && errno==EINTR) continue;
    if (count<0 || static_cast<std::uint64_t>(count)>expected_bytes-consumed)
      fail("opened hash input changed or could not be read");
    digest.update(buffer.data(),static_cast<std::size_t>(count));
    consumed+=static_cast<std::uint64_t>(count);
  }
  if (consumed!=expected_bytes) fail("opened hash input was truncated");
  return digest.finish();
}
json witness_hashes(const fs::path &root) {
  json result = json::object();
  std::vector<fs::path> paths =
      matching(root, std::regex(".*([.]jsonl|-errors[.]json)"));
  if (fs::is_directory(root / "live"))
    for (const auto &entry : fs::directory_iterator(root / "live"))
      if (entry.is_directory()) {
        auto selected = matching(entry.path(),
                                 std::regex("writer-.*[.]jsonl|reader[.]jsonl|"
                                            "config[.]json|generation[.]json"));
        paths.insert(paths.end(), selected.begin(), selected.end());
      }
  std::sort(paths.begin(), paths.end());
  for (const auto &path : paths)
    result[path.lexically_relative(root).generic_string()] = sha256_file(path);
  return result;
}
json replay_archive(const fs::path &root) {
  prelaunch_archive_guard(root);
  const auto data = load(root / "result.json");
  const auto base = root.parent_path();
  if (data.at("passed") != true || fs::exists(root / "failure.json") ||
      data.at("history_sha256") != witness_hashes(base))
    fail("stale or failed all-history archive; preserve native volumes");
  replica_witnesses(base, number(data.at("parameters"), "rows"));
  // The retained witnesses, not the archive's self-declared result roster,
  // determine every historical body that must be exported and replayed.
  std::set<std::string> expected_cases;
  if (fs::is_directory(base / "live")) {
    for (const auto &entry : fs::directory_iterator(base / "live")) {
      if (!entry.is_directory())
        continue;
      const auto path = entry.path();
      const bool config = fs::exists(path / "config.json");
      const bool generation = fs::exists(path / "generation.json");
      if (!config && !generation)
        continue;
      const auto name = path.filename().string();
      if (config && !generation && prelaunch_archive_case(root, path, data))
        continue;
      if (!config || !generation ||
          !std::regex_match(name, std::regex("[0-9a-f]{32}")) ||
          load(path / "config.json").at("table") != "live_" + name)
        fail("incomplete or invalid independently witnessed case inventory");
      expected_cases.insert(name);
    }
  }
  if (fs::exists(base / "disk-test.json") ||
      !matching(base, std::regex("disk-.*[.]jsonl")).empty())
    expected_cases.insert("legacy-disk");
  std::set<std::string> observed_cases;
  for (const auto &item : data.at("historical_cases"))
    if (!observed_cases.insert(item.at("case").get<std::string>()).second)
      fail("duplicate historical archive case");
  if (observed_cases != expected_cases)
    fail(
        "historical archive roster differs from independent witness inventory");
  auto expected_csv = expected_cases;
  expected_csv.insert("fenced-primary-source");
  expected_csv.insert("promoted-standby");
  std::set<std::string> observed_csv;
  for (const auto &[name, value] : data.at("csv_files").items()) {
    (void)value;
    observed_csv.insert(name);
  }
  if (observed_csv != expected_csv)
    fail("archive CSV inventory differs from independent witness inventory");
  auto csv_file = [&](const std::string &name) {
    auto path =
        fs::canonical(root / data.at("csv_files").at(name).get<std::string>());
    auto relative = path.lexically_relative(fs::canonical(root));
    if (relative.empty() || *relative.begin() == "..")
      fail("archive path escaped example");
    return path;
  };
  const auto customers = data.at("parameters").at("customers");
  for (const auto &item : data.at("historical_cases")) {
    auto name = item.at("case").get<std::string>();
    json proof;
    if (name == "legacy-disk")
      proof =
          reconcile_legacy(csv_file(name), base,
                           {{"labels", {"disk"}}, {"customers", customers}});
    else {
      if (!std::regex_match(name, std::regex("[0-9a-f]{32}")))
        fail("invalid historical case identity");
      auto old = base / "live" / name;
      proof = reconcile(csv_file(name), old, load(old / "config.json"));
    }
    if (proof != item.at("proof"))
      fail("historical archive proof changed");
  }
  auto source = reconcile_legacy(csv_file("fenced-primary-source"), base,
                                 {{"labels", {"seed", "live", "fault"}},
                                  {"error_labels", {"fault"}},
                                  {"customers", customers}});
  json labels = {"seed", "live", "fault", "promoted"};
  if (!matching(base, std::regex("benchmark-.*[.]jsonl")).empty())
    labels.push_back("benchmark");
  auto destination = reconcile_legacy(csv_file("promoted-standby"), base,
                                      {{"labels", labels},
                                       {"missing_labels", {"fault"}},
                                       {"customers", customers}});
  if (source != data.at("fenced_primary_source") ||
      destination != data.at("promoted_standby"))
    fail("source/destination archive proof changed");
  return {{"passed", true},
          {"scope", "Offline replay only; no native fencing, fixture "
                    "registration or teardown authorization."}};
}
std::int64_t verify_arc(const std::string &memory, std::int64_t effective,
                        std::int64_t expected) {
  std::smatch match;
  if (!std::regex_search(
          memory, match,
          std::regex("^c_max\\s+\\d+\\s+(\\d+)\\s*$", std::regex::multiline)) ||
      integer(match[1].str()) != expected || effective != expected)
    fail("effective ZFS ARC maximum differs from declared value");
  return expected;
}
} // namespace ducklab
