#include "fixture.hpp"
#include "journal.hpp"
#include "process.hpp"
#include <cstdlib>
#include <iostream>
int main(int argc, char **argv) {
  try {
    ducklab::observe_signals();
    const std::string action = argc > 1 ? argv[1] : "";
    const bool fixture = action == "fixture-identity" && argc == 3;
    if (!fixture && (argc != 4 || action != "inspect"))
      throw std::invalid_argument(
          "usage: ducklab-host fixture-identity EVIDENCE_DIRECTORY | inspect "
          "primary|standby EVIDENCE_DIRECTORY");
    const std::string role = fixture ? "" : argv[2];
    if (!fixture && role != "primary" && role != "standby")
      throw std::invalid_argument("unknown example VM role");
    const auto example = ducklab::fs::canonical(DUCKLAB_ROOT);
    const char *endpoint = std::getenv("DUCKLAB_DOCKER_HOST");
    if (!endpoint)
      throw std::invalid_argument("set DUCKLAB_DOCKER_HOST to an explicit "
                                  "local unix:/// Docker socket");
    const auto evidence =
        ducklab::fresh_host_evidence(example, argv[fixture ? 2 : 3]);
    const auto environment =
        ducklab::local_docker_environment(evidence, endpoint);
    if (fixture) {
      std::cout
          << ducklab::inspect_fixture(example, evidence, environment).dump(2)
          << '\n';
      return 0;
    }
    const auto result =
        ducklab::command({"docker", "--host", endpoint, "--config",
                          environment.at("DOCKER_CONFIG"), "inspect",
                          "duckdb-zfs-recovery-" + role + "-1"},
                         evidence, {}, environment);
    if (result.at("succeeded") != true)
      throw std::runtime_error(
          "Docker inspect failed; command evidence retained in " +
          evidence.string());
    const auto owned = ducklab::inspect_owned(
        example, role, ducklab::load(evidence / "stdout"));
    ducklab::save(evidence / "owned-inspection.json", owned);
    std::cout << owned.dump(2) << '\n';
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "ducklab-host: " << error.what() << '\n';
    return 1;
  }
}
