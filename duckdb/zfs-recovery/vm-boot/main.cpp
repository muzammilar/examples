#include "boot.hpp"
#include <cstdlib>
#include <iostream>
int main(int argc, char **argv) {
  try {
    if (argc != 2 ||
        (std::string(argv[1]) != "--plan" && std::string(argv[1]) != "--run"))
      throw std::invalid_argument("usage: ducklab-vm-boot --plan|--run (Linux "
                                  "container NODE/DISK_GIB environment)");
    const char *node = std::getenv("NODE");
    if (!node)
      throw std::invalid_argument(
          "NODE must identify this example's primary/standby");
    const char *size = std::getenv("DISK_GIB");
    ducklab::boot::Configuration config{
        node, ducklab::boot::disk_size(size ? size : "16")};
    ducklab::boot::validate(config);
    if (std::string(argv[1]) == "--plan") {
      std::cout
          << ducklab::json{{"disk_commands",
                            ducklab::boot::disk_commands(config)},
                           {"qemu_argv", ducklab::boot::qemu_arguments(config)},
                           {"metadata", ducklab::boot::metadata(config)},
                           {"scope",
                            "Read-only argv/config plan; no files or tools "
                            "executed and no retained-state qualification."}}
                 .dump(2)
          << '\n';
      return 0;
    }
    return ducklab::boot::run(config);
  } catch (const std::exception &error) {
    std::cerr << "ducklab-vm-boot: " << error.what() << '\n';
    return 1;
  }
}
