#include "report.hpp"
#include <array>
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (ingestion_report::source_sha256() != INGESTION_REPORT_SHA256)
      throw std::runtime_error("compiled ingestion reporter objects differ");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << INGESTION_REPORT_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt output failed");
      return 0;
    }
    ingestion_report::json result;
    if (argc == 3 && std::string_view(argv[1]) == "--summarize") {
      ingestion_report::check_sources(argv[2]);
      std::string body;
      std::array<char, 65536> block{};
      while (std::cin.read(block.data(), block.size()) || std::cin.gcount()) {
        if (body.size() + static_cast<std::size_t>(std::cin.gcount()) >
            64 * 1024 * 1024)
          throw std::runtime_error("summary input exceeds 64 MiB");
        body.append(block.data(), static_cast<std::size_t>(std::cin.gcount()));
      }
      if (!std::cin.eof() || std::cin.bad())
        throw std::runtime_error("summary input read failed");
      const auto request = ingestion_report::parse(body);
      result =
          ingestion_report::summarize(request.at("setup"), request.at("cases"));
      ingestion_report::check_sources(argv[2]);
    } else if (argc == 4) {
      ingestion_report::check_sources(argv[1]);
      result = ingestion_report::publish(argv[1], argv[2], argv[3]);
      ingestion_report::check_sources(argv[1]);
    } else
      throw std::runtime_error(
          "usage: ingestion-report OWNER BENCHMARK_ID CORRECTNESS_ID | "
          "--summarize OWNER < OBJECT | --source-sha256");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("ingestion report output failed");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "ingestion-report: " << error.what() << '\n';
    return 1;
  }
}
