#include "archive.hpp"
#include "source_receipt.hpp"
#include <cerrno>
#include <cstdlib>
#include <fstream>
#include <iostream>
#include <iterator>
#include <nlohmann/json.hpp>
#include <spawn.h>
#include <string_view>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
namespace fs = std::filesystem;
constexpr std::string_view baseline_csv =
    "event_id,body,optional\r\n1,\"a,b\",\r\n2,\"say "
    "\"\"hi\"\"\",\"\"\r\n3,\"line\nbreak\",é\r\n4,plain,last\r\n";

void require(bool ok, const std::string &message) {
  if (!ok)
    throw std::runtime_error(message);
}
template <class F> void rejects(F action) {
  bool failed = false;
  try {
    action();
  } catch (const std::exception &) {
    failed = true;
  }
  require(failed, "Expected rejection");
}
std::string read(const fs::path &file) {
  std::ifstream stream(file, std::ios::binary);
  return {std::istreambuf_iterator<char>(stream), {}};
}

void verify_outstanding_wal(const fs::path &binary, const fs::path &database,
                            const fs::path &output) {
  auto program = binary.string();
  auto path = database.string();
  char mode[] = "--unclean-write";
  char *arguments[] = {program.data(), mode, path.data(), nullptr};
  char *environment[] = {nullptr};
  pid_t writer{};
  require(::posix_spawn(&writer, program.c_str(), nullptr, nullptr, arguments,
                        environment) == 0,
          "Could not start the owned WAL fixture writer");
  int status{};
  pid_t finished;
  do {
    finished = ::waitpid(writer, &status, 0);
  } while (finished < 0 && errno == EINTR);
  require(finished == writer && WIFEXITED(status) && WEXITSTATUS(status) == 0,
          "Fixture writer did not commit");
  const auto wal = database.string() + ".wal";
  require(fs::is_regular_file(wal) && fs::file_size(wal) > 0,
          "Writer exit did not leave an outstanding WAL");
  {
    archive_guest::Database recovery(database, false);
    recovery.execute("CHECKPOINT");
  }
  require(!fs::exists(wal) || fs::file_size(wal) == 0,
          "Checkpoint did not consume the WAL");
  archive_guest::create_output(output);
  const auto spill = output / ".spill";
  archive_guest::Database readonly(database, true, spill);
  readonly.execute("SELECT CASE WHEN current_setting('temp_directory') = '" +
                   spill.string() +
                   "' THEN true ELSE error('wrong spill path') END");
  readonly.export_table("events", output);
  require(read(output / "events.csv") ==
              std::string(baseline_csv) + "5,committed,wal\r\n",
          "Snapshot or committed WAL data changed during recovery and export");
}

void verify_readonly_spill(const fs::path &root, const fs::path &source) {
  const auto clone = root / "readonly-clone";
  fs::create_directory(clone);
  const auto database = clone / "events.duckdb";
  fs::copy_file(source, database);
  {
    archive_guest::Database writer(database, false);
    writer.execute(
        "CREATE OR REPLACE TABLE events AS SELECT 300000-i AS event_id,"
        "lpad(CAST(i AS VARCHAR),64,'x') AS body FROM range(300000) t(i)");
    writer.execute("CHECKPOINT");
  }
  fs::permissions(clone, fs::perms::owner_write, fs::perm_options::remove);

  const auto output = root / "spilled-export";
  archive_guest::create_output(output);
  const auto profile = output / "profile.json";
  {
    archive_guest::Database reader(database, true, output / ".spill");
    reader.execute("SET memory_limit='32MB'");
    reader.execute("SET debug_force_external=true");
    reader.execute("SET enable_profiling='json'");
    reader.execute("SET profiling_output='" + profile.string() + "'");
    reader.export_table("events", output);
  }
  std::ifstream profile_file(profile);
  const auto peak =
      nlohmann::json::parse(profile_file).at("system_peak_temp_dir_size");
  require(peak.is_number_unsigned() && peak.get<std::uint64_t>() > 0,
          "Read-only export did not spill to its private scratch");
  require(!fs::exists(database.string() + ".tmp"),
          "Spill directory appeared beside the clone");
  std::ifstream body(output / "events.csv", std::ios::binary);
  std::string line;
  require(std::getline(body, line) && line == "event_id,body\r",
          "Spill export header differs");
  for (int id = 1; id <= 300000; ++id) {
    const auto key = std::to_string(300000 - id);
    const auto expected = std::to_string(id) + ',' +
                          std::string(64 - key.size(), 'x') + key + '\r';
    if (!std::getline(body, line) || line != expected)
      throw std::runtime_error("Spill export row " + std::to_string(id) +
                               " differs");
  }
  require(!std::getline(body, line) && body.eof(), "Unexpected export tail");
  fs::permissions(clone, fs::perms::owner_write, fs::perm_options::add);
}

