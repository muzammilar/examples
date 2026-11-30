#include "proof.hpp"

#include <charconv>
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>

namespace {
std::size_t count(std::string_view argument) {
  std::size_t number{};
  const auto end = argument.data() + argument.size();
  const auto parsed = std::from_chars(argument.data(), end, number);
  if (parsed.ec != std::errc{} || parsed.ptr != end)
    throw std::runtime_error("expected integral AOF fixture size");
  return number;
}
} // namespace

int main(int argc, char **argv) {
  try {
    if (aof::source_sha256() != AOF_SOURCE_SHA256)
      throw std::runtime_error("compiled AOF proof sources differ");
    const auto mode =
        argc >= 2 ? std::string_view(argv[1]) : std::string_view();
    if (mode == "--source-sha256" && argc == 2) {
      if (!(std::cout << AOF_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("cannot write source identity");
      return 0;
    }

    nlohmann::json result;
    if (mode == "fault-plan" && argc == 2)
      result = aof::fault_plan(std::cin);
    else if (mode == "scan" && argc == 6)
      result = aof::scan(argv[2], argv[3], count(argv[4]), count(argv[5]));
    else if (mode == "status" && argc == 4)
      result = aof::status(argv[2], argv[3]);
    else if (mode == "segment-files" && argc == 3)
      result = aof::segment_files(argv[2]);
    else if (mode == "segment-inventory" && argc == 4)
      result = aof::segment_inventory(argv[2], count(argv[3]));
    else if (mode == "segment-evidence" && argc == 2)
      result = aof::segment_evidence(std::cin);
    else
      throw std::runtime_error(
          "usage: aof-proof fault-plan | scan EXPORT "
          "WITNESS ROWS BYTES | status LOG open|scan | "
          "segment-files DIR | segment-inventory DIR ROWS | "
          "segment-evidence");
    if (!(std::cout << result.dump() << '\n' << std::flush))
      throw std::runtime_error("cannot write AOF proof");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 2;
  }
}
