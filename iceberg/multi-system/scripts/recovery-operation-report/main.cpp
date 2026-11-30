#include "report.hpp"

#include <array>
#include <exception>
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string>
#include <string_view>

int main(int argc, char **argv) {
  if (argc != 2) {
    std::cerr << "usage: recovery-operation-report CASE_DIRECTORY | "
                 "--source-sha256 | --summarize-resources\n";
    return 2;
  }
  try {
    if (recovery::source_sha256() != RECOVERY_REPORT_SOURCE_SHA256 ||
        recovery::resource_source_sha256() != RECOVERY_REPORT_SOURCE_SHA256)
      throw std::runtime_error("reporter library source identity differs");
    if (std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << RECOVERY_REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("Could not write the source digest");
      return 0;
    }
    nlohmann::json summary;
    if (std::string_view(argv[1]) == "--summarize-resources") {
      std::string body;
      std::array<char, 65536> block{};
      while (std::cin.read(block.data(), block.size()) || std::cin.gcount()) {
        if (body.size() + static_cast<std::size_t>(std::cin.gcount()) >
            32 * 1024 * 1024)
          throw std::runtime_error("Resource input exceeds 32 MiB");
        body.append(block.data(), static_cast<std::size_t>(std::cin.gcount()));
      }
      if (!std::cin.eof() || std::cin.bad())
        throw std::runtime_error("Resource input read failed");
      summary = recovery::summarize_resources(nlohmann::json::parse(body));
    } else {
      summary = recovery::operation_summary(argv[1]);
    }
    if (!(std::cout << summary.dump(2) << '\n' << std::flush))
      throw std::runtime_error("Could not write the operation summary");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "recovery-operation-report: " << error.what() << '\n';
    return 2;
  }
}
