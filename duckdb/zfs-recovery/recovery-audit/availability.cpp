#include "history.hpp"
#include <algorithm>
#include <cstdint>
#include <optional>
#include <stdexcept>
#include <vector>

namespace ducklab {
std::string_view availability_source_sha256() noexcept {
  return DUCKLAB_SOURCE_DIGEST;
}

namespace {
std::uint64_t timestamp(const json &value) {
  if (!value.is_number_unsigned() &&
      !(value.is_number_integer() && value.get<std::int64_t>() >= 0))
    throw std::runtime_error(
        "invalid monotonic timestamp in availability evidence");
  return value.get<std::uint64_t>();
}

json role_availability(const json &events, std::string_view role,
                       std::uint64_t fault, std::uint64_t recovery) {
  if (!events.is_array())
    throw std::runtime_error("expected availability actor event array");

  std::vector<std::uint64_t> successes;
  std::size_t attempts = 0;
  std::size_t errors = 0;
  for (const auto &event : events) {
    const auto kind = event.at("kind").get<std::string>();
    if (kind == "intent")
      continue;
    if (kind != "ok" && kind != "fail" && kind != "ambiguous")
      throw std::runtime_error("unknown terminal availability outcome: " +
                               kind);
    const auto started = timestamp(event.at("started_ns"));
    const auto completed = timestamp(event.at("ended_ns"));
    if (completed < started)
      throw std::runtime_error("availability completion precedes invocation");
    if (kind == "ok")
      successes.push_back(completed);
    if (started >= fault && started < recovery) {
      ++attempts;
      errors += kind == "fail" || kind == "ambiguous";
    }
  }
  std::sort(successes.begin(), successes.end());
  const auto first =
      std::lower_bound(successes.begin(), successes.end(), recovery);
  if (first == successes.end() || !errors)
    throw std::runtime_error("missing live outage/recovery observations for " +
                             std::string(role));
  std::uint64_t gap = 0;
  for (std::size_t i = 1; i < successes.size(); ++i)
    gap = std::max(gap, successes[i] - successes[i - 1]);
  return {
      {"first_success_after_vm_restart_seconds_since_fault",
       (*first - fault) / 1e9},
      {"longest_observed_success_completion_gap_seconds", gap / 1e9},
      {"outage_attempts", attempts},
      {"outage_failed_or_ambiguous", errors},
  };
}
} // namespace

json availability(const json &records) {
  const auto &phases = records.at("phases");
  if (!phases.is_array())
    throw std::runtime_error("expected availability phase array");
  std::optional<std::uint64_t> fault, recovery;
  for (const auto &phase : phases) {
    const auto name = phase.at("name").get<std::string>();
    if (name != "fault" && name != "native-recovery")
      continue;
    auto &target = name == "fault" ? fault : recovery;
    if (target)
      throw std::runtime_error("duplicate availability phase: " + name);
    target = timestamp(phase.at("monotonic_ns"));
  }
  if (!fault || !recovery || *fault >= *recovery)
    throw std::runtime_error("missing or unordered fault and recovery phases");

  return {
      {"writer",
       role_availability(records.at("writer"), "writer", *fault, *recovery)},
      {"reader",
       role_availability(records.at("reader"), "reader", *fault, *recovery)},
      {"scope", "Operation completion gaps include pacing, request duration "
                "and client reconnection; not exact server downtime or "
                "election time. First success is after guest restart, while "
                "native service recovery is observed. Actor monotonic clocks "
                "share the Docker VM kernel, not the host or guest kernel."},
  };
}
} // namespace ducklab
