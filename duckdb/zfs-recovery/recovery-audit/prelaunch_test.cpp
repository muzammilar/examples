#include "prelaunch.hpp"
#include <chrono>
#include <fstream>
#include <functional>
#include <iostream>
#include <stdexcept>
#include <sys/stat.h>
#include <unistd.h>

namespace {
using namespace ducklab;
void require(bool condition, const std::string &message) {
  if (!condition)
    throw std::runtime_error(message);
}
void rejects(const std::function<void()> &operation,
             const std::string &reason) {
  try {
    operation();
  } catch (const std::exception &error) {
    require(std::string(error.what()).find(reason) != std::string::npos,
            "wrong refusal: " + std::string(error.what()));
    return;
  }
  throw std::runtime_error("unsafe prelaunch proof admitted");
}
struct Fixture {
  fs::path root;
  Fixture() {
    auto pattern =
        (fs::canonical(fs::temp_directory_path()) / "ducklab-prelaunch-XXXXXX")
            .string();
    const auto created = ::mkdtemp(pattern.data());
    require(created != nullptr, "cannot create isolated fixture");
    root = created;
  }
  ~Fixture() {
    // This unique test-owned tree has no shared/tracked source. Do not follow
    // replaced ancestry when disposing even a synthetic test fixture.
    try {
      for (auto parent = root;; parent = parent.parent_path()) {
        if (fs::is_symlink(fs::symlink_status(parent)))
          return;
        if (parent == parent.root_path())
          break;
      }
      if (fs::canonical(root) == root &&
          root.parent_path() == fs::canonical(fs::temp_directory_path()) &&
          root.filename().string().starts_with("ducklab-prelaunch-"))
        fs::remove_all(root);
    } catch (...) { /* A failed cleanup cannot make a failed check pass. */
    }
  }
  void write(const fs::path &relative, const std::string &body) {
    fs::create_directories((root / relative).parent_path());
    std::ofstream output(root / relative, std::ios::binary);
    require(bool(output.write(body.data(),
                              static_cast<std::streamsize>(body.size()))),
            "fixture write failed");
  }
};
json metadata(const std::string &output) {
  return {{"utc_ns", std::uint64_t(2)},
          {"returncode", 0},
          {"timed_out", false},
          {"node", "primary"},
          {"ssh_command", "expected owned command"},
          {"native_argv", nullptr},
          {"stdout_file", "native-ssh-control.stdout"},
          {"stderr_file", "native-ssh-control.stderr"},
          {"stdout_sha256", sha256(output)},
          {"stderr_sha256", sha256("")}};
}
std::string property_rows() {
  const std::string token(32, 'a');
  const std::string source = "ducklab/retained-data-1";
  const auto snapshot = source + "@verify-" + token;
  const auto clone = "ducklab/verify-" + token;
  std::string rows;
  for (const auto &[name, id] :
       std::vector<std::pair<std::string, std::string>>{
           {source, "11219379996613451719"}, {snapshot, "2"}, {clone, "3"}}) {
    rows += name + "\tguid\t" + id + "\n";
    rows += name + "\torigin\t" + (name == clone ? snapshot : "-") + "\n";
    rows += name + "\treadonly\t" + (name == clone ? "on" : "-") + "\n";
    rows += name + "\tmountpoint\t" +
            (name == clone ? "/srv/ducklab/verify-" + token : "-") + "\n";
    rows += name + "\tmounted\t" + (name == clone ? "yes" : "-") + "\n";
  }
  return rows;
}
void check_properties(const std::string &rows) {
  const std::string token(32, 'a');
  prelaunch_detail::properties(rows, "ducklab/retained-data-1",
                               "ducklab/retained-data-1@verify-" + token,
                               "ducklab/verify-" + token,
                               "11219379996613451719");
}
void replace(std::string &value, const std::string &from,
             const std::string &to) {
  const auto offset = value.find(from);
  require(offset != value.npos, "fixture mutation not applied");
  value.replace(offset, from.size(), to);
}
} // namespace

