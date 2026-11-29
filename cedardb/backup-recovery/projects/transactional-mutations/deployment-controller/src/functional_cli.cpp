#include "mutable.hpp"
#include <algorithm>
#include <iostream>
namespace cedar::mutable_workload {
namespace {
const std::string usage =
    "report-mutable-functional --cases CASE1 CASE2 CASE3 CASE4 "
    "--diagnostic-cohort DIR [--failures CASE ...]";
}
FunctionalReportArguments parse_functional_report_arguments(const Args &args) {
  FunctionalReportArguments options;
  if (std::find(args.begin(), args.end(), "--help") != args.end() ||
      std::find(args.begin(), args.end(), "-h") != args.end()) {
    options.help = true;
    return options;
  }
  bool seen_cases = false, seen_diagnostic = false, seen_failures = false;
  auto path = [&](std::size_t &index) {
    require(index < args.size() && !args[index].empty() &&
                !args[index].starts_with("-"),
            "Missing report path; usage: " + usage);
    return fs::path(args[index++]);
  };
  for (std::size_t index = 0; index < args.size();) {
    auto option = args[index++];
    if (option == "--cases") {
      require(!seen_cases, "Duplicate --cases option");
      seen_cases = true;
      for (int n = 0; n < 4; ++n)
        options.cases.push_back(path(index));
    } else if (option == "--diagnostic-cohort" ||
               option.starts_with("--diagnostic-cohort=")) {
      require(!seen_diagnostic, "Duplicate --diagnostic-cohort option");
      seen_diagnostic = true;
      if (option == "--diagnostic-cohort")
        options.diagnostic = path(index);
      else {
        auto value = option.substr(std::string("--diagnostic-cohort=").size());
        require(!value.empty(), "Empty --diagnostic-cohort path");
        options.diagnostic = value;
      }
    } else if (option == "--failures") {
      require(!seen_failures, "Duplicate --failures option");
      seen_failures = true;
      while (index < args.size() && !args[index].starts_with("-"))
        options.failures.push_back(path(index));
    } else
      throw std::runtime_error("Unknown report argument: " + option +
                               "; usage: " + usage);
  }
  require(seen_cases && seen_diagnostic,
          "Required report arguments missing; usage: " + usage);
  return options;
}
void publish_functional(Lab &lab, const Args &args) {
  auto options = parse_functional_report_arguments(args);
  if (options.help) {
    std::cout << "Usage: cedar-controller " << usage
              << "\nCurate existing evidence without starting services.\n";
    return;
  }
  auto report = functional_report(lab, options.cases, options.diagnostic,
                                  options.failures);
  auto output =
      lab.root /
      "projects/transactional-mutations/reports/CPP_MUTABLE_RESULTS.json";
  save(output, report);
  std::cout << "Published mutable recovery and separate harness diagnostic: "
            << output << '\n';
}
} // namespace cedar::mutable_workload
