#include "archive.hpp"
#include "source_receipt.hpp"
#include <cerrno>
#include <cstring>
#include <fcntl.h>
#include <memory>
#include <regex>
#include <stdexcept>
#include <sys/stat.h>
#include <unistd.h>
namespace archive_guest {
namespace {
void require(bool ok, const std::string &message) {
  if (!ok)
    throw std::runtime_error(message);
}
void unlinked(const fs::path &path) {
  for (auto item = path; !item.empty(); item = item.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(item)),
            "Linked path: " + item.string());
    if (item == item.root_path())
      break;
  }
}
std::string quote(const fs::path &path) {
  std::string out = "'";
  for (char c : path.string()) {
    out += c;
    if (c == '\'')
      out += '\'';
  }
  return out + "'";
}
} // namespace

std::string_view compiled_source_receipt() { return source_sha256_json; }

void validate_paths(const fs::path &database, const fs::path &output) {
  std::smatch match;
  const auto name = database.string();
  require(std::regex_match(
              name, match,
              std::regex("/srv/ducklab/verify-([0-9a-f]{32})/events[.]duckdb")),
          "Expected an isolated verification clone");
  require(output == fs::path("/tmp/ducklab-export-" + match[1].str()),
          "Export must use the clone token");
  unlinked(database);
  unlinked(output);
  require(fs::is_regular_file(fs::symlink_status(database)),
          "Missing regular clone database");
}
void create_output(const fs::path &output) {
  unlinked(output);
  require(fs::is_directory(output.parent_path()), "Missing export parent");
  if (::mkdir(output.c_str(), 0700) != 0)
    throw std::runtime_error("Cannot reserve fresh export directory: " +
                             std::string(std::strerror(errno)));
}
Database::Database(const fs::path &path, bool readonly,
                   const fs::path &spill_directory) {
  require(std::string(duckdb_library_version()) == "v1.5.5",
          "Expected DuckDB v1.5.5");
  unlinked(path);
  require(fs::is_regular_file(fs::symlink_status(path)),
          "Missing regular database");
  duckdb_config config{};
  require(duckdb_create_config(&config) == DuckDBSuccess,
          "Cannot create DuckDB configuration");
  char *error = nullptr;
  auto state = duckdb_set_config(config, "access_mode",
                                 readonly ? "READ_ONLY" : "READ_WRITE");
  for (const auto &[key, value] :
       std::vector<std::pair<const char *, const char *>>{
           {"threads", "2"},
           {"memory_limit", "512MB"},
           {"autoinstall_known_extensions", "false"},
           {"autoload_known_extensions", "false"}}) {
    if (state == DuckDBSuccess)
      state = duckdb_set_config(config, key, value);
  }
  if (state == DuckDBSuccess && !spill_directory.empty()) {
    state =
        duckdb_set_config(config, "temp_directory", spill_directory.c_str());
    if (state == DuckDBSuccess)
      state = duckdb_set_config(config, "max_temp_directory_size", "1GB");
  }
  if (state == DuckDBSuccess)
    state = duckdb_open_ext(path.c_str(), &database_, config, &error);
  duckdb_destroy_config(&config);
  std::string message = error ? error : "Cannot configure/open DuckDB";
  duckdb_free(error);
  if (state != DuckDBSuccess) {
    duckdb_close(&database_);
    throw std::runtime_error(message);
  }
  if (duckdb_connect(database_, &connection_) != DuckDBSuccess) {
    duckdb_close(&database_);
    throw std::runtime_error("Cannot connect to clone");
  }
  try {
    execute("SET enable_progress_bar=false");
  } catch (...) {
    duckdb_disconnect(&connection_);
    duckdb_close(&database_);
    throw;
  }
}
Database::~Database() {
  duckdb_disconnect(&connection_);
  duckdb_close(&database_);
}
void Database::execute(const std::string &sql) {
  duckdb_result result{};
  const auto state = duckdb_query(connection_, sql.c_str(), &result);
  const auto error = duckdb_result_error(&result);
  const std::string message = error ? error : "DuckDB query failed";
  duckdb_destroy_result(&result);
  require(state == DuckDBSuccess, message);
}
std::vector<std::string> Database::tables() {
  struct Result {
    duckdb_result value{};
    ~Result() { duckdb_destroy_result(&value); }
  } result;
  const auto state = duckdb_query(
      connection_,
      "SELECT table_name FROM information_schema.tables WHERE "
      "table_schema='main' AND table_type='BASE TABLE' ORDER BY table_name",
      &result.value);
  if (state != DuckDBSuccess) {
    const char *error = duckdb_result_error(&result.value);
    throw std::runtime_error(error ? error : "Cannot enumerate clone tables");
  }
  std::vector<std::string> names;
  for (idx_t row = 0; row < duckdb_row_count(&result.value); ++row) {
    std::unique_ptr<char, decltype(&duckdb_free)> name(
        duckdb_value_varchar(&result.value, 0, row), duckdb_free);
    require(name != nullptr, "Missing clone table name");
    names.emplace_back(name.get());
  }
  return names;
}

void Database::export_table(const std::string &table, const fs::path &output) {
  require(std::regex_match(table, std::regex("events|live_[0-9a-f]{32}")),
          "Unexpected example-owned table");
  unlinked(output);
  struct stat info{};
  require(::lstat(output.c_str(), &info) == 0 && S_ISDIR(info.st_mode) &&
              info.st_uid == ::geteuid() && (info.st_mode & 0777) == 0700,
          "Expected private owned export directory");
  const auto destination = output / (table + ".csv");
  const auto staging = output / (table + ".csv.partial");
  require(!fs::exists(fs::symlink_status(destination)),
          "Export already exists");
  const int fd =
      ::open(staging.c_str(), O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0600);
  require(fd >= 0, "Export staging already exists or cannot be created");
  ::close(fd);
  // COPY writes only our exclusively reserved file. Failed bytes stay as
  // evidence.
  execute("COPY (SELECT * FROM " + table + " ORDER BY event_id) TO " +
          quote(staging) + " (FORMAT CSV, HEADER TRUE, NEW_LINE E'\\r\\n')");
  const int input = ::open(staging.c_str(), O_RDONLY | O_NOFOLLOW);
  require(input >= 0, "Cannot open exported bytes");
  // DuckDB may replace the reserved inode; enforce the final private mode
  // on its completed native output before publishing outside the staging name.
  const int restricted = ::fchmod(input, 0600);
  const int synced = ::fsync(input);
  ::close(input);
  require(restricted == 0, "Cannot restrict export mode");
  require(synced == 0, "Cannot sync export");
  require(::link(staging.c_str(), destination.c_str()) == 0,
          "Refuse export replacement");
  require(::unlink(staging.c_str()) == 0,
          "Cannot remove published staging link");
}
} // namespace archive_guest
