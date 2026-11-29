#include "controller.hpp"
#include <iostream>
int main(int argc, char **argv) {
  try {
    slate::require(argc == 2, "Use Make lifecycle commands");
    auto root = slate::fs::canonical(slate::fs::current_path());
    slate::require(slate::fs::exists(root / "compose.yaml"),
                   "Run from the example directory");
    if (std::string(argv[1]) == "project") {
      std::cout << slate::project_name(root) << '\n';
      return 0;
    }
    slate::Process::observe_signals();
    slate::Lock lock(root / "results");
    slate::Lab(root).run(argv[1]);
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
