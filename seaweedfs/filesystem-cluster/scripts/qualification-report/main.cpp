#include "docker-counter-source/resources.hpp"
#include "report.hpp"
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (qualification::source_sha256() != REPORT_SOURCE_SHA256 ||
        qualification::http_source_sha256() != REPORT_SOURCE_SHA256 ||
        recovery_report::resource_source_sha256() != REPORT_SOURCE_SHA256)
      throw std::runtime_error(
          "compiled reporter objects have different source identities");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    if (argc == 4 && std::string_view(argv[1]) == "--resources") {
      if (!(std::cout << recovery_report::resources(argv[2], argv[3]).dump(2)
                      << '\n'
                      << std::flush))
        throw std::runtime_error("resource report write failed");
      return 0;
    }
    if (argc == 3 && std::string_view(argv[1]) == "--journal-proof") {
      if (!(std::cout << qualification::journal_proof(argv[2]).dump() << '\n'
                      << std::flush))
        throw std::runtime_error("journal proof write failed");
      return 0;
    }
    if ((argc == 2 && std::string_view(argv[1]) == "--http-metrics") ||
        (argc == 3 && (std::string_view(argv[1]) == "--native-http" ||
                       std::string_view(argv[1]) == "--fault-admission"))) {
      std::string body;
      char c;
      while (std::cin.get(c)) {
        if (body.size() >= 8 * 1024 * 1024)
          throw std::runtime_error("qualification request exceeds 8 MiB");
        body += c;
      }
      if (std::cin.bad() || body.find('\0') != std::string::npos)
        throw std::runtime_error("invalid qualification request transport");
      const auto request = nlohmann::json::parse(body);
      const auto result = argc == 2 ? qualification::http_metrics(request)
                          : std::string_view(argv[1]) == "--fault-admission"
                              ? qualification::fault_admission(argv[2], request)
                              : qualification::http_report(argv[2], request);
      if (!(std::cout << result.dump(2) << '\n' << std::flush))
        throw std::runtime_error("HTTP report write failed");
      return 0;
    }
    if (argc != 6)
      throw std::runtime_error(
          "usage: seaweedfs-qualification-report ROOT "
          "CASE RESOURCES NATIVE LOCKS | --resources ROOT WINDOW | "
          "--journal-proof ROOT | --http-metrics | --native-http ROOT | "
          "--fault-admission ROOT");
    std::string body;
    char c;
    while (std::cin.get(c)) {
      if (body.size() >= 8 * 1024 * 1024)
        throw std::runtime_error("measurement envelope exceeds 8 MiB");
      body += c;
    }
    if (std::cin.bad())
      throw std::runtime_error("measurement envelope read failed");
    const auto result =
        qualification::report({argv[1], argv[2], argv[3], argv[4], argv[5]},
                              nlohmann::json::parse(body));
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "seaweedfs-qualification-report: " << e.what() << '\n';
    return 2;
  }
}
