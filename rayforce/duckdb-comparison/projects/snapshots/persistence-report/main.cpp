#include "report.hpp"

#include <charconv>
#include <exception>
#include <iostream>
#include <stdexcept>

int main(int argc, char **argv) {
  try {
    if (snapshots::source_sha256() != SNAPSHOT_PUBLISHER_SHA256)
      throw std::runtime_error(
          "Snapshot publisher objects have different source identities");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << SNAPSHOT_PUBLISHER_SHA256 << '\n' << std::flush))
        throw std::runtime_error("Cannot write snapshot source receipt");
      return 0;
    }
    nlohmann::json report;
    if (argc == 5 && std::string_view(argv[1]) == "--encoded-headers") {
      std::uint64_t rows = 0;
      const std::string_view text(argv[4]);
      const auto parsed =
          std::from_chars(text.data(), text.data() + text.size(), rows);
      if (parsed.ec != std::errc{} || parsed.ptr != text.data() + text.size())
        throw std::runtime_error("Invalid encoded column header row count");
      report = snapshots::encoded_headers(argv[2], argv[3], rows);
    } else if (argc == 4) {
      report = snapshots::report(argv[1], {argv[2], argv[3]});
    } else {
      throw std::runtime_error(
          "Usage: snapshot-report LAB_ROOT RAY_RESULT DUCK_RESULT | "
          "--encoded-headers LAB_ROOT STORAGE ROWS");
    }
    std::cout << report.dump(2) << '\n' << std::flush;
    if (!std::cout)
      throw std::runtime_error("Cannot write snapshot JSON");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "snapshot-report: " << error.what() << '\n';
    return 1;
  }
}
