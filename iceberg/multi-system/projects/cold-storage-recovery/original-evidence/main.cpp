#include "evidence.hpp"
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (compound::source_sha256() != EVIDENCE_SOURCE_SHA256)
      throw std::runtime_error("compiled checker objects differ");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << EVIDENCE_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("receipt write failed");
      return 0;
    }
    if (argc != 3)
      throw std::runtime_error(
          "usage: compound-original-evidence CASE PROJECT");
    const auto result = compound::original_evidence(argv[1], argv[2]);
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("evidence output failed");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "compound-original-evidence: " << error.what() << '\n';
    return 2;
  }
}
