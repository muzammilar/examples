#include "evidence.hpp"
#include <algorithm>
#include <array>
#include <cstdint>
#include <fstream>
#include <iomanip>
#include <limits>
#include <map>
#include <memory>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <regex>
#include <sstream>
#include <stdexcept>
namespace compound {
std::string_view source_sha256() { return EVIDENCE_SOURCE_SHA256; }
namespace {
namespace fs = std::filesystem;
using nlohmann::json;
const std::string run = "2b463a19-1a8c-43bf-b84d-5a0fa03f5836";
const std::string case_sha =
    "607c3d6b3048cd5268c3d3b9ba743575d11d7927262eef354c36adc46d9167c1";
const std::string source_file =
    "preservation/source-aeb9caa3f23e4d99b6fa14de5f47d112/manifest.json";
const std::string source_sha =
    "f2ab00f0e237364e73ae95db19df5ce435f8d83e9622a5844ac03c80e07343d8";
const std::string original_file =
    "preservation/original-artifacts-aeb9caa3f23e4d99b6fa14de5f47d112.json";
const std::string original_sha =
    "938d76ae6c542a349e7d1b2baf184b23fe448620c1c516ffd4079d6f2d7fd22d";
const std::map<std::string, std::set<std::string>> registries{
    {"processes",
     {"08049c398d1e40e9999d4f29e87fa8f1", "114875c68ea94550ae471b9aa408e9e2",
      "478cfc26cec4493d9f0286f4e45d25fe", "665742ad50614943a2c2e98cc78687bb",
      "ad8179b97a2041c8bcd32c431ddfbe84", "c4f71641ea3c473e8e77554c3eb3516b",
      "e79de86d147d4205a8d0161882b45072", "c7128de2a20a4f869a3720e60ddeff9f",
      "56a989f427474facb52695a7900f4fe8", "d4553497d4b94d2f9f309aae251dbf9e",
      "fc746702b07d4cf48ac39767b0a03150", "beae6b2db4cd4d659dbfec770a638842",
      "7c7eaa7ac98e49d1b3f0e841261dd84f"}},
    {"maintenance",
     {"15211c7f17b14154a736edcc5192de9a", "3d03916f185448488f0a4963897cc52e",
      "46c7a012f11c409eb6b4f8dd601a4320", "e48ac9b3da614031b512124f19040890"}}};
// Python preserves this registry's insertion order: processes, then
// maintenance.
const std::array<std::string, 2> registry_order{"processes", "maintenance"};
void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
fs::path owned(const fs::path &path, const fs::path &case_path) {
  const auto absolute = fs::absolute(path).lexically_normal(),
             root = fs::absolute(case_path).lexically_normal();
  const auto relative = absolute.lexically_relative(root);
  require(!relative.empty() && *relative.begin() != "..",
          "evidence escaped case");
  for (auto p = absolute;; p = p.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(p)),
            "symlinked evidence is not accepted");
    if (p == p.root_path())
      break;
  }
  return absolute;
}
std::string string(const json &value) { return value.get<std::string>(); }
std::int64_t integer(const json &value) {
  require(value.is_number_integer() &&
              (!value.is_number_unsigned() ||
               value.get<std::uint64_t>() <= INT64_MAX),
          "expected bounded integer");
  return value.get<std::int64_t>();
}
bool truth(const json &v) {
  if (v.is_null())
    return false;
  if (v.is_boolean())
    return v.get<bool>();
  if (v.is_number())
    return v.get<double>() != 0;
  if (v.is_string())
    return !v.get_ref<const std::string &>().empty();
  return !v.empty();
}
std::string hex(const unsigned char *bytes, unsigned length) {
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < length; ++i)
    out << std::setw(2) << unsigned(bytes[i]);
  return out.str();
}
std::string digest(const fs::path &path, const fs::path &root) {
  const auto p = owned(path, root);
  require(fs::is_regular_file(fs::symlink_status(p)),
          "missing/non-regular evidence file");
  std::ifstream input(p, std::ios::binary);
  require(bool(input), "cannot read evidence file");
  using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
  Context ctx(EVP_MD_CTX_new(), EVP_MD_CTX_free);
  require(ctx && EVP_DigestInit_ex(ctx.get(), EVP_sha256(), nullptr) == 1,
          "SHA initialization failed");
  std::array<char, 65536> block{};
  while (input.read(block.data(), block.size()) || input.gcount())
    require(EVP_DigestUpdate(ctx.get(), block.data(), input.gcount()) == 1,
            "SHA update failed");
  require(input.eof() && !input.bad(), "SHA read failed");
  std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
  unsigned length = 0;
  require(EVP_DigestFinal_ex(ctx.get(), bytes.data(), &length) == 1,
          "SHA failed");
  return hex(bytes.data(), length);
}
std::string hash(const std::string &body) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
  unsigned length = 0;
  require(EVP_Digest(body.data(), body.size(), bytes.data(), &length,
                     EVP_sha256(), nullptr) == 1,
          "SHA failed");
  return hex(bytes.data(), length);
}
std::string bytes(const fs::path &path, const fs::path &root) {
  const auto p = owned(path, root);
  require(fs::is_regular_file(p), "missing/non-regular JSON evidence");
  std::ifstream input(p, std::ios::binary);
  require(bool(input), "cannot read JSON evidence");
  std::string value;
  std::array<char, 65536> block{};
  while (input.read(block.data(), block.size()) || input.gcount()) {
    require(value.size() + static_cast<std::size_t>(input.gcount()) <=
                32 * 1024 * 1024,
            "JSON evidence exceeds 32 MiB");
    value.append(block.data(), static_cast<std::size_t>(input.gcount()));
  }
  require(input.eof() && !input.bad(), "JSON evidence read failed");
  return value;
}
std::string bound_bytes(const fs::path &path, const fs::path &root,
                        const json &files) {
  const auto p = owned(path, root);
  const auto data = bytes(p, root);
  const auto key = p.lexically_relative(root).generic_string();
  require(files.contains(key) && hash(data) == files.at(key).get<std::string>(),
          "evidence changed after inventory");
  return data;
}
json load(const fs::path &path, const fs::path &root, const json &files) {
  return json::parse(bound_bytes(path, root, files));
}
json identity(const json &record) {
  require(integer(record.at("restart_count")) >= 0 &&
              integer(record.at("state").at("Pid")) >= 0 &&
              integer(record.at("state").at("ExitCode")) >= 0,
          "invalid native process identity counters");
  return json::array({record.at("id"), record.at("image_id"),
                      record.at("restart_count"),
                      record.at("state").at("StartedAt")});
}
void fenced(const json &record) {
  const auto &s = record.at("state");
  require(s.at("Running") == false && integer(s.at("Pid")) == 0 &&
              integer(s.at("ExitCode")) >= 0 &&
              !truth(s.value("Paused", json())) &&
              !truth(s.value("Restarting", json())) &&
              !truth(s.value("Dead", json())) &&
              string(s.value("StartedAt", json(""))).starts_with("20") &&
              string(s.value("FinishedAt", json(""))).starts_with("20") &&
              std::regex_match(string(record.at("id")),
                               std::regex("[0-9a-f]{64}")) &&
              std::regex_match(string(record.at("image_id")),
                               std::regex("sha256:[0-9a-f]{64}")),
          "positive stopped-process identity is required");
}
std::int64_t event_time(const fs::path &path, const fs::path &root,
                        const json &files) {
  const auto data = bound_bytes(path, root, files);
  try {
    json values = json::array();
    if (path.extension() == ".jsonl") {
      const auto end = data.rfind('\n');
      if (end == data.npos)
        return 0;
      std::istringstream rows(data.substr(0, end + 1));
      for (std::string row; std::getline(rows, row);)
        values.push_back(json::parse(row));
    } else
      values.push_back(json::parse(data));
    std::int64_t latest = 0;
    for (const auto &value : values)
      if (value.is_object())
        for (const auto key :
             {"started_ns", "ended_ns", "utc_ns", "created_ns"})
          if (value.contains(key) && value.at(key).is_number_integer())
            latest = std::max(latest, integer(value.at(key)));
    return latest;
  } catch (const json::exception &) {
    return 0;
  }
}
} // namespace
json inventory(const fs::path &case_path) {
  require(fs::is_directory(owned(case_path, case_path)),
          "missing case directory");
  json files = json::object();
  for (fs::recursive_directory_iterator entry(case_path), end; entry != end;
       ++entry) {
    const auto relative = entry->path().lexically_relative(case_path);
    if (*relative.begin() == "compound-archives") {
      if (entry->is_directory())
        entry.disable_recursion_pending();
      continue;
    }
    owned(entry->path(), case_path);
    const auto type = entry->symlink_status().type();
    require(type == fs::file_type::directory || type == fs::file_type::regular,
            "unexpected evidence entry type");
    if (type == fs::file_type::regular)
      files[relative.generic_string()] = digest(entry->path(), case_path);
  }
  return files;
}
json seal(const fs::path &case_path, const std::string &relative,
          const std::string &checksum, std::size_t count, const json &files,
          bool source) {
  require(files.contains(relative) && files.at(relative) == checksum,
          "pinned original preservation seal changed");
  const auto path = owned(case_path / relative, case_path);
  const auto body = bytes(path, case_path);
  require(hash(body) == checksum, "pinned original preservation seal changed");
  const auto value = json::parse(body);
  require(value.at("run_id") == run && value.at("files").is_object() &&
              value.at("files").size() == count,
          "original preservation seal identity/set differs");
  for (const auto &[name, entry] : value.at("files").items()) {
    const fs::path local(name);
    require(!local.is_absolute() &&
                std::find(local.begin(), local.end(), "..") == local.end(),
            "sealed evidence path escaped case");
    const auto target =
        owned((source ? path.parent_path() : case_path) / local, case_path);
    const auto key = target.lexically_relative(case_path).generic_string();
    require(files.contains(key) && files.at(key) == entry.at("sha256") &&
                static_cast<std::uint64_t>(integer(entry.at("bytes"))) ==
                    fs::file_size(target),
            "original sealed evidence changed");
  }
  return value;
}
json clients(const fs::path &case_path, const std::set<std::string> &originals,
             const json &files) {
  json result = json::array();
  std::set<std::string> ids;
  for (const auto &parent : registry_order) {
    std::set<std::string> actual;
    for (const auto &p :
         fs::directory_iterator(owned(case_path / parent, case_path)))
      actual.insert(p.path().filename().string());
    require(actual == registries.at(parent),
            "exact 13+4 process registry set changed");
    for (const auto &name : registries.at(parent)) {
      const auto directory = owned(case_path / parent / name, case_path);
      const auto launch = load(directory / "launch.json", case_path, files),
                 started = load(directory / "started.json", case_path, files),
                 ended = load(directory / "ended.json", case_path, files);
      const auto relative = parent + "/" + name;
      fenced(ended);
      require(launch.at("run_id") == run && launch.at("invocation") == name &&
                  identity(started) == identity(ended),
              "registered process identity/fence differs");
      require(originals.contains(relative) ||
                  (parent == "processes" &&
                   launch.at("service") == "recovery-tools" &&
                   launch.at("command") == "recovery-verify"),
              "post-failure actor is not a read-only verifier");
      json record = json::object();
      for (const auto key : {"id", "image_id", "state", "restart_count"})
        record[key] = ended.at(key);
      result.push_back(
          {{"directory", relative}, {"launch", launch}, {"record", record}});
      ids.insert(string(ended.at("id")));
    }
  }
  require(ids.size() == 17, "duplicate process/native container identity");
  return result;
}
json original_evidence(const fs::path &input, const std::string &project) {
  const auto case_path = fs::absolute(input).lexically_normal();
  owned(case_path, case_path);
  require(case_path.filename() == run,
          "only the identified compound failure may be preserved");
  require(!fs::exists(case_path / "result.json") &&
              !fs::exists(case_path / "compactor-evidence.json"),
          "original failed case identity/verdict changed");
  const auto files = inventory(case_path);
  require(files.at("case.json") == case_sha,
          "original failed case identity/verdict changed");
  const auto metadata = load(case_path / "case.json", case_path, files),
             failure = load(case_path / "failure.json", case_path, files);
  require(
      metadata.at("run_id") == run &&
          metadata.at("kind") == "iceberg-compactor-crash" &&
          metadata.at("project") == project && failure.at("passed") == false &&
          failure.value("native_storage_preserved", json()) == true &&
          string(failure.at("error")).find("reader-000") != std::string::npos,
      "not the identified compound operational failure");
  const auto source = seal(case_path, source_file, source_sha, 47, files, true),
             original = seal(case_path, original_file, original_sha, 151, files,
                             false);
  json source_hashes = json::object();
  for (const auto &[name, value] : source.at("files").items())
    source_hashes[name] = value.at("sha256");
  require(source.at("case_sha256") == case_sha &&
              source_hashes == metadata.at("source_sha256"),
          "preserved source does not match original case");
  std::set<std::string> originals;
  for (const auto &[name, unused] : original.at("files").items()) {
    (void)unused;
    if (name.ends_with("/launch.json"))
      originals.insert(fs::path(name).parent_path().generic_string());
  }
  const auto actors = clients(case_path, originals, files);
  const json *reader = nullptr;
  for (const auto &actor : actors)
    if (actor.at("launch").at("role") == "reader-000") {
      reader = &actor;
      break;
    }
  require(reader, "missing reader-000");
  const auto oom = load(case_path /
                            "preservation/storage-oom-before-restart.json",
                        case_path, files),
             restart =
                 load(case_path /
                          "preservation/storage-restarted-retained-volume.json",
                      case_path, files),
             killed = load(case_path / "compactor-after-kill.json", case_path,
                           files);
  require(integer(reader->at("record").at("state").at("ExitCode")) == 2 &&
              oom.at("Id") == metadata.at("storage").at("id") &&
              oom.at("Image") == metadata.at("storage").at("image_id") &&
              truth(oom.at("State").at("OOMKilled")) &&
              integer(oom.at("State").at("ExitCode")) == 137 &&
              !truth(oom.at("State").at("Running")) &&
              integer(oom.at("State").at("Pid")) == 0 &&
              restart.at("Id") == oom.at("Id") &&
              restart.at("Image") == oom.at("Image") &&
              string(restart.at("State").at("StartedAt")) !=
                  string(oom.at("State").at("StartedAt")) &&
              integer(killed.at("state").at("ExitCode")) == 137 &&
              !truth(killed.at("state").at("OOMKilled")),
          "reader abort, separate storage OOM or retained restart evidence "
          "differs");
  for (const auto *observed : {&oom, &restart}) {
    const auto &mounts = observed->at("Mounts");
    require(mounts.is_array() && mounts.size() == 1 &&
                mounts[0].value("Name", json()) ==
                    metadata.at("volume").at("Name") &&
                mounts[0].at("Destination") == "/data" &&
                mounts[0].at("RW") == true,
            "storage failure/restart used different native storage");
  }
  auto latest = integer(metadata.at("created_ns"));
  for (const auto &[name, unused] : files.items()) {
    (void)unused;
    const fs::path p(name);
    if (p.extension() == ".json" || p.extension() == ".jsonl")
      latest = std::max(latest, event_time(case_path / p, case_path, files));
  }
  json failures = json::object();
  for (const auto name :
       {"case.json", "failure.json", "cleanup-errors.json",
        "compactor-after-kill.json",
        "preservation/storage-oom-before-restart.json",
        "preservation/storage-restarted-retained-volume.json"})
    failures[name] = files.at(name);
  return {{"metadata", metadata},
          {"artifacts", files},
          {"original_directories", originals},
          {"clients", actors},
          {"latest_operation_ns", latest},
          {"failure_fingerprint", hash(failures.dump(-1, ' ', true))}};
}
} // namespace compound
