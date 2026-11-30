#include "history.hpp"
#include "journal.hpp"
#include <fstream>
#include <functional>
#include <iostream>
#include <stdexcept>
#include <unistd.h>
using namespace ducklab;
namespace {
void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
void rejects(const std::function<void()> &action) {
  bool rejected = false;
  try {
    action();
  } catch (const std::exception &) {
    rejected = true;
  }
  require(rejected, "invalid fixture was accepted");
}
struct Fixture {
  fs::path root;
  json config{{"rows", 4}, {"customers", 2}, {"clients", 1}, {"batch_rows", 2}};
  json intent{
      {"kind", "intent"}, {"first", 4}, {"end", 6}, {"worker", 0}, {"seq", 1}};
  json outcome, read;
  std::vector<json> rows;
  Fixture() {
    char name[] = "history-test-XXXXXX";
    auto created = mkdtemp(name);
    if (!created)
      throw std::runtime_error("cannot create fixture");
    root = created;
    outcome = intent;
    outcome["kind"] = "ok";
    outcome["ended_ns"] = 10;
    for (int id = 0; id < 6; ++id)
      rows.push_back(body(id, id < 4 ? 0 : 4, id < 4 ? 4 : 6, 2));
    json expected = json::array({rows[0], rows[3], rows[4], rows[5]});
    read = {{"kind", "ok"},
            {"expected", expected},
            {"actual", expected},
            {"started_ns", 20},
            {"acknowledged_ended_ns", 10}};
    reset();
  }
  ~Fixture() {
    // Never recursively remove a tree. Only this fixture's known files.
    for (auto name : {"writer-0.jsonl",
                      "reader.jsonl",
                      "rows.csv",
                      "fault-0.jsonl",
                      "seed-0.jsonl",
                      "legacy.csv",
                      "fault-0-errors.json",
                      "result.json",
                      "phases.jsonl",
                      "disk-0.jsonl",
                      "promoted-0.jsonl",
                      "archive/legacy.csv",
                      "archive/source.csv",
                      "archive/destination.csv",
                      "archive/result.json",
                      "archive/live.csv",
                      "live/0123456789abcdef0123456789abcdef/writer-0.jsonl",
                      "live/0123456789abcdef0123456789abcdef/reader.jsonl",
                      "live/0123456789abcdef0123456789abcdef/config.json",
                      "live/0123456789abcdef0123456789abcdef/generation.json",
                      "live/0123456789abcdef0123456789abcdef",
                      "live",
                      "archive"}) {
      std::error_code ignored;
      fs::remove(root / name, ignored);
    }
    std::error_code ignored;
    fs::remove(root, ignored);
  }
  void write(const std::string &name, const std::string &value) {
    std::ofstream stream(root / name, std::ios::binary | std::ios::trunc);
    stream << value;
    if (!stream)
      throw std::runtime_error("fixture write failed");
  }
  void journals() {
    write("writer-0.jsonl", intent.dump() + "\n" + outcome.dump() + "\n");
  }
  void csv() {
    std::string text =
        "event_id,customer_id,amount_cents,payload,batch_start,batch_end\r\n";
    for (const auto &row : rows) {
      for (std::size_t field = 0; field < row.size(); ++field) {
        if (field)
          text += ',';
        text += row[field].is_string() ? row[field].get<std::string>()
                                       : row[field].dump();
      }
      text += "\r\n";
    }
    write("rows.csv", text);
  }
  void reset() {
    journals();
    write("reader.jsonl", read.dump() + "\n");
    csv();
  }
  json proof() { return reconcile(root / "rows.csv", root, config); }
};
} // namespace
int main() {
  try {
    require(
        sha256("abc") ==
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "SHA256 vector mismatch");
    {
      Fixture f;
      auto proof = f.proof();
      require(proof["acknowledged_rows"] == 2 &&
                  proof["successful_reads_verified"] == 1,
              "healthy replay failed");
      const auto valid_rows = f.rows;
      for (int bad : {0, 1, 2, 3, 4}) {
        f.rows = valid_rows;
        if (bad == 0)
          f.rows.pop_back();
        if (bad == 1)
          f.rows.erase(f.rows.begin() + 3);
        if (bad == 2)
          f.rows.resize(4);
        if (bad == 3)
          f.rows[4][2] = 999;
        if (bad == 4)
          f.rows.push_back(f.rows.back());
        f.csv();
        rejects([&] { f.proof(); });
      }
      f.rows = valid_rows;
      f.reset();
      f.read["actual"][0][2] = 999;
      f.read["expected"][0][2] = 999;
      f.write("reader.jsonl", f.read.dump() + "\n");
      rejects([&] { f.proof(); });
    }
    for (auto kind : {"ambiguous", "fail"}) {
      Fixture f;
      f.outcome["kind"] = kind;
      f.journals();
      f.write("reader.jsonl", "");
      if (std::string(kind) == "fail")
        rejects([&] { f.proof(); });
      else {
        auto proof = f.proof();
        require(proof["acknowledged_rows"] == 0 &&
                    proof["applied_unacknowledged_batches"] == 1,
                "ambiguous commit became ACK");
        f.rows.resize(4);
        f.csv();
        require(f.proof()["applied_unacknowledged_batches"] == 0,
                "absent ambiguous commit rejected");
      }
    }
    {
      Fixture f;
      f.read["started_ns"] = 5;
      f.reset();
      rejects([&] { f.proof(); });
      f.write("writer-0.jsonl", f.intent.dump() + "\n");
      rejects([&] { f.proof(); });
      f.write("writer-0.jsonl", f.intent.dump());
      rejects([&] { events(f.root / "writer-0.jsonl"); });
      f.outcome["kind"] = "other";
      f.journals();
      rejects([&] { f.proof(); });
      f.outcome["kind"] = "ok";
      f.intent["worker"] = 1;
      f.journals();
      rejects([&] { f.proof(); });
      f.intent["worker"] = 0;
      f.intent["seq"] = 2;
      f.journals();
      rejects([&] { f.proof(); });
      f.intent["seq"] = 1;
      f.journals();
      f.config["clients"] = 2;
      rejects([&] { f.proof(); });
      f.config["clients"] = 1;
      f.config["customers"] = 0;
      rejects([&] { f.proof(); });
    }
    {
      Fixture f;
      f.write("seed-0.jsonl", "{\"first_id\":0,\"end_id\":4}\n");
      f.write("fault-0.jsonl", "{\"first_id\":4,\"end_id\":6}\n");
      const std::string header =
          "event_id,customer_id,amount_cents,batch_start,batch_end\r\n";
      std::string rows;
      for (int id = 0; id < 4; ++id)
        rows += std::to_string(id) + "," + std::to_string(id % 2) + "," +
                std::to_string(id + 1) + ",0,4\r\n";
      f.write("legacy.csv", header + rows);
      json options{{"customers", 2},
                   {"labels", {"seed", "fault"}},
                   {"missing_labels", {"fault"}}};
      auto proof = reconcile_legacy(f.root / "legacy.csv", f.root, options);
      require(proof["missing_acknowledged_by_label"] == json{{"fault", 2}},
              "asynchronous RPO changed");
      options.erase("missing_labels");
      rejects(
          [&] { reconcile_legacy(f.root / "legacy.csv", f.root, options); });
      f.write("legacy.csv", header + rows + "4,0,5,4,6\r\n");
      rejects(
          [&] { reconcile_legacy(f.root / "legacy.csv", f.root, options); });
      f.write("legacy.csv", header + rows + "4,0,5,4,6\r\n5,1,6,4,6\r\n");
      require(reconcile_legacy(f.root / "legacy.csv", f.root,
                               options)["rows_verified"] == 6,
              "source tail reconciliation failed");
      fs::remove(f.root / "fault-0.jsonl");
      f.write("fault-0-errors.json",
              "[{\"first_id\":4,\"end_id\":6,\"outcome\":\"ambiguous\"}]");
      options["error_labels"] = {"fault"};
      require(reconcile_legacy(f.root / "legacy.csv", f.root,
                               options)["applied_unacknowledged_batches"] == 1,
              "ambiguous legacy commit lost");
      f.write("legacy.csv", header + "0,1,1,0,4\r\n");
      rejects(
          [&] { reconcile_legacy(f.root / "legacy.csv", f.root, options); });
      auto before = witness_hashes(f.root);
      f.write("seed-0.jsonl", "{\"first_id\":0,\"end_id\":3}\n");
      require(before != witness_hashes(f.root),
              "witness mutation was invisible");
    }
    {
      Fixture f;
      save(f.root / "result.json", {{"passed", false}});
      rejects([&] { save(f.root / "result.json", {{"passed", true}}); });
      require(load(f.root / "result.json")["passed"] == false,
              "exclusive publication replaced evidence");
      f.write("writer-0.jsonl",
              "{\"kind\":\"ok\",\"ended_ns\":1}\n{\"kind\":\"ok\",");
      Acknowledgements cursor(f.root);
      require(cursor.poll()["ended_ns"] == 1, "partial journal was consumed");
      {
        std::ofstream stream(f.root / "writer-0.jsonl", std::ios::app);
        stream << "\"ended_ns\":2}\n";
      }
      require(cursor.poll()["ended_ns"] == 2,
              "completed journal record was skipped");
      require(cursor.poll()["ended_ns"] == 2,
              "cursor replay changed watermark");
      f.write("writer-0.jsonl", "");
      rejects([&] { cursor.poll(); });
      f.write("writer-0.jsonl",
              "{\"kind\":\"ok\",\"started_ns\":10,\"elapsed_ns\":1000000}\n{"
              "\"kind\":\"fail\",\"started_ns\":30,\"elapsed_ns\":2000000}\n");
      f.write("reader.jsonl", "");
      f.write("phases.jsonl", "{\"name\":\"first\",\"monotonic_ns\":1}\n{"
                              "\"name\":\"second\",\"monotonic_ns\":20}\n");
      auto result = summaries(f.root, 40);
      require(result["first"]["operations"]["writer"]["ok"]["p50_ms"] == 1.0,
              "phase median scope wrong");
      require(result["second"]["operations"]["writer"]["fail"]["count"] == 1,
              "phase error scope wrong");
      require(result["first"]["operations"]["reader"]["ok"]["p99_ms"].is_null(),
              "missing metric became zero");
    }
    {
      Fixture f;
      const auto archive = f.root / "archive";
      fs::create_directory(archive);
      const std::string header =
          "event_id,customer_id,amount_cents,batch_start,batch_end\r\n";
      auto ack = [](int first, int end) {
        return json{{"first_id", first}, {"end_id", end}}.dump() + "\n";
      };
      auto bodies = [](int first, int end) {
        std::string rows;
        for (auto id = first; id < end; ++id)
          rows += std::to_string(id) + "," + std::to_string(id % 2) + "," +
                  std::to_string(id + 1) + "," + std::to_string(first) + "," +
                  std::to_string(end) + "\r\n";
        return rows;
      };
      const auto disk_rows = bodies(0, 40), seed = bodies(0, 20),
                 live_rows = bodies(20, 30),
                 tail = bodies(30, 32) + bodies(34, 36),
                 promoted = bodies(40, 60);
      f.write("disk-0.jsonl", ack(0, 40));
      f.write("seed-0.jsonl", ack(0, 20));
      f.write("live-0.jsonl", ack(20, 30));
      f.write("fault-0.jsonl", ack(30, 32) + ack(34, 36));
      f.write("promoted-0.jsonl", ack(40, 60));
      f.write("replica-test.json",
              R"({"configured_rows":40,"batch_rows":2,"promoted":{"missing_by_phase":{"fault":4}}})");
      f.write("archive/legacy.csv", header + disk_rows);
      f.write("archive/source.csv", header + seed + live_rows + tail);
      f.write("archive/destination.csv", header + seed + live_rows + promoted);
      const auto disk =
          reconcile_legacy(archive / "legacy.csv", f.root,
                           {{"customers", 2}, {"labels", {"disk"}}});
      const auto source =
          reconcile_legacy(archive / "source.csv", f.root,
                           {{"customers", 2},
                            {"labels", {"seed", "live", "fault"}},
                            {"error_labels", {"fault"}}});
      const auto destination =
          reconcile_legacy(archive / "destination.csv", f.root,
                           {{"customers", 2},
                            {"labels", {"seed", "live", "fault", "promoted"}},
                            {"missing_labels", {"fault"}}});
      json data{{"passed", true},
                {"history_sha256", witness_hashes(f.root)},
                {"parameters", {{"customers", 2}, {"rows", 40}}},
                {"csv_files",
                 {{"legacy-disk", "legacy.csv"},
                  {"fenced-primary-source", "source.csv"},
                  {"promoted-standby", "destination.csv"}}},
                {"historical_cases",
                 json::array({{{"case", "legacy-disk"}, {"proof", disk}}})},
                {"fenced_primary_source", source},
                {"promoted_standby", destination}};
      f.write("archive/result.json", data.dump());
      require(replay_archive(archive)["passed"] == true,
              "complete archive replay failed");
      const auto original = data;
      data["historical_cases"] = json::array();
      data["csv_files"].erase("legacy-disk");
      f.write("archive/result.json", data.dump());
      fs::remove(archive / "legacy.csv");
      rejects([&] { replay_archive(archive); });
      f.write("archive/legacy.csv", header + disk_rows);
      data = original;
      data["historical_cases"].push_back(
          {{"case", "unexpected"}, {"proof", disk}});
      data["csv_files"]["unexpected"] = "legacy.csv";
      f.write("archive/result.json", data.dump());
      rejects([&] { replay_archive(archive); });
      data = original;
      data["historical_cases"].push_back(data["historical_cases"][0]);
      f.write("archive/result.json", data.dump());
      rejects([&] { replay_archive(archive); });
      data = original;
      const std::string uuid = "0123456789abcdef0123456789abcdef";
      const auto live = f.root / "live" / uuid;
      fs::create_directories(live);
      for (const auto &name : {"writer-0.jsonl", "reader.jsonl"})
        fs::copy_file(f.root / name, live / name);
      auto config = f.config;
      config["table"] = "live_" + uuid;
      f.write("live/" + uuid + "/config.json", config.dump());
      f.write("live/" + uuid + "/generation.json",
              "{\"dataset_guid\":\"fixture-guid\"}");
      fs::copy_file(f.root / "rows.csv", archive / "live.csv");
      data["history_sha256"] = witness_hashes(f.root);
      data["historical_cases"].push_back(
          {{"case", uuid}, {"proof", f.proof()}});
      data["csv_files"][uuid] = "live.csv";
      f.write("archive/result.json", data.dump());
      require(replay_archive(archive)["passed"] == true,
              "complete independent UUID roster rejected");
      const auto complete = data;
      data["historical_cases"].erase(1);
      data["csv_files"].erase(uuid);
      fs::remove(archive / "live.csv");
      f.write("archive/result.json", data.dump());
      rejects([&] { replay_archive(archive); });
      fs::copy_file(f.root / "rows.csv", archive / "live.csv");
      data = complete;
      data["csv_files"]["legacy-disk"] = "../rows.csv";
      f.write("archive/result.json", data.dump());
      rejects([&] { replay_archive(archive); });
      data["csv_files"]["legacy-disk"] = "legacy.csv";
      data["history_sha256"]["seed-0.jsonl"] = "changed";
      f.write("archive/result.json", data.dump());
      rejects([&] { replay_archive(archive); });

      // A valid disk generation must not mask missing replica generations.
      for (const auto *name : {"seed", "live", "fault", "promoted"})
        fs::remove(f.root / (std::string(name) + "-0.jsonl"));
      for (const auto *name : {"source", "destination"})
        f.write(std::string("archive/") + name + ".csv", header);
      data = complete;
      data["history_sha256"] = witness_hashes(f.root);
      data["fenced_primary_source"] = reconcile_legacy(
          archive / "source.csv", f.root,
          {{"customers", 2}, {"labels", {"seed", "live", "fault"}}});
      data["promoted_standby"] = reconcile_legacy(
          archive / "destination.csv", f.root,
          {{"customers", 2}, {"labels", {"seed", "live", "fault", "promoted"}}});
      f.write("archive/result.json", data.dump());
      rejects([&] { replay_archive(archive); });
    }
    constexpr std::int64_t arc = 256 * 1024 * 1024;
    require(verify_arc("other 1 2\nc_max 4 268435456\n", arc, arc) == arc,
            "ARC readback failed");
    rejects([&] { verify_arc("c_max 4 760590336\n", arc, arc); });
    rejects([&] { verify_arc("c_max 4 268435456\n", 0, arc); });
    rejects([&] { verify_arc("", arc, arc); });
    std::cout << "history oracle controls passed\n";
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
