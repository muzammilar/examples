#include "report.hpp"
#include <iostream>
#include <stdexcept>
#include <string>

namespace {
nlohmann::json read_request() {
  std::string body;
  char byte;
  while (std::cin.get(byte)) {
    if (body.size() >= 8 * 1024 * 1024)
      throw std::runtime_error("Resource envelope exceeds 8 MiB");
    body += byte;
  }
  if (std::cin.bad() || body.find('\0') != body.npos)
    throw std::runtime_error("Invalid backup report request bytes");
  return nlohmann::json::parse(body);
}
} // namespace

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
    else if (argc == 3 && mode == "--backup-manifest")
      result = backup::backup_manifest(argv[2], read_request());
    else if (argc == 6 && mode == "--inputs")
      result = backup::observations({argv[2], argv[3], argv[4], argv[5]});
    else if (argc == 6 && mode == "--report")
      result =
          backup::report({argv[2], argv[3], argv[4], argv[5]}, read_request());
    else
      throw std::runtime_error(
          "Usage: --inputs|--report ROOT MANIFEST CREATE RESTORE; "
          "--validate-archive ROOT ARCHIVE RUN WITNESS; "
          "--validate-manifest ROOT MANIFEST; --backup-manifest ROOT");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "cephfs-backup-report: " << e.what() << '\n';
    return 2;
  }
}
