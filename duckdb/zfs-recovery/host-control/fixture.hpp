#pragma once
#include "process.hpp"
namespace ducklab {
// Native API observations are read-only and never authorize promotion/cleanup.
json fixture_identity(const fs::path &example, const json &before,
                      const json &after);
json inspect_fixture(const fs::path &example, const fs::path &evidence,
                     const Environment &environment);
fs::path fresh_host_evidence(const fs::path &example,
                             const fs::path &requested);
} // namespace ducklab
