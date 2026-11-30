#include "report.hpp"
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (benchmark_report::source_sha256() != BENCHMARK_REPORT_SOURCE_SHA256)
      throw std::runtime_error(
          "publisher objects have different source identities");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << BENCHMARK_REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("receipt write failed");
      return 0;
    }
    if (argc != 4)
      throw std::runtime_error(
          "usage: benchmark-report ROOT OWNED_RUN OWNED_RUN");
    const auto result = benchmark_report::publish(argv[1], {argv[2], argv[3]});
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("publication output failed");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 2;
  }
}
