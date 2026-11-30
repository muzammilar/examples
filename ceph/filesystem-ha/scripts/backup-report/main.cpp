#include "report.hpp"
#include <iostream>
#include <stdexcept>
#include <string>
int main(int argc, char **argv) {
  try {
    if (backup::source_sha256() != REPORT_SOURCE_SHA256 ||
        backup::archive_source_sha256() != REPORT_SOURCE_SHA256)
      throw std::runtime_error(
          "compiled reporter objects have different source identities");
    nlohmann::json result;
    if (argc == 2 && std::string(argv[1]) == "--source-sha256") {
      if (!(std::cout << REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    const std::string_view mode = argc > 1 ? argv[1] : "";
    if (argc == 6 && mode == "--validate-archive")
      result = backup::validate_archive(argv[2], argv[3], argv[4], argv[5]);
    else if (argc == 4 && mode == "--validate-manifest")
      result = backup::validate_manifest(argv[2], argv[3]);
    else if (argc == 6 && mode == "--inputs")
      result = backup::observations({argv[2], argv[3], argv[4], argv[5]});
    else if (argc == 6 && mode == "--report") {
      std::string body;
      char c;
      while (std::cin.get(c)) {
        if (body.size() >= 8 * 1024 * 1024)
          throw std::runtime_error("resource envelope exceeds 8 MiB");
        body += c;
      }
      if (std::cin.bad())
        throw std::runtime_error("resource envelope read failed");
      result = backup::report({argv[2], argv[3], argv[4], argv[5]},
                              nlohmann::json::parse(body));
    } else
      throw std::runtime_error(
          "Usage: --inputs|--report ROOT MANIFEST CREATE RESTORE; "
          "--validate-archive ROOT ARCHIVE RUN WITNESS; "
          "--validate-manifest ROOT MANIFEST");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "cephfs-backup-report: " << e.what() << '\n';
    return 2;
  }
}
