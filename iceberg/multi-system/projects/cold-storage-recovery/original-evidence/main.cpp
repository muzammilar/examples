#include "evidence.hpp"
#include "prefault.hpp"
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (compound::source_sha256() != EVIDENCE_SOURCE_SHA256 ||
        prefault::source_sha256() != EVIDENCE_SOURCE_SHA256)
      throw std::runtime_error("compiled checker objects differ");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << EVIDENCE_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("receipt write failed");
      return 0;
    }
    if (argc != 3)
      throw std::runtime_error(
          "usage: compound-original-evidence CASE PROJECT");
    nlohmann::json result;
    const std::string_view mode(argv[1]);
    if (mode.starts_with("--prefault-")) {
      std::string body;
      char c;
      while (std::cin.get(c)) {
        if (body.size() >= 4 * 1024 * 1024)
          throw std::runtime_error("prefault request exceeds 4 MiB");
        body += c;
      }
      if (std::cin.bad())
        throw std::runtime_error("prefault request read failed");
      result = prefault::check(argv[2], mode.substr(11),
                               nlohmann::json::parse(body));
    } else
      result = compound::original_evidence(argv[1], argv[2]);
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("evidence output failed");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "compound-original-evidence: " << error.what() << '\n';
    return 2;
  }
}
