#include "report.hpp"

#include <exception>
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string_view>

int main(int argc, char **argv) {
  if (argc != 2) {
    std::cerr << "usage: recovery-operation-report CASE_DIRECTORY | "
                 "--source-sha256\n";
    return 2;
  }
  try {
    if (recovery::source_sha256() != RECOVERY_REPORT_SOURCE_SHA256)
      throw std::runtime_error("reporter library source identity differs");
    if (std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << RECOVERY_REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("Could not write the source digest");
      return 0;
    }
    const auto summary = recovery::operation_summary(argv[1]);
    if (!(std::cout << summary.dump(2) << '\n' << std::flush))
      throw std::runtime_error("Could not write the operation summary");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "recovery-operation-report: " << error.what() << '\n';
    return 2;
  }
}
