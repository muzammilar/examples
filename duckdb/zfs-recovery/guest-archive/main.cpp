#include "archive.hpp"
#include "source_receipt.hpp"
#include <algorithm>
#include <chrono>
#include <fstream>
#include <iostream>
#include <iterator>
#include <nlohmann/json.hpp>
#include <regex>
#include <set>
#include <sys/resource.h>
int main(int argc, char **argv) {
  try {
    const auto compiled_receipt = archive_guest::compiled_source_receipt();
    if (compiled_receipt != archive_guest::source_sha256_json)
      throw std::runtime_error(
          "Archive executable and library build inputs differ");
    if (argc < 4)
      throw std::runtime_error(
          "Usage: ducklab-archive recover|export DATABASE OUTPUT [TABLE...]");
    const std::string mode = argv[1];
    if (mode != "recover" && mode != "export")
      throw std::runtime_error("Unknown mode");
    if (mode == "recover" && argc != 4)
      throw std::runtime_error("Recover takes no tables");
    const std::filesystem::path database = argv[2], output = argv[3];
    archive_guest::validate_paths(database, output);
    std::vector<std::string> requested(argv + 4, argv + argc);
    const std::set<std::string> unique(requested.begin(), requested.end());
    if (unique.size() != requested.size())
      throw std::runtime_error("Duplicate export table");
    for (const auto &table : requested)
      if (!std::regex_match(table, std::regex("events|live_[0-9a-f]{32}")))
        throw std::runtime_error("Unexpected example-owned table");
    const auto started = std::chrono::steady_clock::now();
    const auto exporting = mode == "export";
    if (exporting)
      archive_guest::create_output(output);
    std::vector<std::string> tables;
    {
      archive_guest::Database connection(database, exporting,
                                         exporting ? output / ".spill"
                                                   : std::filesystem::path{});
      tables = connection.tables();
      if (mode == "recover")
        connection.execute("CHECKPOINT");
      else {
        for (const auto &table : requested)
          if (std::find(tables.begin(), tables.end(), table) == tables.end())
            throw std::runtime_error("Missing requested table");
        if (requested.empty() && !tables.empty())
          throw std::runtime_error("Empty export requires an empty inventory");
        for (const auto &table : requested)
          connection.export_table(table, output);
      }
    }
    struct rusage usage{};
    if (::getrusage(RUSAGE_SELF, &usage) != 0)
      throw std::runtime_error("Cannot read process usage");
    const auto seconds = [](timeval time) {
      return static_cast<double>(time.tv_sec) +
             static_cast<double>(time.tv_usec) / 1e6;
    };
    nlohmann::json observation{
        {"mode", mode},
        {"source_sha256", nlohmann::json::parse(compiled_receipt)},
        {"duckdb_version", std::string(duckdb_library_version()).substr(1)},
        {"tables", tables},
        {"wall_ns", std::chrono::duration_cast<std::chrono::nanoseconds>(
                        std::chrono::steady_clock::now() - started)
                        .count()},
        {"user_cpu_seconds", seconds(usage.ru_utime)},
        {"system_cpu_seconds", seconds(usage.ru_stime)},
        {"peak_rss_bytes", usage.ru_maxrss *
#ifdef __APPLE__
                               1L
#else
                               1024L
#endif
        },
        {"scope", "Staged native guest clone helper; no default caller or "
                  "legacy source receipt parity claimed. Process usage is "
                  "guest-local when run in a guest, not host physical IO."}};
#ifdef __linux__
    std::ifstream io("/proc/self/io");
    if (!io.is_open())
      throw std::runtime_error("Cannot read native process IO");
    observation["native_process_io"] =
        std::string(std::istreambuf_iterator<char>(io), {});
#else
    observation["native_process_io"] = nullptr;
#endif
    std::cout << observation.dump() << '\n';
    std::cout.flush();
    if (!std::cout)
      throw std::runtime_error("Cannot publish native observation");
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
