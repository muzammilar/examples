#include "report.hpp"
#include <iostream>
#include <stdexcept>
#include <string>
int main(int argc, char **argv) {
  try {
    if (backup::source_sha256() != REPORT_SOURCE_SHA256)
      throw std::runtime_error(
          "compiled reporter objects have different source identities");
    nlohmann::json result;
    if (argc == 2 && std::string(argv[1]) == "--source-sha256") {
      if (!(std::cout << REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    if (argc != 6)
      throw std::runtime_error("usage: cephfs-backup-report --inputs|--report "
                               "ROOT MANIFEST CREATE RESTORE");
    const backup::Inputs inputs{argv[2], argv[3], argv[4], argv[5]};
    const std::string mode = argv[1];
    if (mode == "--inputs")
      result = backup::observations(inputs);
    else if (mode == "--report") {
      std::string body;
      char c;
      while (std::cin.get(c)) {
        if (body.size() >= 8 * 1024 * 1024)
          throw std::runtime_error("resource envelope exceeds 8 MiB");
        body += c;
      }
      if (std::cin.bad())
        throw std::runtime_error("resource envelope read failed");
      result = backup::report(inputs, nlohmann::json::parse(body));
    } else
      throw std::runtime_error("unknown report mode");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "cephfs-backup-report: " << e.what() << '\n';
    return 2;
  }
}
