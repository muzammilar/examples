#include "witness.hpp"

#include <iostream>
#include <stdexcept>
#include <string_view>

int main(int argc, char *argv[]) {
  try {
    if (witness::source_sha256() != WITNESS_SOURCE_SHA256)
      throw std::runtime_error(
          "Compiled scanner witness objects have different source identities");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << WITNESS_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error(
            "could not publish scanner witness source identity");
      return 0;
    }
    if (argc < 2 || argc > 3)
      throw std::runtime_error("usage: scanner-witness reconcile|overlap|rates "
                               "or journals DIRECTORY");

    const std::string_view mode(argv[1]);
    const auto input = witness::read_json(std::cin);
    witness::Json output;
    if (mode == "reconcile" && argc == 2)
      output = witness::reconcile(input);
    else if (mode == "overlap" && argc == 2)
      output = witness::overlap(input);
    else if (mode == "rates" && argc == 2)
      output = witness::rates(input);
    else if (mode == "journals" && argc == 3)
      output = witness::journals(argv[2], input);
    else
      throw std::runtime_error(
          "unknown scanner witness mode or wrong argument count");
    if (!(std::cout << output.dump() << '\n' << std::flush))
      throw std::runtime_error("could not publish scanner witness output");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
