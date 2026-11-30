#include "report.hpp"
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (recovery_report::resource_source_sha256() != REPORT_SOURCE_SHA256 ||
        recovery_report::fault_source_sha256() != REPORT_SOURCE_SHA256 ||
        recovery_report::kernel_source_sha256() != REPORT_SOURCE_SHA256 ||
        recovery_report::history_source_sha256() != REPORT_SOURCE_SHA256 ||
        recovery_report::placement_source_sha256() != REPORT_SOURCE_SHA256)
      throw std::runtime_error(
          "compiled report objects have different source identities");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    nlohmann::json result;
    if (argc == 5 && std::string_view(argv[1]) == "history")
      result = recovery_report::history(argv[2], argv[3], argv[4]);
    else if (argc == 4 && std::string_view(argv[1]) == "resources")
      result = recovery_report::resources(argv[2], argv[3]);
    else if (argc == 4 && std::string_view(argv[1]) == "placement")
      result = recovery_report::placement(argv[2], argv[3]);
    else if (argc == 5 && std::string_view(argv[1]) == "blocked-publication")
      result = recovery_report::blocked_before_publication(argv[2], argv[3],
                                                           argv[4]);
    else if (argc == 6 && std::string_view(argv[1]) == "fault")
      result = recovery_report::fault(argv[2], argv[3], argv[4], argv[5]);
    else if (argc == 9 && std::string_view(argv[1]) == "kernel-comparison")
      result =
          recovery_report::kernel_comparison(argv[2], {argv + 3, argv + argc});
    else if (argc == 8 && std::string_view(argv[1]) == "kernel-recovery")
      result =
          recovery_report::kernel_recovery(argv[2], {argv + 3, argv + argc});
    else
      throw std::runtime_error(
          "usage: recovery-report history ROOT JOURNAL RUN | resources ROOT "
          "WINDOW | placement ROOT INPUT | blocked-publication ROOT LOG RUN | "
          "fault ROOT CASE WINDOW NATIVE | "
          "kernel-comparison ROOT CASE BEFORE AFTER WINDOW MOUNTS REMOUNT | "
          "kernel-recovery ROOT CASE BEFORE AFTER WINDOW NAMESPACE");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const recovery_report::InvalidHistory &e) {
    std::cerr << "recovery-report: " << e.what() << '\n';
    return 3;
  } catch (const std::exception &e) {
    std::cerr << "recovery-report: " << e.what() << '\n';
    return 2;
  }
}
