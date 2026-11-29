#include "cedar.hpp"
#include <iostream>
int main(int argc, char **argv) {
  try {
    cedar::require(argc >= 2, "Use Make lifecycle commands");
    auto root = cedar::fs::canonical(cedar::fs::current_path());
    std::string action = argv[1];
    if (action == "mutable-replay") {
      cedar::require(argc == 3 ||
                         (argc == 4 && std::string(argv[3]) == "--archive"),
                     "mutable-replay CASE_DIRECTORY [--archive]");
      auto path = cedar::fs::canonical(argv[2]);
      cedar::require(
          path.parent_path() ==
                  cedar::fs::canonical(root / "results/mutable") &&
              cedar::fs::is_directory(cedar::fs::symlink_status(argv[2])),
          "Select an owned real mutable case directory");
      auto config = cedar::load(path / "config.json");
      if (argc == 4) {
        auto receipt = cedar::load(path / "pre-teardown-archive.json");
        auto proof = cedar::mutable_workload::replay_exports(
            path, config.at("rows"), config.at("pairs"), false,
            "pre-teardown-");
        cedar::require(proof == receipt.at("proof"),
                       "Archived witness proof changed");
        std::cout << cedar::Json({{"historical_reader_qualification", false},
                                  {"read_only_archive_replay", true},
                                  {"proof", proof},
                                  {"historical_source_sha256",
                                   config.at("source_sha256")}})
                         .dump(2)
                  << '\n';
        return 0;
      }
      std::cout << cedar::mutable_workload::replay(
                       path, config.at("rows"), config.at("pairs"),
                       !(config.contains("concurrent") &&
                         config.at("concurrent") == false))
                       .dump(2)
                << '\n';
      return 0;
    }
    if (action == "analytical-replay") {
      cedar::require(argc == 3, "analytical-replay COHORT_DIRECTORY");
      std::cout << cedar::analytical::curate_files(root, argv[2], false).dump(2)
                << '\n';
      return 0;
    }
    if (action == "mutable-cohort-replay") {
      cedar::require(argc == 3, "mutable-cohort-replay COHORT_DIRECTORY");
      std::cout
          << cedar::mutable_workload::curate_files(root, argv[2], false).dump(2)
          << '\n';
      return 0;
    }
    cedar::Process::observe_signals();
    cedar::source_hashes(root); // source identity belongs to this actual binary
    cedar::Lock lock(root / "results");
    bool offline = action == "report" || action == "report-htap" ||
                   action == "report-mutable-benchmark" ||
                   action == "report-mutable-functional";
    cedar::Lab lab(root, !offline);
    if (action == "report")
      cedar::publish_recovery(lab);
    else if (action == "report-htap") {
      cedar::require(argc == 3, "report-htap COHORT");
      cedar::analytical::publish(lab, argv[2]);
    } else if (action == "report-mutable-benchmark") {
      cedar::require(argc == 3, "report-mutable-benchmark COHORT");
      cedar::mutable_workload::publish(lab, argv[2]);
    } else if (action == "report-mutable-functional") {
      cedar::mutable_workload::publish_functional(
          lab, cedar::Args(argv + 2, argv + argc));
    } else if (action == "benchmark-htap") {
      lab.guard_ready();
      cedar::analytical::benchmark(lab);
    } else if (action == "test-mutable" || action == "test-mutable-recovery") {
      lab.guard_ready();
      cedar::mutable_workload::functional(lab,
                                          action == "test-mutable-recovery");
    } else if (action == "benchmark-mutable" ||
               action == "test-mutable-benchmark") {
      lab.guard_ready();
      cedar::mutable_workload::benchmark(lab,
                                         action == "test-mutable-benchmark");
    } else
      lab.action(action);
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
