#include "history.hpp"
#include <array>
#include <iostream>
int main(int argc, char **argv) {
  try {
    if (ducklab::history_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::availability_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::journal_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::resource_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::retirement_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::runtime_source_sha256() != DUCKLAB_SOURCE_DIGEST)
      throw std::runtime_error(
          "compiled audit objects have different source identities");
    ducklab::json result;
    const std::string action = argc > 1 ? argv[1] : "";
    if (action == "source-sha256" && argc == 2) {
      if (!(std::cout << DUCKLAB_SOURCE_DIGEST << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    const bool publication = action == "live-publication" && argc == 4;
    if (publication || (argc == 2 && (action == "resource-summary" ||
                                      action == "availability" ||
                                      action == "runtime-admission"))) {
      std::string body;
      std::array<char, 65536> block{};
      while (std::cin.read(block.data(), block.size()) || std::cin.gcount()) {
        if (body.size() + static_cast<std::size_t>(std::cin.gcount()) >
            64 * 1024 * 1024)
          throw std::runtime_error("audit input exceeds 64 MiB");
        body.append(block.data(), static_cast<std::size_t>(std::cin.gcount()));
      }
      if (!std::cin.eof() || std::cin.bad() || body.find('\0') != body.npos)
        throw std::runtime_error("audit input read failed");
      const auto request = ducklab::json::parse(body);
      if (publication)
        result = ducklab::live_publication(argv[2], argv[3], request);
      else if (action == "runtime-admission")
        result = ducklab::runtime_admission(request);
      else
        result = action == "availability" ? ducklab::availability(request)
                                          : ducklab::resource_summary(request);
    } else if (action == "reconcile" && argc == 5)
      result = ducklab::reconcile(argv[2], argv[3], ducklab::load(argv[4]));
    else if (action == "legacy" && argc == 5)
      result =
          ducklab::reconcile_legacy(argv[2], argv[3], ducklab::load(argv[4]));
    else if (action == "witness-hashes" && argc == 3)
      result = ducklab::witness_hashes(argv[2]);
    else if (action == "prepare-retirement" && argc == 4)
      result = ducklab::prepare_retirement(argv[2], argv[3]);
    else if (action == "validate-retirement" && argc == 4)
      result = ducklab::validate_retirement(argv[2], argv[3]);
    else if (action == "verify-live-case" && argc == 4)
      result = ducklab::verify_live_case(argv[2], argv[3]);
    else if (action == "replay-archive" && argc == 3) {
      result = ducklab::replay_archive(argv[2]);
      result["source_sha256"] = DUCKLAB_SOURCE_DIGEST;
    } else
      throw std::runtime_error(
          "usage: ducklab-history reconcile CSV HISTORY CONFIG | legacy CSV "
          "HISTORY OPTIONS | witness-hashes ROOT | replay-archive ARCHIVE | "
          "prepare-retirement OWNER SUITE | validate-retirement OWNER SUITE | "
          "verify-live-case OWNER CASE | "
          "live-publication OWNER CASE < OBJECT | "
          "resource-summary < ARRAY | availability < OBJECT | "
          "runtime-admission < OBJECT | source-sha256");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("audit output failed");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "ducklab-history: " << error.what() << '\n';
    return 1;
  }
}
