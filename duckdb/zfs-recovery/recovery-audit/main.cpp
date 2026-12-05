#include "history.hpp"
#include "prelaunch.hpp"
#include "journal.hpp"
#include <array>
#include <charconv>
#include <iostream>
int main(int argc, char **argv) {
  try {
    if (ducklab::history_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::availability_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::journal_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::resource_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::retirement_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::runtime_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::suite_source_sha256() != DUCKLAB_SOURCE_DIGEST ||
        ducklab::prelaunch_source_sha256() != DUCKLAB_SOURCE_DIGEST)
      throw std::runtime_error(
          "compiled audit objects have different source identities");
    ducklab::json result;
    const std::string action = argc > 1 ? argv[1] : "";
    if (action == "source-sha256" && argc == 2) {
      if (!(std::cout << DUCKLAB_SOURCE_DIGEST << '\n' << std::flush))
        throw std::runtime_error("source receipt write failed");
      return 0;
    }
    const auto counter = [](std::string_view text) {
      std::int64_t value{};
      const auto result =
          std::from_chars(text.data(), text.data() + text.size(), value);
      if (result.ec != std::errc{} || result.ptr != text.data() + text.size() ||
          value < 0)
        throw std::runtime_error("expected nonnegative exact counter");
      return value;
    };
    const bool live_reconcile = argc == 4 && (action == "reconcile-request" ||
                                              action == "legacy-request");
    const bool publication = action == "live-publication" && argc == 4;
    const bool suite =
        (action == "suite-completion" || action == "suite-replay") && argc == 4;
    const bool selection = action == "fixture-selection" && argc == 3;
    const bool prelaunch = action == "validate-prelaunch" && argc == 4;
    if (selection || prelaunch || live_reconcile || publication || suite ||
        (argc == 2 &&
         (action == "resource-summary" || action == "availability" ||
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
      if (selection)
        result = ducklab::fixture_selection(argv[2], request);
      else if (prelaunch)
        result = ducklab::validate_prelaunch(argv[2], argv[3], request);
      else if (live_reconcile)
        result = action == "reconcile-request"
                     ? ducklab::reconcile(argv[2], argv[3], request)
                     : ducklab::reconcile_legacy(argv[2], argv[3], request);
      else if (suite)
        result = ducklab::suite_completion(argv[2], argv[3], request,
                                           action == "suite-replay");
      else if (publication)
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
    else if (action == "phase-summary" && argc == 4)
      result = ducklab::summaries(argv[2], counter(argv[3]));
    else if (action == "replica-witnesses" && argc == 4) {
      ducklab::verify_replica_witnesses(argv[2], counter(argv[3]));
      result = nullptr;
    } else if (action == "witness-hashes" && argc == 3)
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
          "validate-prelaunch OWNER FINAL < CURRENT_RUNTIME | "
          "verify-live-case OWNER CASE | "
          "live-publication OWNER CASE < OBJECT | "
          "suite-completion OWNER SUITE < OBJECT | suite-replay OWNER SUITE < "
          "OBJECT | "
          "reconcile-request CSV HISTORY < CONFIG | legacy-request CSV HISTORY "
          "< OPTIONS | "
          "phase-summary HISTORY NOW_NS | replica-witnesses HISTORY ROWS | "
          "resource-summary < ARRAY | availability < OBJECT | "
          "runtime-admission < OBJECT | fixture-selection OWNER < OBJECT | "
          "source-sha256");
    const auto output = result.dump(2);
    if ((live_reconcile || action == "phase-summary") &&
        output.size() >= 4 * 1024 * 1024)
      throw std::runtime_error("audit output exceeds 4 MiB");
    if (!(std::cout << output << '\n' << std::flush))
      throw std::runtime_error("audit output failed");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "ducklab-history: " << error.what() << '\n';
    return 1;
  }
}
