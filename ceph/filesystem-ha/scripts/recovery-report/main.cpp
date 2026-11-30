#include "report.hpp"
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (recovery_report::resource_source_sha256() != REPORT_SOURCE_SHA256 ||
        recovery_report::fault_source_sha256() != REPORT_SOURCE_SHA256)
      throw std::runtime_error(
          "compiled report objects have different source identities");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    nlohmann::json result;
    if (argc == 4 && std::string_view(argv[1]) == "resources")
      result = recovery_report::resources(argv[2], argv[3]);
    else if (argc == 6 && std::string_view(argv[1]) == "fault")
      result = recovery_report::fault(argv[2], argv[3], argv[4], argv[5]);
    else
      throw std::runtime_error("usage: recovery-report resources ROOT WINDOW | "
                               "fault ROOT CASE WINDOW NATIVE");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "recovery-report: " << e.what() << '\n';
    return 2;
  }
}
