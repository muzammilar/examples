#include "report.hpp"

#include <exception>
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>

int main(int argc, char **argv) {
  if (argc != 2) {
    std::cerr << "usage: recovery-operation-report CASE_DIRECTORY\n";
    return 2;
  }
  try {
    const auto summary = recovery::operation_summary(argv[1]);
    if (!(std::cout << summary.dump(2) << '\n' << std::flush))
      throw std::runtime_error("Could not write the operation summary");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "recovery-operation-report: " << error.what() << '\n';
    return 2;
  }
}
