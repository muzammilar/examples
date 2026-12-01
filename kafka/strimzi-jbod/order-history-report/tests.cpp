#include "report.hpp"
#include <fstream>
#include <iostream>
#include <stdexcept>
#include <unistd.h>
#include <zlib.h>
using nlohmann::json;
namespace fs = std::filesystem;
void expect(bool b) {
  if (!b)
    throw std::runtime_error("control failed");
}
struct Fixture {
  fs::path root;
  json plan{{"minimum_messages", 2}, {"run_id", "run"}, {"mirrored", false}};
  json phases = json::array({{{"phase", "baseline"}, {"time", 1}},
                             {{"phase", "fault"}, {"time", 3}},
                             {{"phase", "complete"}, {"time", 9}}});
  json intent{{"stage", "intent"},
              {"time", 2},
              {"seq", 0},
              {"id", "run-order-0"},
              {"sha256", std::string(64, 'a')},
              {"created_ms", 2000}};
  json ack = intent, message = intent;
  Fixture() {
    auto pattern =
        (fs::temp_directory_path() / "kafka-order-history-XXXXXX").string();
    auto name = mkdtemp(pattern.data());
    if (!name)
      throw std::runtime_error("mkdtemp failed");
    root = name;
    ack.update({{"stage", "ack"},
                {"time", 3},
                {"seconds", .1},
                {"partition", 0},
                {"offset", 0}});
    message.update({{"stage", "message"},
                    {"time", 4},
                    {"seconds", .01},
                    {"partition", 0},
                    {"offset", 0}});
  }
  ~Fixture() {
    std::error_code error;
    fs::remove_all(root, error);
  }
  void write(const std::string &name, const json &rows) {
    auto file = gzopen((root / (name + ".jsonl.gz")).c_str(), "wb");
    if (!file)
      throw std::runtime_error("gzip open failed");
    for (const auto &row : rows) {
      auto text = row.dump() + "\n";
      expect(gzwrite(file, text.data(), text.size()) ==
             static_cast<int>(text.size()));
    }
    expect(gzclose(file) == Z_OK);
  }
  void raw(const std::string &name, const std::string &contents) {
    auto file = gzopen((root / (name + ".jsonl.gz")).c_str(), "wb");
    if (!file)
      throw std::runtime_error("gzip open failed");
    expect(gzwrite(file, contents.data(), contents.size()) ==
           static_cast<int>(contents.size()));
    expect(gzclose(file) == Z_OK);
  }
  void normal() {
    write("producer", json::array({intent, ack}));
    write("reader", json::array({message}));
  }
  json run(bool replication = false, bool wire_bytes = false) {
    return orders::reconcile(root, plan, phases, replication, wire_bytes);
  }
  void reject(bool replication = false) {
    try {
      run(replication);
    } catch (const std::exception &) {
      return;
    }
    throw std::runtime_error("accepted invalid evidence");
  }
};
int main() {
  try {
    for (const std::string journal : {"producer", "reader"}) {
      Fixture framing;
      framing.message["duplicate"] = false;
      framing.message["wire_bytes"] = 123;
      framing.normal();
      const auto expected = framing.run(true, true);
      const auto final =
          journal == "producer" ? framing.ack.dump() : framing.message.dump();
      const auto prefix =
          journal == "producer" ? framing.intent.dump() + "\n" : "";
      framing.raw(journal, prefix + final);
      expect(framing.run(true, true) ==
             expected); // A valid final JSON record need not end in LF.
      for (const std::string ending : {"", "\n"}) {
        framing.raw(journal,
                    prefix + final + std::string("\0hidden", 7) + ending);
        for (const auto mode : {std::pair{false, false}, std::pair{true, false},
                                std::pair{true, true}}) {
          bool rejected = false;
          try {
            framing.run(mode.first, mode.second);
          } catch (const std::exception &) {
            rejected = true;
          }
          expect(rejected);
        }
      }
    }
    {
      Fixture wire;
      wire.message["duplicate"] = false;
      wire.message["wire_bytes"] = 123;
      wire.normal();
      expect(!wire.run().contains("wire_bytes"));
      expect(!wire.run(true).contains("wire_bytes"));
      expect(wire.run(true, true)["wire_bytes"] == 123);
      auto duplicate = wire.message;
      duplicate["duplicate"] = true;
      duplicate.erase("wire_bytes");
      wire.write("reader", json::array({wire.message, duplicate}));
      expect(wire.run(true, true)["wire_bytes"] == 123);
      // The witness flag, not the reducer's logical deduplication, controls
      // bytes.
      wire.write("reader", json::array({wire.message, wire.message}));
      expect(wire.run(true, true)["wire_bytes"] == 246);
      wire.message["duplicate"] = true;
      wire.normal();
      expect(wire.run(true, true)["wire_bytes"] == 0);
      for (const auto &bad : json::array({-1, true, "123", 1.5})) {
        wire.message["duplicate"] = false;
        wire.message["wire_bytes"] = bad;
        wire.normal();
        bool refused = false;
        try {
          wire.run(true, true);
        } catch (const std::exception &) {
          refused = true;
        }
        expect(refused);
      }
      wire.message["wire_bytes"] = UINT64_MAX;
      wire.write("reader", json::array({wire.message, wire.message}));
      bool refused = false;
      try {
        wire.run(true, true);
      } catch (const std::exception &) {
        refused = true;
      }
      expect(refused);
    }
    Fixture f;
    f.normal();
    auto result = f.run();
    expect(result["acknowledged"] == 1 && result["acknowledged_loss"] == 0);
    expect(result["phases"]["fault"]["write_ack"]["p99_ms"] == 100.0);
    expect(result["first_success_after_fault"]["1"]["write_ack"]
                 ["seconds_after_marker"] == 0.0);
    f.write("reader", json::array({f.message, f.message}));
    expect(f.run()["duplicate_live_deliveries"] == 1);
    auto changed = f.message;
    changed["offset"] = 17;
    f.write("reader", json::array({changed}));
    f.reject();
    f.plan["mirrored"] = true;
    expect(f.run(true)["live_observed_acknowledged"] == 1);
    auto again = changed;
    again["offset"] = 18;
    f.write("reader", json::array({changed, again}));
    f.reject(true);
    f.plan["mirrored"] = false;
    f.write("reader", json::array());
    f.reject();
    auto ack = f.ack;
    ack.update({{"offset", nullptr},
                {"offset_known", false},
                {"persistence_status", 2}});
    f.write("producer", json::array({f.intent, ack}));
    f.write("reader", json::array({f.message}));
    expect(f.run()["acknowledged_without_native_offset"] == 1);
    ack["persistence_status"] = 1;
    f.write("producer", json::array({f.intent, ack}));
    f.reject();
    ack = f.ack;
    ack["stage"] = "ambiguous";
    f.write("producer", json::array({f.intent, ack}));
    expect(f.run()["live_visible_nonack"] == 1 && f.run()["acknowledged"] == 0);
    f.write("producer", json::array({f.intent}));
    expect(f.run()["ambiguous"] == 1);
    ack["stage"] = "rejected";
    f.write("producer", json::array({f.intent, ack}));
    f.reject();
    f.normal();
    fs::resize_file(f.root / "producer.jsonl.gz",
                    fs::file_size(f.root / "producer.jsonl.gz") - 5);
    f.reject();
    f.normal();
    {
      std::ofstream out(f.root / "producer.jsonl.gz",
                        std::ios::app | std::ios::binary);
      out << "garbage";
    }
    f.reject();
    f.normal();
    f.write("reader", json::array({f.message}));
    {
      std::ofstream out(f.root / "reader.jsonl.gz",
                        std::ios::app | std::ios::binary);
      out.put(0);
      out.put(0);
    }
    expect(f.run()["acknowledged"] == 1);
    f.normal();
    const auto extra = f.root / "extra.gz";
    {
      auto file = gzopen(extra.c_str(), "wb");
      expect(file != nullptr);
      const auto text = f.message.dump() + "\n";
      expect(gzwrite(file, text.data(), text.size()) ==
             static_cast<int>(text.size()));
      expect(gzclose(file) == Z_OK);
      std::ifstream input(extra, std::ios::binary);
      std::ofstream output(f.root / "reader.jsonl.gz",
                           std::ios::binary | std::ios::app);
      output << input.rdbuf();
    }
    expect(f.run()["duplicate_live_deliveries"] == 1);
    f.write("producer", json::array());
    f.write("reader", json::array());
    {
      std::ofstream empty(f.root / "producer.jsonl.gz", std::ios::trunc);
    }
    expect(f.run()["intended"] == 0);
    f.normal();
    auto slow = f.message;
    slow["seconds"] = -1;
    f.write("reader", json::array({slow}));
    f.reject();
    f.normal();
    f.normal();
    auto invalid_ack = f.ack;
    invalid_ack["partition"] = 128;
    f.write("producer", json::array({f.intent, invalid_ack}));
    f.reject();
    f.normal();
    auto invalid_message = f.message;
    invalid_message["partition"] = 128;
    f.write("reader", json::array({invalid_message}));
    f.reject();
    f.normal();
    f.write("producer", json::array({f.intent, f.intent, f.ack}));
    f.reject();
    std::cout << "order history controls passed\n";
    return 0;
  } catch (const std::exception &e) {
    std::cerr << e.what() << '\n';
    return 1;
  }
}
