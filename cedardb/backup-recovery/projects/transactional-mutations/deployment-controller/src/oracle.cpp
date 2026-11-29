#include "mutable.hpp"
#include <algorithm>
#include <charconv>
#include <limits>
namespace cedar::mutable_workload {
namespace {
int64_t integer(const std::string &text, const std::string &field) {
  int64_t value{};
  auto [last, error] =
      std::from_chars(text.data(), text.data() + text.size(), value);
  require(error == std::errc{} && last == text.data() + text.size(),
          "Invalid integer in mutable CSV field " + field + ": " +
              Json(text.substr(0, 128))
                  .dump(-1, ' ', false, Json::error_handler_t::replace) +
              " (" + std::to_string(text.size()) + " bytes)");
  return value;
}
} // namespace
std::array<int64_t, 2> pair_ids(int64_t index) {
  require(index >= 0, "Negative mutable pair index");
  auto left = index / 100 * 200 + index % 100;
  return {left, left + 100};
}
std::string operation(int64_t sequence) {
  return sequence % 2 ? "paired-update" : "delete-reinsert";
}
Json row_body(int64_t identity, int64_t revision, bool right) {
  int64_t amount = identity % 100000 * 17 % 100000;
  auto payload = body(identity);
  if (revision) {
    auto delta = 1 + revision % 997;
    amount += right ? -delta : delta;
    payload =
        payload.substr(0, 192) + sha256("mutable:" + std::to_string(identity) +
                                        ":" + std::to_string(revision));
  }
  return {{"id", identity},
          {"customer", identity % 10000},
          {"amount", amount},
          {"payload", payload},
          {"revision", revision}};
}
Json verify_reads(const fs::path &path, const Json &writes,
                  const Ids &committed) {
  require(fs::is_regular_file(fs::symlink_status(path)),
          "Missing expected reader journal");
  auto readers = journal(path);
  std::vector<std::pair<int64_t, int64_t>> acknowledgements;
  for (const auto &event : writes)
    if (event.at("kind") == "ok")
      acknowledgements.emplace_back(event.at("ended_ns"), event.at("seq"));
  std::sort(acknowledgements.begin(), acknowledgements.end());
  int64_t latest = 0;
  for (auto &[time, sequence] : acknowledgements) {
    (void)time;
    latest = std::max(latest, sequence);
    sequence = latest;
  }
  int64_t previous_request = 0, previous_sequence = 0, successes = 0;
  for (const auto &event : readers) {
    require(event.at("request").get<int64_t>() == previous_request + 1,
            "Reader request IDs skipped/reused");
    ++previous_request;
    auto kind = event.at("kind").get<std::string>();
    require(kind == "ok" || kind == "fail" || kind == "ambiguous",
            "Reader recorded snapshot mismatch or unknown outcome");
    if (kind != "ok")
      continue;
    auto sequence = event.at("seq").get<int64_t>();
    require(sequence >= previous_sequence &&
                (sequence == 0 || committed.contains(sequence)),
            "Reader observed regressed/nonexistent commit watermark");
    auto boundary = event.at("started_ns").get<int64_t>() - 10000000;
    auto bound = std::upper_bound(
        acknowledgements.begin(), acknowledgements.end(),
        std::pair{boundary, std::numeric_limits<int64_t>::max()});
    require(bound == acknowledgements.begin() ||
                sequence >= std::prev(bound)->second,
            "Snapshot predates an earlier acknowledged commit");
    previous_sequence = sequence;
    ++successes;
  }
  require(successes > 0, "Reader history has no successful snapshot");
  return {{"successful_snapshots", successes},
          {"requests", readers.size()},
          {"mismatches", 0},
          {"ack_lower_bound_clock_guard_ms", 10},
          {"scope", "Four-body repeatable-read snapshots and prior-ACK "
                    "watermark lower bounds; shared-VM UTC with a conservative "
                    "guard, not a general linearizability proof"}};
}
Json replay_exports(const fs::path &directory, int64_t count, int64_t pairs,
                    bool reader, const std::string &prefix) {
  require(count > 0 && count <= 10000000 && pairs > 0 &&
              pairs < count / 200 * 100,
          "Invalid mutable replay dimensions or reserved historical pair");
  require(prefix.empty() || prefix == "pre-teardown-",
          "Invalid mutable export prefix");
  require(fs::is_regular_file(fs::symlink_status(directory / "writer.jsonl")),
          "Missing expected writer journal");
  auto writes = journal(directory / "writer.jsonl");
  std::map<int64_t, Json> intents, outcomes;
  for (const auto &event : writes) {
    auto sequence = event.at("seq").get<int64_t>();
    auto kind = event.at("kind").get<std::string>();
    if (kind == "intent") {
      require(sequence > 0 && !intents.contains(sequence),
              "Duplicate/invalid mutation intent");
      auto ids = pair_ids((sequence - 1) / 2 % pairs);
      Json expected = Json::array(
          {row_body(ids[0], sequence), row_body(ids[1], sequence, true)});
      require(event.at("rows") == expected &&
                  event.at("operation") == operation(sequence),
              "Mutation intent differs from independent oracle");
      intents.emplace(sequence, event);
    } else {
      require(kind == "ok" || kind == "fail" || kind == "ambiguous" ||
                  kind == "mismatch",
              "Unknown mutation witness record");
      require(intents.contains(sequence) && !outcomes.contains(sequence),
              "Outcome lacks a unique preceding intent");
      require(kind != "mismatch", "Native application reported mismatch");
      outcomes.emplace(sequence, event);
    }
  }
  Ids committed, acknowledged;
  std::map<int64_t, Json> latest;
  int64_t previous = 0;
  csv_rows(directory / (prefix + "receipts.csv"),
           {"seq", "operation", "left_id", "right_id"},
           [&](const auto &record) {
             auto sequence = integer(record[0], "seq");
             require(sequence > previous && intents.contains(sequence),
                     "Native receipt duplicates/reorders or invents an intent");
             auto ids = pair_ids((sequence - 1) / 2 % pairs);
             require(integer(record[2], "left_id") == ids[0] &&
                         integer(record[3], "right_id") == ids[1] &&
                         record[1] == operation(sequence),
                     "Committed receipt has wrong operation/pair");
             require(!outcomes.contains(sequence) ||
                         outcomes.at(sequence).at("kind") != "fail",
                     "Known-failed mutation unexpectedly committed");
             committed.insert(sequence);
             latest[ids[0]] = row_body(ids[0], sequence);
             latest[ids[1]] = row_body(ids[1], sequence, true);
             previous = sequence;
           });
  for (const auto &[sequence, event] : outcomes)
    if (event.at("kind") == "ok") {
      require(committed.contains(sequence),
              "Acknowledged mutation receipt missing");
      acknowledged.insert(sequence);
    }
  std::array<std::array<int64_t, 3>, 100> groups{}, expected_groups{};
  int64_t observed = 0;
  csv_rows(directory / (prefix + "rows.csv"),
           {"id", "customer", "amount", "payload", "revision"},
           [&](const auto &record) {
             require(observed < count, "Mutable export has unexpected rows");
             Json actual = {{"id", integer(record[0], "id")},
                            {"customer", integer(record[1], "customer")},
                            {"amount", integer(record[2], "amount")},
                            {"payload", record[3]},
                            {"revision", integer(record[4], "revision")}};
             auto initial = row_body(observed);
             require(actual == (latest.contains(observed) ? latest.at(observed)
                                                          : initial),
                     "Wrong/missing/duplicate/partial mutable body: " +
                         std::to_string(observed));
             auto &bucket =
                 groups.at(actual.at("customer").get<size_t>() % 100);
             ++bucket[0];
             bucket[1] += actual.at("amount").get<int64_t>();
             bucket[2] += record[3].size();
             auto &expected =
                 expected_groups.at(initial.at("customer").get<size_t>() % 100);
             ++expected[0];
             expected[1] += initial.at("amount").get<int64_t>();
             expected[2] += initial.at("payload").get<std::string>().size();
             ++observed;
           });
  require(observed == count, "Mutable export missing seed identity");
  require(groups == expected_groups,
          "Committed mutations broke analytical bucket invariants");
  return {{"seed_rows_verified", observed},
          {"intents", intents.size()},
          {"acknowledged_transactions", acknowledged.size()},
          {"committed_transactions", committed.size()},
          {"applied_unacknowledged_intents",
           committed.size() - acknowledged.size()},
          {"acknowledged_loss", 0},
          {"wrong_duplicate_or_partial_rows", 0},
          {"groups_verified", 100},
          {"last_committed_seq", committed.empty() ? 0 : *committed.rbegin()},
          {"row_export_sha256", file_hash(directory / (prefix + "rows.csv"))},
          {"receipt_export_sha256",
           file_hash(directory / (prefix + "receipts.csv"))},
          {"read_history",
           reader ? verify_reads(directory / "reader.jsonl", writes, committed)
                  : Json(nullptr)}};
}
Json replay(const fs::path &directory, int64_t count, int64_t pairs,
            bool reader) {
  return replay_exports(directory, count, pairs, reader, "");
}
} // namespace cedar::mutable_workload
