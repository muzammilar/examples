#include "report.hpp"
#include <iostream>
#include <stdexcept>
#include <string>
#include <string_view>
int main(int argc, char **argv) {
  try {
    if (orders::source_sha256() != ORDER_REPORT_SOURCE_SHA256)
      throw std::runtime_error("reporter library source identity differs");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << ORDER_REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source identity write failed");
      return 0;
    }
    if (argc == 3 && std::string_view(argv[1]) == "--docker-resources") {
      if (!(std::cout << orders::summarize_docker(argv[2]).dump(2) << '\n'
                      << std::flush))
        throw std::runtime_error("Docker resource report write failed");
      return 0;
    }
    if (argc == 3 && std::string_view(argv[1]) == "--cri-resources") {
      if (!(std::cout << orders::summarize_cri(argv[2]).dump(2) << '\n'
                      << std::flush))
        throw std::runtime_error("resource report write failed");
      return 0;
    }
    if (argc != 1)
      throw std::runtime_error("unexpected arguments");
    std::string body;
    char c;
    while (std::cin.get(c)) {
      if (body.size() >= 1024 * 1024)
        throw std::runtime_error("request exceeds 1 MiB");
      body += c;
    }
    if (std::cin.bad())
      throw std::runtime_error("request read failed");
    const auto request = nlohmann::json::parse(body);
    const auto mode = request.at("mode").get<std::string>();
    if (mode != "same-log" && mode != "replication")
      throw std::runtime_error("unknown reconciliation mode");
    const auto result = orders::reconcile(
        request.at("root").get<std::string>(), request.at("plan"),
        request.at("phases"), mode == "replication");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "order-history-report: " << e.what() << '\n';
    return 2;
  }
}
