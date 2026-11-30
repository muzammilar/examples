#include "oracle.hpp"
#include <array>
#include <iostream>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (maintenance::source_sha256() != BODY_ORACLE_SOURCE_SHA256)
      throw std::runtime_error(
          "body oracle objects have different source identities");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << BODY_ORACLE_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    if (argc != 1)
      throw std::runtime_error("usage: body-oracle < request.json");
    std::string body;
    std::array<char, 65536> block{};
    while (std::cin.read(block.data(), block.size()) || std::cin.gcount()) {
      if (body.size() + static_cast<std::size_t>(std::cin.gcount()) >
          4 * 1024 * 1024)
        throw std::runtime_error("body oracle request exceeds 4 MiB");
      body.append(block.data(), static_cast<std::size_t>(std::cin.gcount()));
    }
    if (!std::cin.eof() || std::cin.bad())
      throw std::runtime_error("request read failed");
    if (body.find('\0') != std::string::npos)
      throw std::runtime_error("body oracle request contains a raw NUL byte");
    const auto result = maintenance::evaluate(nlohmann::json::parse(body));
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("body oracle output failed");
    return 0;
  } catch (const maintenance::BodyMismatch &error) {
    std::cerr << error.what() << '\n';
    return 3;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 2;
  }
}
