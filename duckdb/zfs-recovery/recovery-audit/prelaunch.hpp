#pragma once
#include "history.hpp"
#include <optional>
#include <set>

namespace ducklab {
std::string_view prelaunch_source_sha256() noexcept;
// An inventory exception inside replay_archive only. It does not establish
// body correctness, workload success, fencing or deletion authority.
void prelaunch_archive_guard(const fs::path &archive);
bool prelaunch_archive_case(const fs::path &archive, const fs::path &directory,
                            const json &archive_result);
std::optional<fs::path> prelaunch_final_obligation(const fs::path &owner,
                                                   const fs::path &directory);
json prelaunch_selection_evidence(const fs::path &owner,
                                  const fs::path &receipt);
json validate_prelaunch(const fs::path &owner, const fs::path &receipt,
                        const json &current_runtime);
// Reuses the existing both-owner validator, without changing its rules.
void verify_prelaunch_fences(const json &fences);

namespace prelaunch_detail {
// Byte snapshot of already-admitted metadata, shared with focused regression
// controls. This helper performs no admission and grants no authority.
json selection_hashes(const fs::path &owner, const fs::path &receipt_path,
                      const json &receipt);
void catalogue(const json &value, const std::set<std::string> &expected);
void current_runtime(const fs::path &owner, const json &receipt,
                     const json &observed);
void recovered_generation(const std::string &raw, const std::string &dataset);
void source_inventory(const json &guid_map, const std::string &raw,
                      const std::string &absent_dataset = {});
// Shared by the production binding and focused forged/truncated-capture tests.
std::string capture(const fs::path &archive, const std::string &stem,
                    const std::string &node, const std::string &command,
                    const json &native_argv);
void properties(const std::string &raw, const std::string &dataset,
                const std::string &snapshot, const std::string &clone,
                const std::string &guid);
} // namespace prelaunch_detail
} // namespace ducklab
