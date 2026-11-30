#include "replay.hpp"

#include <exception>
#include <iostream>
#include <nlohmann/json.hpp>

int main(int argc, char **argv) {
  if (argc != 2) {
    std::cerr << "usage: manifest-probe-replay SAVED_CASE_DIRECTORY\n";
    return 2;
  }
  try {
    std::cout << manifest::replay_case(argv[1]).dump(2) << '\n';
    return std::cout ? 0 : 2;
  } catch (const std::exception &error) {
    std::cerr << "manifest-probe-replay: " << error.what() << '\n';
    return 2;
  }
}
