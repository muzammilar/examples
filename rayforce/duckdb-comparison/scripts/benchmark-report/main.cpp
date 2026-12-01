#include "report.hpp"
#include <array>
#include <iostream>
#include <stdexcept>
namespace {
nlohmann::json case_request() {
  std::string body;
  std::array<char, 65536> buffer{};
  while (std::cin.read(buffer.data(), buffer.size()) || std::cin.gcount()) {
    if (body.size() + std::cin.gcount() > 8 * 1024 * 1024)
      throw std::runtime_error("native case-log request exceeds 8 MiB");
    body.append(buffer.data(), std::cin.gcount());
  }
  if (!std::cin.eof() || std::cin.bad() || body.find('\0') != body.npos)
    throw std::runtime_error("invalid native case-log request");
  return nlohmann::json::parse(body);
}
} // namespace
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
    const bool decode = argc == 2 && std::string_view(argv[1]) == "--case-log";
    if (!decode && argc != 4)
      throw std::runtime_error(
          "usage: benchmark-report ROOT OWNED_RUN OWNED_RUN | --case-log");
    const auto result =
        decode ? benchmark_report::case_log(case_request())
               : benchmark_report::publish(argv[1], {argv[2], argv[3]});
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("publication output failed");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 2;
  }
}
