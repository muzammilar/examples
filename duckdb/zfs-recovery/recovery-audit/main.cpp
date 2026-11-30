#include "history.hpp"
#include <iostream>
int main(int argc, char **argv) {
  try {
    ducklab::json result;
    const std::string action = argc > 1 ? argv[1] : "";
    if (action == "reconcile" && argc == 5)
      result = ducklab::reconcile(argv[2], argv[3], ducklab::load(argv[4]));
    else if (action == "legacy" && argc == 5)
      result =
          ducklab::reconcile_legacy(argv[2], argv[3], ducklab::load(argv[4]));
    else if (action == "witness-hashes" && argc == 3)
      result = ducklab::witness_hashes(argv[2]);
    else if (action == "replay-archive" && argc == 3) {
      result = ducklab::replay_archive(argv[2]);
      result["source_sha256"] = DUCKLAB_SOURCE_DIGEST;
    } else
      throw std::runtime_error(
          "usage: ducklab-history reconcile CSV HISTORY CONFIG | legacy CSV "
          "HISTORY OPTIONS | witness-hashes ROOT | replay-archive ARCHIVE");
    std::cout << result.dump(2) << '\n';
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "ducklab-history: " << error.what() << '\n';
    return 1;
  }
}