int main() {
  try {
    using namespace ducklab;
    {
      const auto inventory = std::string(
          "ducklab\t1\t0\t/srv/ducklab\tyes\n"
          "ducklab/data\t2\t0\t/srv/ducklab/data\tyes\n"
          "ducklab/retained-data-1\t3\t0\t/srv/ducklab/retained-data-1\tyes\n");
      const auto guids =
          json{{"ducklab/data", "2"}, {"ducklab/retained-data-1", "3"}};
      prelaunch_detail::source_inventory(guids, inventory,
                                         "ducklab/retained-data-1");
      rejects(
          [&] {
            prelaunch_detail::source_inventory(json{{"ducklab/data", "2"}},
                                               inventory);
          },
          "omits");
      auto relocated = inventory;
      replace(relocated, "/srv/ducklab/retained-data-1", "/outside/data");
      rejects([&] { prelaunch_detail::source_inventory(guids, relocated); },
              "outside");
      auto unmounted = inventory;
      replace(unmounted, "/srv/ducklab/retained-data-1\tyes",
              "/srv/ducklab/retained-data-1\tno");
      rejects(
          [&] {
            prelaunch_detail::source_inventory(guids, unmounted,
                                               "ducklab/retained-data-1");
          },
          "absence");
      rejects(
          [&] {
            prelaunch_detail::recovered_generation(
                inventory + "/srv/ducklab/retained-data-1/events.duckdb.wal\n",
                "ducklab/retained-data-1");
          },
          "original mounted base");
      prelaunch_detail::recovered_generation(
          inventory + "/srv/ducklab/retained-data-1/events.duckdb\n",
          "ducklab/retained-data-1");
      rejects(
          [&] {
            prelaunch_detail::source_inventory(
                guids,
                inventory + "/srv/ducklab/retained-data-1/events.duckdb\n",
                "ducklab/retained-data-1");
          },
          "absence");
    }
    {
      Fixture fixture;
      const std::string output = "{\"tables\":[\"events\"]}\n";
      auto receipt = metadata(output);
      fixture.write("started.json",
                    json({{"utc_ns", std::uint64_t(1)}}).dump());
      fixture.write("native-ssh-control.stdout", output);
      fixture.write("native-ssh-control.stderr", "");
      fixture.write("native-ssh-control.json", receipt.dump());
      const auto capture = [&] {
        return prelaunch_detail::capture(fixture.root, "native-ssh-control",
                                         "primary", "expected owned command",
                                         nullptr);
      };
      require(capture() == output, "raw response changed");
      for (const auto &[field, value] :
           std::vector<std::pair<std::string, json>>{
               {"returncode", 1},
               {"timed_out", true},
               {"node", "standby"},
               {"ssh_command", "another clone"},
               {"stdout_file", "../outside"},
               {"native_argv", json::array({"unbound-helper"})}}) {
        auto wrong = receipt;
        wrong[field] = value;
        fixture.write("native-ssh-control.json", wrong.dump());
        rejects([&] { capture(); }, "provenance");
      }
      fixture.write("native-ssh-control.json", receipt.dump());
      fixture.write("native-ssh-control.stdout", "truncated");
      rejects([&] { capture(); }, "truncated");
      fixture.write("native-ssh-control.stdout", output);
      fixture.write("native-ssh-control.stderr", "helper failure");
      rejects([&] { capture(); }, "truncated");
      fixture.write("native-ssh-control.stderr", "");
      fs::remove(fixture.root / "native-ssh-control.stdout");
      fs::create_symlink(fixture.root / "unavailable",
                         fixture.root / "native-ssh-control.stdout");
      rejects([&] { capture(); }, "linked");
    }
    {
      const auto good = property_rows();
      check_properties(good);
      for (const auto &[from, to] :
           std::vector<std::pair<std::string, std::string>>{
               {"11219379996613451719", "11219379996613451718"},
               {"\treadonly\ton", "\treadonly\toff"},
               {"\tmounted\tyes", "\tmounted\tno"},
               {"\tmountpoint\t/srv/ducklab/verify-",
                "\tmountpoint\t/srv/ducklab/other-"},
               {"\torigin\tducklab/retained-data-1@",
                "\torigin\tducklab/retained-data-2@"}}) {
        auto wrong = good;
        replace(wrong, from, to);
        rejects([&] { check_properties(wrong); }, "lineage");
      }
      rejects(
          [&] { check_properties(good + good.substr(0, good.find('\n') + 1)); },
          "repeated");
      rejects(
          [&] {
            check_properties(
                good.substr(0, good.rfind('\n', good.size() - 2) + 1));
          },
          "lineage");
    }
    {
      Fixture fixture;
      const fs::path orphan =
          "results/native-host-20261205/live/5bc4072aa5004e829174421711310cc5";
      const fs::path disposition =
          "results/native-host-20261205/prelaunch-dispositions/"
          "5bc4072aa5004e829174421711310cc5";
      fixture.write(
          disposition / "candidate.json",
          R"({"status":"failed-before-launch-candidate","passed":false})");
      require(!prelaunch_final_obligation(fixture.root, fixture.root / orphan),
              "a candidate became a selection/deletion obligation");
      const auto proposal = fs::path("results/native-host-20261205") /
                            ("prelaunch-management-" + std::string(32, 'b'));
      fixture.write(
          proposal / "final-review.json",
          json({{"status", "failed-before-launch"}, {"passed", true}}).dump());
      rejects(
          [&] {
            validate_prelaunch(fixture.root,
                               fixture.root / proposal / "final-review.json",
                               json::object());
          },
          "invalid or copied");
      const auto external = fixture.root / "unavailable-writer-target";
      const auto linked =
          fixture.root /
          "results/native-host-20261205/live/another/writer-0.jsonl";
      fs::create_directories(linked.parent_path());
      fs::create_symlink(external, linked);
      rejects(
          [&] {
            validate_prelaunch(fixture.root,
                               fixture.root / proposal / "final-review.json",
                               json::object());
          },
          "linked or special prelaunch witness");
      require(!fs::exists(external), "linked witness target was created");
    }
    {
      auto node = json{{"main_pid", "0"},
                       {"service", "inactive"},
                       {"processes",
                        {{"healthy_proc_listing", true},
                         {"helpers", json::array()},
                         {"servers", json::array()}}}};
      auto fences = json{{"passed", true},
                         {"nodes", {{"primary", node}, {"standby", node}}}};
      verify_prelaunch_fences(fences);
      fences["nodes"]["standby"]["main_pid"] = "17";
      rejects([&] { verify_prelaunch_fences(fences); }, "fencing");
    }
    {
      Fixture fixture;
      const auto now = static_cast<std::uint64_t>(
          std::chrono::duration_cast<std::chrono::nanoseconds>(
              std::chrono::system_clock::now().time_since_epoch())
              .count());
      const auto nonce = "duckdb-zfs-recovery-archive-" + std::string(32, 'd');
      const auto source = std::string(prelaunch_source_sha256());
      const auto binary = std::string(64, 'b');
      const auto collector = std::string(64, 'c');
      const auto lease = json{{"controller_pid", ::getppid()},
                              {"nonce", nonce},
                              {"source_sha256", collector},
                              {"audit_source_sha256", source},
                              {"audit_binary_sha256", binary}};
      fixture.write("results/host-archive-session.json", lease.dump());
      require(
          ::chmod((fixture.root / "results/host-archive-session.json").c_str(),
                  0600) == 0,
          "lease chmod failed");
      const auto node = json{{"main_pid", "0"},
                             {"service", "inactive"},
                             {"processes",
                              {{"healthy_proc_listing", true},
                               {"helpers", json::array()},
                               {"servers", json::array()}}}};
      const auto fences = json{
          {"passed", true}, {"nodes", {{"primary", node}, {"standby", node}}}};
      const auto receipt = json{{"tools_image", json::object()},
                                {"owner", fixture.root.string()},
                                {"endpoint", "unix:///owned.sock"},
                                {"daemon_id", "owned"},
                                {"volumes", {{"primary", 1}, {"standby", 2}}},
                                {"observed_utc_ns", now - 1000},
                                {"archive",
                                 {{"path", "results/archive"},
                                  {"result_sha256", std::string(64, 'a')}}}};
      const auto observed =
          json{{"tools_image", json::object()},
               {"owner", fixture.root.string()},
               {"endpoint", "unix:///owned.sock"},
               {"daemon_id", "owned"},
               {"volumes", receipt.at("volumes")},
               {"native_fences", fences},
               {"observed_utc_ns", now},
               {"collector_source_sha256", collector},
               {"management_session",
                {{"path", "results/host-archive-session.json"},
                 {"nonce", nonce},
                 {"pid", ::getppid()}}},
               {"archive_replay",
                {{"archive", "results/archive"},
                 {"result_sha256", std::string(64, 'a')},
                 {"source_sha256", source},
                 {"binary_sha256", binary},
                 {"start_utc_ns", now - 400},
                 {"end_utc_ns", now - 100},
                 {"reply",
                  {{"passed", true},
                   {"scope", "Offline replay only; no native fencing, fixture "
                             "registration or teardown authorization."},
                   {"source_sha256", source}}}}}};
      prelaunch_detail::current_runtime(fixture.root, receipt, observed);
      auto bad = observed;
      bad["observed_utc_ns"] = now - 61000000000ULL;
      rejects(
          [&] {
            prelaunch_detail::current_runtime(fixture.root, receipt, bad);
          },
          "stale or future");
      bad = observed;
      bad["observed_utc_ns"] = now + 10000000000ULL;
      rejects(
          [&] {
            prelaunch_detail::current_runtime(fixture.root, receipt, bad);
          },
          "stale or future");
      bad = observed;
      bad["management_session"]["pid"] = ::getpid();
      rejects(
          [&] {
            prelaunch_detail::current_runtime(fixture.root, receipt, bad);
          },
          "current parent");
      bad = observed;
      bad["management_session"]["nonce"] =
          "duckdb-zfs-recovery-archive-" + std::string(32, 'e');
      rejects(
          [&] {
            prelaunch_detail::current_runtime(fixture.root, receipt, bad);
          },
          "owned lease");
      bad = observed;
      bad["archive_replay"]["end_utc_ns"] = now + 1;
      rejects(
          [&] {
            prelaunch_detail::current_runtime(fixture.root, receipt, bad);
          },
          "must precede");
      bad = observed;
      bad["archive_replay"]["reply"]["passed"] = false;
      rejects(
          [&] {
            prelaunch_detail::current_runtime(fixture.root, receipt, bad);
          },
          "must precede");
      bad = observed;
      bad["archive_replay"]["binary_sha256"] = std::string(64, 'f');
      rejects(
          [&] {
            prelaunch_detail::current_runtime(fixture.root, receipt, bad);
          },
          "owned lease");
      require(
          ::chmod((fixture.root / "results/host-archive-session.json").c_str(),
                  0644) == 0,
          "lease chmod failed");
      rejects(
          [&] {
            prelaunch_detail::current_runtime(fixture.root, receipt, observed);
          },
          "private prelaunch");
      fs::create_directory(fixture.root / "physical");
      fs::create_directory_symlink(fixture.root / "physical",
                                   fixture.root / "linked-parent");
      rejects(
          [&] {
            prelaunch_final_obligation(fixture.root / "linked-parent/..",
                                       fixture.root / "results/other");
          },
          "before path traversal");
    }
    {
      auto value = json{{"format", 1},
                        {"database", "events"},
                        {"empty", true},
                        {"schemas", json::array()},
                        {"tables", json::array()},
                        {"views", json::array()},
                        {"sequences", json::array()},
                        {"functions", json::array()},
                        {"types", json::array()}};
      prelaunch_detail::catalogue(value, {});
      auto populated = value;
      populated["tables"] = json::array({json::array({"main", "events"})});
      populated["empty"] = false;
      prelaunch_detail::catalogue(populated, {"events"});
      for (const auto kind :
           {"schemas", "views", "sequences", "functions", "types"}) {
        auto wrong = value;
        wrong[kind] = {{"unexpected"}};
        rejects([&] { prelaunch_detail::catalogue(wrong, {}); }, "non-table");
      }
      auto wrong = value;
      wrong.erase("types");
      rejects([&] { prelaunch_detail::catalogue(wrong, {}); }, "unsupported");
      wrong = value;
      wrong["tables"] = json::array({json::array({"other", "events"})});
      rejects([&] { prelaunch_detail::catalogue(wrong, {"events"}); },
              "non-main");
      wrong = populated;
      wrong["tables"].push_back(json::array({"main", "events"}));
      rejects([&] { prelaunch_detail::catalogue(wrong, {"events"}); },
              "repeated");
      wrong = value;
      wrong["empty"] = false;
      rejects([&] { prelaunch_detail::catalogue(wrong, {}); }, "witnessed");
      rejects([&] { prelaunch_detail::catalogue(populated, {}); }, "witnessed");
    }
    {
      // Exercise the production byte-snapshot path with a nonempty returned
      // witness object. A JSON .items() proxy must not outlive that object.
      Fixture fixture;
      const fs::path base = "results/native-host-20261205";
      const auto original_case = base / "live/5bc4072aa5004e829174421711310cc5";
      const auto suite = base / "full-suite-354c5adbc46444fb8ad657c1f84ab74a";
      const auto candidate =
          base / "prelaunch-dispositions/5bc4072aa5004e829174421711310cc5/"
                 "candidate.json";
      const auto archive =
          base / ("archive-verification-" + std::string(32, 'f'));
      const auto receipt_path =
          base / ("prelaunch-management-" + std::string(32, 'e')) /
          "final-review.json";
      const auto source = base / "original-source";
      const auto witness = base / "disk-0.jsonl";
      const std::string first = "{\"first_id\":0,\"end_id\":100}\n";
      const std::string appended =
          first + "{\"first_id\":100,\"end_id\":200}\n";
      fixture.write(original_case / "config.json", "{}\n");
      fixture.write(suite / "failure.json", "{\"passed\":false}\n");
      fixture.write(base / "disk-test.json", "{}\n");
      fixture.write(candidate, "{\"passed\":false}\n");
      fixture.write(archive / "result.json", "{}\n");
      fixture.write(source / "example.rs", "original source\n");
      fixture.write(receipt_path, "{\"passed\":false}\n");
      fixture.write(witness, first);
      const json receipt = {
          {"registration_sha256", json::object()},
          {"native_capture_sha256", json::object()},
          {"original_source_sha256",
           {{"example.rs", sha256("original source\n")}}},
          {"source_archive", source.generic_string()},
          {"candidate", {{"path", candidate.generic_string()}}},
          {"archive", {{"path", archive.generic_string()}}}};
      // This deliberately calls only the already-admitted-byte helper, not a
      // validator: synthetic receipt contents cannot qualify a real fixture.
      const auto before = prelaunch_detail::selection_hashes(
          fixture.root, fixture.root / receipt_path, receipt);
      require(before.at(witness.generic_string()) == sha256(first),
              "production snapshot omitted returned witness bytes");
      require(before.at((original_case / "config.json").generic_string()) ==
                  sha256("{}\n"),
              "production snapshot omitted live configuration witness");
      fixture.write(witness, appended);
      const auto after = prelaunch_detail::selection_hashes(
          fixture.root, fixture.root / receipt_path, receipt);
      require(after.size() == before.size() && after != before &&
                  after.at(witness.generic_string()) == sha256(appended),
              "an appended ACK did not change the production byte snapshot");
    }
    std::cout << "prelaunch capture, lineage, non-authority and both-owner "
                 "fence controls passed\n";
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
