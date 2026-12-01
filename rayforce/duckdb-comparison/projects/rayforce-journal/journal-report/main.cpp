#include "report.hpp"
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (journal_report::source_sha256() != JOURNAL_SOURCE_SHA256 ||
        journal_report::fault_source_sha256() != JOURNAL_SOURCE_SHA256 ||
        journal_report::body_source_sha256() != JOURNAL_SOURCE_SHA256)
      throw std::runtime_error("compiled journal objects differ");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << JOURNAL_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    nlohmann::json result;
    if (argc == 3 && std::string_view(argv[1]) == "--fault-plan")
      result = journal_report::fault_plan(std::cin, argv[2]);
    else if (argc == 5 && std::string_view(argv[1]) == "--check-tail")
      result = journal_report::known_tail(argv[2], argv[3], argv[4]);
    else if (argc == 4 && std::string_view(argv[1]) == "--reconcile-bodies")
      result = journal_report::reconcile_bodies(argv[2], argv[3], std::cin);
    else if (argc == 3)
      result = journal_report::reduce(argv[1], argv[2]);
    else
      throw std::runtime_error("usage: journal-report ROOT CASE | --fault-plan "
                               "HISTORY | --check-tail FILE BYTES SHA256 | "
                               "--reconcile-bodies SEED EXPORT < EVENTS.json");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "journal-report: " << e.what() << '\n';
    return 2;
  }
}
