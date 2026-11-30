#include "archive.hpp"
#include <cerrno>
#include <cstdlib>
#include <fstream>
#include <iostream>
#include <iterator>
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
  archive_guest::Database readonly(database, true);
  readonly.export_table("events", output);
  require(read(output / "events.csv") ==
              std::string(baseline_csv) + "5,committed,wal\r\n",
          "Snapshot or committed WAL data changed during recovery and export");
}

int main(int argc, char **argv) {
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
    fs::remove_all(root);
    std::cout << "Exact native CSV, outstanding WAL, readonly, ownership and "
                 "failed-evidence controls passed\n";
  } catch (const std::exception &error) {
    std::cerr << error.what() << "; evidence: " << root << '\n';
    return 1;
  }
}
