#include "check.hpp"
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string>
int main(int argc, char **argv) {
  try {
    if (compactor::source_sha256() != EVIDENCE_SOURCE_SHA256)
      throw std::runtime_error("compiled checker objects differ");
    if (argc == 2 && std::string(argv[1]) == "--source-sha256") {
      if (!(std::cout << EVIDENCE_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("receipt output failed");
      return 0;
    }
    const bool admit =
        argc == 3 && std::string_view(argv[2]) == "--admit-held-upload";
    const bool runtime = argc == 3 && std::string_view(argv[1]) == "--runtime";
    if (argc != 2 && !admit && !runtime)
      throw std::runtime_error("usage: compactor-evidence CASE "
                               "[--admit-held-upload] | --runtime MODE");
    std::string input;
    char c;
    while (std::cin.get(c)) {
      if (c == '\0')
        throw std::runtime_error("NUL in evidence request");
      if (input.size() >= 16 * 1024 * 1024)
        throw std::runtime_error("input exceeds 16 MiB");
      input += c;
    }
    if (std::cin.bad())
      throw std::runtime_error("input read failed");
    const auto envelope = nlohmann::json::parse(input);
    nlohmann::json result;
    if (admit)
      compactor::admit_held_upload(argv[1], envelope);
    else if (runtime)
      result = compactor::runtime(argv[2], envelope);
    else
      result = compactor::check(argv[1], envelope.at("metadata"),
                                envelope.at("result"));
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("result output failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "compactor-evidence: " << e.what() << '\n';
    return 2;
  }
}
