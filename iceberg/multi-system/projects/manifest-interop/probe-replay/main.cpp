#include "replay.hpp"

#include <exception>
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string>
#include <string_view>

namespace {

nlohmann::json score_stdin() {
  constexpr auto maximum_bytes = 8 * 1024 * 1024;
  std::string bytes(maximum_bytes + 1, '\0');
  std::cin.read(bytes.data(), static_cast<std::streamsize>(bytes.size()));
  if (!std::cin.eof() || std::cin.bad())
    throw std::runtime_error("Unreadable or oversized probe observation");
  bytes.resize(static_cast<std::size_t>(std::cin.gcount()));
  return manifest::score_observation(nlohmann::json::parse(bytes));
}

} // namespace

int main(int argc, char **argv) {
  if (argc != 2) {
    std::cerr << "usage: manifest-probe-replay SAVED_CASE_DIRECTORY|--assess\n";
    return 2;
  }
  try {
    if (manifest::source_sha256() != PROBE_SOURCE_SHA256)
      throw std::runtime_error(
          "Compiled assessor objects have different source identities");
    if (std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << PROBE_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("Could not publish the source receipt");
      return 0;
    }
    const auto result = std::string_view(argv[1]) == "--assess"
                            ? score_stdin()
                            : manifest::replay_case(argv[1]);
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("Could not publish the probe decision");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "manifest-probe-replay: " << error.what() << '\n';
    return 2;
  }
}
