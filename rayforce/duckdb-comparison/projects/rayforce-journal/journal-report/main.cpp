#include "report.hpp"
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (journal_report::source_sha256() != JOURNAL_SOURCE_SHA256)
      throw std::runtime_error("compiled journal objects differ");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << JOURNAL_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    if (argc != 3)
      throw std::runtime_error("usage: journal-report ROOT CASE");
    auto result = journal_report::reduce(argv[1], argv[2]);
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "journal-report: " << e.what() << '\n';
    return 2;
  }
}
