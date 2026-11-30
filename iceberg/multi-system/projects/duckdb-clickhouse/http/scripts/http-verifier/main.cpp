#include "verify.hpp"

#include <charconv>
#include <exception>
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string_view>

int main(int argc, char **argv) {
  if (argc != 3) {
    std::cerr << "usage: verify-duckdb-http CASE_DIRECTORY ROWS\n";
    return 2;
  }
  try {
    const std::string_view input = argv[2];
    std::int64_t rows = 0;
    const auto end = input.data() + input.size();
    const auto [parsed, error] = std::from_chars(input.data(), end, rows);
    if (parsed != end || error != std::errc{})
      throw std::runtime_error("HTTP verifier requires an integer row count");
    if (!(std::cout << http_witness::verify(argv[1], rows).dump() << '\n'
                    << std::flush))
      throw std::runtime_error("Could not publish the HTTP verification");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 2;
  }
}
