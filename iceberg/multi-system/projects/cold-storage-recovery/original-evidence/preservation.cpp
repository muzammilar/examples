#include "evidence.hpp"
#include "files.hpp"
#include <string_view>

namespace compound {
std::string_view preservation_source_sha256() { return EVIDENCE_SOURCE_SHA256; }

namespace {
using namespace evidence_files;

fs::path relative_file(const json &value) {
  const fs::path path(string(value));
  require(!path.empty() && !path.is_absolute() &&
              std::find(path.begin(), path.end(), "..") == path.end(),
          "preservation reference escaped its owner");
  return path;
}

json pinned(const fs::path &root, const json &reference, const json &files) {
  const auto relative = relative_file(reference.at("file"));
  const auto key = relative.generic_string();
  require(files.contains(key) && files.at(key) == reference.at("sha256"),
          "reviewed preservation input changed");
  return load(root / relative, root, files);
}

json stopped_clients(const fs::path &root, const json &files,
                     const std::set<std::string> &originals) {
  json clients = json::array();
  std::set<std::string> found;
  std::set<std::string> ids;
  for (const std::string parent : {"processes", "maintenance"}) {
    std::set<fs::path> entries;
    for (const auto &entry : fs::directory_iterator(owned(root / parent, root)))
      entries.insert(entry.path());
    for (const auto &entry : entries) {
      const auto directory = owned(entry, root);
      const auto relative = directory.lexically_relative(root).generic_string();
      const auto launch = load(directory / "launch.json", root, files);
      const auto started = load(directory / "started.json", root, files);
      const auto ended = load(directory / "ended.json", root, files);
      if (originals.contains(relative))
        found.insert(relative);
      else
        require(parent == "processes" &&
                    launch.at("service") == "recovery-tools" &&
                    launch.at("command") == "recovery-verify",
                "later failed-case actor is not a read-only verifier");
      require(launch.at("run_id") == root.filename().string() &&
                  launch.at("invocation") == directory.filename().string(),
              "failed-case actor identity or terminal fence differs");
      for (const auto key : {"id", "image_id"}) {
        const auto id = string(ended.at(key));
        require(!id.empty() && id == string(started.at(key)),
                "failed-case actor identity or terminal fence differs");
      }
      const auto restarts = integer(ended.at("restart_count"));
      const auto &state = ended.at("state");
      const auto started_at = string(state.at("StartedAt"));
      require(restarts >= 0 &&
                  restarts == integer(started.at("restart_count")) &&
                  !started_at.empty() &&
                  started_at == string(started.at("state").at("StartedAt")) &&
                  state.at("Running") == false && integer(state.at("Pid")) == 0,
              "failed-case actor identity or terminal fence differs");
      require_stopped_process(ended);
      require(ids.insert(string(ended.at("id"))).second,
              "original actor registry is incomplete or duplicated");
      clients.push_back({{"directory", relative},
                         {"launch", launch},
                         {"record",
                          {{"id", ended.at("id")},
                           {"image_id", ended.at("image_id")},
                           {"restart_count", restarts},
                           {"state", state}}}});
    }
  }
  require(!originals.empty() && found == originals,
          "original actor registry is incomplete or duplicated");
  return clients;
}
} // namespace

json failed_preservation(const fs::path &input, const json &request) {
  const auto root = fs::absolute(input).lexically_normal();
  const auto &plan = request.at("plan");
  const auto run = root.filename().string();
  const auto files = inventory(root, "preservation-receipts");
  const auto metadata = load(root / "case.json", root, files);
  const auto failure = load(root / "failure.json", root, files);
  const auto &kinds = request.at("kinds");
  require(files.at("case.json") == plan.at("case_sha256") &&
              metadata.at("run_id") == run &&
              metadata.at("project") == request.at("project") &&
              kinds.is_array() &&
              std::find(kinds.begin(), kinds.end(), metadata.at("kind")) !=
                  kinds.end() &&
              failure.at("passed") == false &&
              failure.at("native_storage_preserved") == true &&
              !fs::exists(root / "result.json"),
          "original failed identity, verdict or storage status changed");
  const auto source = pinned(root, plan.at("source_seal"), files);
  const auto original = pinned(root, plan.at("original_seal"), files);
  require(source.at("run_id") == run && original.at("run_id") == run &&
              source.at("case_sha256") == plan.at("case_sha256") &&
              source.at("files").is_object() && !source.at("files").empty() &&
              source.at("files") == metadata.at("source_sha256") &&
              original.at("files").is_object() && !original.at("files").empty(),
          "original source/artifact seal differs from failed case");
  const auto source_root = owned(
      root / relative_file(plan.at("source_seal").at("source_root")), root);
  for (const auto &[name, checksum] : source.at("files").items()) {
    const auto path = owned(source_root / relative_file(name), source_root);
    const auto key = path.lexically_relative(root).generic_string();
    require(files.contains(key) && files.at(key) == checksum,
            "preserved original source changed");
  }
  std::set<std::string> originals;
  for (const auto &[name, expected] : original.at("files").items()) {
    const auto path = owned(root / relative_file(name), root);
    const auto size = integer(expected.at("bytes"));
    require(files.contains(name) && files.at(name) == expected.at("sha256") &&
                size >= 0 &&
                fs::file_size(path) == static_cast<std::uint64_t>(size),
            "preserved original artifact changed");
    if (name.ends_with("/launch.json"))
      originals.insert(
          path.parent_path().lexically_relative(root).generic_string());
  }
  return {{"metadata", metadata},
          {"plan", plan},
          {"files", files},
          {"clients", stopped_clients(root, files, originals)},
          {"latest_operation_ns",
           latest_operation(root, files, integer(metadata.at("created_ns")))}};
}
} // namespace compound
