#include "report.hpp"

#include <exception>
#include <iostream>

int main(int argc, char **argv) {
  if (argc != 4) {
    std::cerr << "Usage: snapshot-report LAB_ROOT RAY_RESULT DUCK_RESULT\n";
    return 2;
  }
  try {
    const auto report = snapshots::report(argv[1], {argv[2], argv[3]});
    std::cout << report.dump(2) << '\n';
    return std::cout ? 0 : 1;
  } catch (const std::exception &error) {
    std::cerr << "snapshot-report: " << error.what() << '\n';
    return 1;
  }
}
