#include "report.hpp"
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (retained::source_sha256() != RETAINED_SOURCE_SHA256)
      throw std::runtime_error("compiled retained-history objects differ");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << RETAINED_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    if (argc != 4)
      throw std::runtime_error(
          "usage: retained-history MODE STATE CASE < FACTS.json");
    std::string body;
    for (char c; std::cin.get(c);) {
      if (body.size() >= 4 * 1024 * 1024)
        throw std::runtime_error("facts exceed4MiB");
      body += c;
    }
    if (!std::cin.eof())
      throw std::runtime_error("facts read failed");
    auto result =
        retained::check(argv[1], argv[2], argv[3], nlohmann::json::parse(body));
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("proof write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "retained-history: " << e.what() << '\n';
    return 2;
  }
}
