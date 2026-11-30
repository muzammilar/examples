#include "prefault.hpp"
#include "files.hpp"
#include <map>
#include <set>
#include <vector>
namespace prefault {
std::string_view source_sha256() { return EVIDENCE_SOURCE_SHA256; }
namespace {
using namespace evidence_files;
class Files {
public:
  fs::path root;
  mutable json inventory = json::object();
  json artifacts = json::object();
  std::set<std::string> entries;
  explicit Files(const fs::path &path)
      : root(fs::absolute(path).lexically_normal()) {
    require(fs::is_directory(owned(root, root)), "missing prefault case");
    for (const auto &entry : fs::recursive_directory_iterator(root)) {
      const auto path = owned(entry.path(), root);
      const auto type = entry.symlink_status().type();
      require(type == fs::file_type::regular ||
                  type == fs::file_type::directory,
              "unexpected prefault evidence type");
      if (type == fs::file_type::regular)
        entries.insert(path.lexically_relative(root).generic_string());
    }
  }
  std::string key(const fs::path &path) const {
    return owned(path, root).lexically_relative(root).generic_string();
  }
  std::string checksum(const fs::path &path) const {
    const auto name = key(path);
    require(entries.contains(name),
            "prefault evidence appeared after inventory");
    if (!inventory.contains(name))
      inventory[name] = digest(path, root);
    return inventory.at(name).get<std::string>();
  }
  std::string data(const fs::path &path) const {
    checksum(path);
    return bound_bytes(path, root, inventory);
  }
  json get(const fs::path &path) const { return json::parse(data(path)); }
  void add(const fs::path &path) { artifacts[key(path)] = checksum(path); }
  void tree(const fs::path &directory, json &target) const {
    const auto base = owned(directory, root);
    require(fs::is_directory(base), "missing prefault evidence directory");
    for (const auto &entry : fs::recursive_directory_iterator(base)) {
      const auto type = entry.symlink_status().type();
      require(type == fs::file_type::directory ||
                  type == fs::file_type::regular,
              "unexpected prefault evidence type");
      if (type == fs::file_type::regular)
        target[key(entry.path())] = checksum(entry.path());
    }
  }
  void finish() const {
    for (const auto &[name, sha] : inventory.items())
      require(digest(root / name, root) == sha.get<std::string>(),
              "prefault evidence changed during validation");
  }
};
fs::path local(Files &files, const fs::path &base, const json &value) {
  const fs::path name(string(value));
  require(!name.empty() && !name.is_absolute() &&
              std::find(name.begin(), name.end(), "..") == name.end(),
          "sealed path escaped case");
  return owned(base / name, files.root);
}
json seal(Files &files, const json &pins, const char *name,
          const char *checksum, bool source) {
  const auto path = local(files, files.root, pins.at(name));
  const auto body = files.data(path);
  require(hash(body) == string(pins.at(checksum)),
          "known pre-fault seal changed");
  const auto value = json::parse(body);
  require(value.at("run_id") == pins.at("run_id"),
          "pre-fault seal identity differs");
  for (const auto &[name, entry] : value.at("files").items()) {
    const auto target =
        local(files, source ? path.parent_path() : files.root, name);
    require(files.checksum(target) == string(entry.at("sha256")) &&
                integer(entry.at("bytes")) >= 0 &&
                static_cast<std::uint64_t>(integer(entry.at("bytes"))) ==
                    fs::file_size(target),
            "sealed original evidence changed");
    files.add(target);
  }
  files.add(path);
  return value;
}
std::pair<json, std::set<std::string>> originals(Files &files, const json &pins,
                                                 std::int64_t &finished) {
  require(files.root.filename() == string(pins.at("run_id")) &&
              !fs::exists(files.root / "result.json") &&
              !fs::exists(files.root / "compactor-evidence.json"),
          "only the sealed, unrun pre-fault case is eligible");
  for (const auto &entry : fs::directory_iterator(files.root)) {
    const auto name = entry.path().filename().string();
    require(!(name.ends_with(".json") && name.find("kill") != name.npos),
            "only the sealed, unrun pre-fault case is eligible");
  }
  const auto metadata = files.get(files.root / "case.json");
  const auto source = seal(files, pins, "source_file", "source_sha", true),
             original =
                 seal(files, pins, "original_file", "original_sha", false);
  json sources = json::object();
  for (const auto &[name, entry] : source.at("files").items())
    sources[name] = entry.at("sha256");
  require(source.at("case_sha256") == files.inventory.at("case.json") &&
              sources == metadata.at("source_sha256"),
          "sealed source set differs from original case");
  auto body = files.data(files.root / "phases.jsonl");
  if (!body.empty() && !body.ends_with('\n')) {
    const auto end = body.rfind('\n');
    body = end == body.npos ? "" : body.substr(0, end);
  }
  std::istringstream lines(body);
  json phases = json::array();
  for (std::string line; std::getline(lines, line);)
    phases.push_back(json::parse(line));
  const auto observations = files.root /
                            ("recovery-" + files.root.filename().string()) /
                            "observations";
  require(phases.size() == 2 && phases.at(0).at("phase") == "baseline" &&
              phases.at(1).at("phase") == "finished" &&
              (!fs::exists(observations) || fs::is_empty(observations)),
          "pre-fault case unexpectedly reached fault/inspection");
  finished = integer(phases.at(1).at("host_ns"));
  std::set<std::string> directories;
  for (const auto &[name, unused] : original.at("files").items()) {
    (void)unused;
    if (name.ends_with("/launch.json"))
      directories.insert(fs::path(name).parent_path().generic_string());
  }
  return {metadata, directories};
}
json clients(Files &files, const std::set<std::string> &originals,
             const json &cutoff) {
  std::set<std::string> found, ids;
  json fences = json::array();
  for (const auto *parent : {"processes", "maintenance"}) {
    std::vector<fs::path> directories;
    for (const auto &entry :
         fs::directory_iterator(owned(files.root / parent, files.root)))
      directories.push_back(entry.path());
    std::sort(directories.begin(), directories.end());
    for (const auto &directory : directories) {
      const auto relative = files.key(directory);
      const auto launch = files.get(directory / "launch.json"),
                 started = files.get(directory / "started.json"),
                 ended = files.get(directory / "ended.json");
      if (originals.contains(relative))
        found.insert(relative);
      else
        require(std::string_view(parent) == "processes" &&
                    launch.at("service") == "recovery-tools" &&
                    launch.at("command") == "recovery-verify",
                "post-failure client is not a read-only verifier");
      for (const auto *field : {"id", "image_id"})
        require(started.at(field).is_string() && ended.at(field).is_string(),
                "invalid pre-fault process identity type");
      require(started.at("state").at("StartedAt").is_string() &&
                  ended.at("state").at("StartedAt").is_string(),
              "invalid pre-fault process epoch type");
      require(launch.at("run_id") == files.root.filename().string() &&
                  launch.at("invocation") == directory.filename().string() &&
                  ended.at("id") == started.at("id") &&
                  ended.at("image_id") == started.at("image_id") &&
                  integer(ended.at("restart_count")) ==
                      integer(started.at("restart_count")) &&
                  ended.at("state").at("StartedAt") ==
                      started.at("state").at("StartedAt") &&
                  ended.at("state").at("Running") == false &&
                  integer(ended.at("state").at("Pid")) == 0,
              "pre-fault client identity/fencing differs");
      if (originals.contains(relative) || cutoff.is_null() ||
          integer(launch.at("created_host_ns")) <= integer(cutoff)) {
        json recorded{{"directory", relative},
                      {"service", launch.at("service")}};
        for (const auto *key : {"id", "image_id", "state", "restart_count"})
          recorded[key] = ended.at(key);
        require(ids.insert(string(ended.at("id"))).second,
                "original registry/fence identity set differs");
        fences.push_back(recorded);
        files.tree(directory, files.artifacts);
      }
    }
  }
  require(found == originals, "original registry/fence identity set differs");
  return fences;
}
json audit(Files &files, const json &pins) {
  std::vector<fs::path> selected;
  for (const auto &entry :
       fs::directory_iterator(owned(files.root / "processes", files.root))) {
    const auto launch = files.get(entry.path() / "launch.json");
    if (launch.value("extra", json::object())
            .value("RECOVERY_VERIFICATION_ID", json()) == pins.at("audit_id"))
      selected.push_back(entry.path());
  }
  require(selected.size() == 1, "one exact data audit client required");
  const auto id = string(pins.at("audit_id"));
  const auto directory =
      files.root / "preservation" / ("data-verification-" + id);
  json artifacts = json::object();
  for (const auto &path : std::array<fs::path, 3>{
           directory,
           files.root / ("recovery-" + files.root.filename().string()) /
               "verifications" / id,
           selected.at(0)})
    files.tree(path, artifacts);
  return {{"checksum", hash(artifacts.dump())},
          {"artifacts", artifacts},
          {"directory", files.key(directory)}};
}
} // namespace
json check(const fs::path &path, std::string_view mode, const json &request) {
  Files files(path);
  const auto &pins = request.at("pins");
  if (mode == "audit") {
    const auto result = audit(files, pins);
    files.artifacts = result.at("artifacts");
    files.finish();
    return result;
  }
  const auto cutoff = request.value("cutoff", json());
  if (mode == "clients") {
    const auto originals = request.at("originals").get<std::set<std::string>>();
    const auto fences = clients(files, originals, cutoff);
    files.finish();
    return {{"fences", fences}, {"artifacts", files.artifacts}};
  }
  require(mode == "evidence", "unknown prefault checker mode");
  std::int64_t finished = 0;
  const auto [metadata, original_dirs] = originals(files, pins, finished);
  const auto fences = clients(files, original_dirs, cutoff);
  const auto audited = audit(files, pins);
  require(audited.at("checksum") == pins.at("audit_sha"),
          "known completed audit artifacts changed");
  const auto directory = files.root / string(audited.at("directory"));
  const auto result = files.get(directory / "result.json"),
             invocation = files.get(directory / "invocation.json");
  require(result.at("data_verification_passed") == true &&
              result.at("original_case_passed") == false &&
              result.at("error").is_null() &&
              invocation.at("run_id") == files.root.filename().string() &&
              invocation.at("verification_id") == pins.at("audit_id") &&
              integer(invocation.at("started_ns")) > finished,
          "completed data audit did not qualify");
  require(result.at("reference").at("verification_id") == pins.at("audit_id"),
          "data audit reference differs");
  for (const auto &[name, sha] : audited.at("artifacts").items())
    files.artifacts[name] = sha;
  files.finish();
  return {{"metadata", metadata},
          {"reference", result.at("reference")},
          {"fences", fences},
          {"artifacts", files.artifacts},
          {"audit_started_ns", invocation.at("started_ns")}};
}
} // namespace prefault
