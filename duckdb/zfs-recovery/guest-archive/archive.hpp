#pragma once
#include <duckdb.h>
#include <filesystem>
#include <string>
#include <string_view>
#include <vector>
namespace archive_guest {
namespace fs = std::filesystem;
void validate_paths(const fs::path &database, const fs::path &output);
void create_output(const fs::path &output);
std::string_view compiled_source_receipt();
class Database {
  duckdb_database database_{};
  duckdb_connection connection_{};

public:
  Database(const fs::path &path, bool readonly,
           const fs::path &spill_directory = {});
  ~Database();
  Database(const Database &) = delete;
  Database &operator=(const Database &) = delete;
  void execute(const std::string &sql);
  std::vector<std::string> tables();
  void export_table(const std::string &table, const fs::path &output);
};
} // namespace archive_guest