int main(int argc, char **argv) {
  if (argc == 2 && std::string_view(argv[1]) == "--source-receipt") {
    const auto compiled_receipt = archive_guest::compiled_source_receipt();
    if (compiled_receipt != archive_guest::source_sha256_json) {
      std::cerr << "Archive test and library build inputs differ\n";
      return 1;
    }
    const auto receipt = nlohmann::json::parse(compiled_receipt);
    require(receipt.is_object() && receipt.size() == 4,
            "Unexpected source roster");
    for (const auto *name :
         {"guest-archive/CMakeLists.txt", "guest-archive/archive.cpp",
          "guest-archive/archive.hpp", "guest-archive/main.cpp"}) {
      const auto digest = receipt.at(name).get<std::string>();
      require(digest.size() == 64 &&
                  digest.find_first_not_of("0123456789abcdef") ==
                      std::string::npos,
              "Invalid compiled source digest");
    }
    std::cout << receipt.dump() << '\n';
    std::cout.flush();
    return std::cout ? 0 : 1;
  }
  fs::path root;
  try {
    if (argc == 3 && std::string_view(argv[1]) == "--unclean-write") {
      const fs::path database(argv[2]);
      require(database.filename() == "events.duckdb" &&
                  database.parent_path().filename().string().starts_with(
                      "ducklab-archive-test-"),
              "Expected the owned scratch database");
      archive_guest::Database writer(database, false);
      writer.execute("INSERT INTO events VALUES(5,'committed','wal')");
      std::_Exit(0);
    }
#ifdef __linux__
    char linux_pattern[] = "/tmp/ducklab-archive-test-XXXXXX";
    char *created = ::mkdtemp(linux_pattern);
#else
    char pattern[] = "/private/tmp/ducklab-archive-test-XXXXXX";
    char *created = ::mkdtemp(pattern);
#endif
    require(created != nullptr, "Cannot reserve test directory");
    root = created;
    const auto database = root / "events.duckdb";
    duckdb_database native{};
    duckdb_connection connection{};
    require(duckdb_open(database.c_str(), &native) == DuckDBSuccess,
            "Create test DB");
    require(duckdb_connect(native, &connection) == DuckDBSuccess,
            "Connect test DB");
    duckdb_result result{};
    const auto state = duckdb_query(
        connection,
        "CREATE TABLE events(event_id BIGINT, body VARCHAR, optional VARCHAR);"
        "INSERT INTO events VALUES "
        "(3,'line\nbreak','é'),(1,'a,b',NULL),(2,'say "
        "\"hi\"',''),(4,'plain','last');",
        &result);
    const std::string error = duckdb_result_error(&result)
                                  ? duckdb_result_error(&result)
                                  : "Create fixture failed";
    duckdb_destroy_result(&result);
    duckdb_disconnect(&connection);
    duckdb_close(&native);
    require(state == DuckDBSuccess, error);
    {
      archive_guest::Database recovery(database, false);
      recovery.execute("CHECKPOINT");
      require(recovery.tables() == std::vector<std::string>{"events"},
              "Tables differ");
    }
    const auto output = root / "export's";
    archive_guest::create_output(output);
    rejects([&] { archive_guest::create_output(output); });
    const auto before = read(database);
    {
      archive_guest::Database readonly(database, true);
      rejects([&] {
        readonly.execute("INSERT INTO events VALUES(5,'bad','bad')");
      });
      rejects(
          [&] { readonly.export_table("events; DROP TABLE events", output); });
      readonly.export_table("events", output);
      require(read(output / "events.csv") == baseline_csv,
              "Legacy CRLF CSV bytes differ");
      rejects([&] { readonly.export_table("events", output); });
      require(read(output / "events.csv") == baseline_csv,
              "Existing CSV overwritten");
      struct stat mode{};
      require(::stat((output / "events.csv").c_str(), &mode) == 0 &&
                  (mode.st_mode & 0777) == 0600,
              "Export lost private file mode");
      const auto partial = root / "partial";
      archive_guest::create_output(partial);
      std::ofstream(partial / "events.csv.partial") << "prior failed bytes";
      rejects([&] { readonly.export_table("events", partial); });
      require(read(partial / "events.csv.partial") == "prior failed bytes",
              "Failed evidence overwritten");
      const auto linked = root / "linked";
      archive_guest::create_output(linked);
      fs::create_symlink(output / "events.csv", linked / "events.csv");
      rejects([&] { readonly.export_table("events", linked); });
      const auto failed = root / "failed";
      archive_guest::create_output(failed);
      rejects([&] {
        readonly.export_table("live_00000000000000000000000000000000", failed);
      });
      require(fs::is_regular_file(
                  failed / "live_00000000000000000000000000000000.csv.partial"),
              "Missing failed staging evidence");
    }
    require(read(database) == before,
            "Read-only export changed database bytes");
    rejects([&] { archive_guest::validate_paths(database, output); });
    rejects([&] {
      archive_guest::Database missing(root / "missing.duckdb", false);
    });
    require(!fs::exists(root / "missing.duckdb"), "Missing database created");
    const auto link = root / "link";
    fs::create_directory_symlink(output, link);
    rejects([&] { archive_guest::create_output(link / "child"); });
    require(!fs::exists(output / "child"), "Linked parent was followed");
    verify_outstanding_wal(fs::canonical(argv[0]), database,
                           root / "recovered");
    verify_readonly_spill(root, database);
    fs::remove_all(root);
    std::cout << "Exact native CSV, outstanding WAL, read-only spilling, "
                 "ownership and failed-evidence controls passed\n";
  } catch (const std::exception &error) {
    std::cerr << error.what() << "; evidence: " << root << '\n';
    return 1;
  }
}
