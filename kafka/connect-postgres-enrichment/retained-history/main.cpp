#include "report.hpp"
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (retained::source_sha256() != RETAINED_SOURCE_SHA256 ||
        retained::health_source_sha256() != RETAINED_SOURCE_SHA256 ||
        retained::compression_source_sha256() != RETAINED_SOURCE_SHA256 ||
        retained::shutdown_source_sha256() != RETAINED_SOURCE_SHA256 ||
        retained::custody_source_sha256() != RETAINED_SOURCE_SHA256 ||
        retained::finalization_source_sha256() != RETAINED_SOURCE_SHA256)
      throw std::runtime_error("compiled retained-history objects differ");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << RETAINED_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    const bool health = argc == 2 && std::string_view(argv[1]) == "--health";
    const bool compression =
        argc == 2 && std::string_view(argv[1]) == "--compression";
    const bool custody = argc == 2 && std::string_view(argv[1]) == "--custody";
    const bool finalization =
        argc == 2 && std::string_view(argv[1]) == "--finalization";
    if (argc != 4 && !health && !compression && !custody && !finalization)
      throw std::runtime_error("usage: retained-history MODE STATE CASE | "
                               "--health | --compression < FACTS.json");
    std::string body;
    for (char c; std::cin.get(c);) {
      if (body.size() >= 4 * 1024 * 1024)
        throw std::runtime_error("facts exceed4MiB");
      body += c;
    }
    if (!std::cin.eof())
      throw std::runtime_error("facts read failed");
    if (body.find('\0') != body.npos)
      throw std::runtime_error("raw NUL in native facts");
    const auto facts = nlohmann::json::parse(body);
    auto result = finalization  ? retained::finalization(facts)
                  : custody     ? retained::custody(facts)
                  : compression ? retained::compression(facts)
                  : health ? retained::native_health(facts)
                           : retained::check(argv[1], argv[2], argv[3], facts);
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("proof write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "retained-history: " << e.what() << '\n';
    return 2;
  }
}
