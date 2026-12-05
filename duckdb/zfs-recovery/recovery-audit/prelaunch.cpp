#include "prelaunch.hpp"
#include "prelaunch-pins.hpp"
#include <algorithm>
#include <array>
#include <cerrno>
#include <charconv>
#include <chrono>
#include <fcntl.h>
#include <map>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#include <sys/stat.h>
#include <tuple>
#include <unistd.h>

namespace ducklab {
std::string_view prelaunch_source_sha256() noexcept {
  return DUCKLAB_SOURCE_DIGEST;
}
namespace {
void require(bool condition, const std::string &message) {
  if (!condition)
    throw std::runtime_error(message);
}
const json &pins() {
  static const auto value = json::parse(prelaunch_case_json);
  return value;
}
bool present(const fs::path &path) {
  return fs::exists(fs::symlink_status(path));
}
bool within(const fs::path &path, const fs::path &parent) {
  const auto relative = path.lexically_relative(parent);
  return !relative.empty() && relative != "." && *relative.begin() != "..";
}
fs::path relative_path(const std::string &text) {
  const fs::path path(text);
  require(!text.empty() && text.find('\0') == text.npos && !path.is_absolute(),
          "normalized relative prelaunch evidence required");
  for (const auto &part : path)
    require(part != "." && part != ".." && !part.empty(),
            "prelaunch evidence escapes its owner");
  return path;
}
fs::path physical(const fs::path &path) {
  require(path.is_absolute() && path == path.lexically_normal(),
          "physical prelaunch path required");
  for (auto parent = path;; parent = parent.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(parent)),
            "linked prelaunch evidence");
    if (parent == parent.root_path())
      return path;
  }
}
fs::path absolute_input(const fs::path &path) {
  require(!path.empty(), "normalized prelaunch argument required");
  for (const auto &part : path)
    require(part != "." && part != "..",
            "normalized prelaunch argument required before path traversal");
  return physical(fs::absolute(path));
}
auto stamp(const struct stat &value) {
#ifdef __APPLE__
  return std::tuple(value.st_dev, value.st_ino, value.st_size,
                    value.st_mtimespec.tv_sec, value.st_mtimespec.tv_nsec,
                    value.st_ctimespec.tv_sec, value.st_ctimespec.tv_nsec);
#else
  return std::tuple(value.st_dev, value.st_ino, value.st_size,
                    value.st_mtim.tv_sec, value.st_mtim.tv_nsec,
                    value.st_ctim.tv_sec, value.st_ctim.tv_nsec);
#endif
}
std::string bytes(const fs::path &path) {
  physical(path);
  struct Descriptor {
    int value;
    ~Descriptor() {
      if (value >= 0)
        ::close(value);
    }
  } descriptor{
      ::open(path.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)};
  require(descriptor.value >= 0,
          "cannot open prelaunch evidence: " + path.string());
  struct stat before{}, after{}, named{};
  require(::fstat(descriptor.value, &before) == 0 && S_ISREG(before.st_mode) &&
              before.st_size >= 0 && before.st_size <= 64 * 1024 * 1024,
          "invalid or oversized prelaunch evidence");
  std::string result;
  std::array<char, 65536> buffer{};
  for (;;) {
    const auto count = ::read(descriptor.value, buffer.data(), buffer.size());
    if (count == 0)
      break;
    if (count < 0 && errno == EINTR)
      continue;
    require(count > 0 && result.size() + static_cast<std::size_t>(count) <=
                             static_cast<std::size_t>(before.st_size),
            "prelaunch evidence changed during read");
    result.append(buffer.data(), static_cast<std::size_t>(count));
  }
  require(::fstat(descriptor.value, &after) == 0 &&
              ::lstat(path.c_str(), &named) == 0 &&
              stamp(before) == stamp(after) && stamp(before) == stamp(named) &&
              result.size() == static_cast<std::size_t>(before.st_size),
          "prelaunch evidence identity changed during read");
  return result;
}
json document(const fs::path &path) {
  const auto raw = bytes(path);
  require(raw.find('\0') == raw.npos, "NUL in prelaunch JSON");
  return json::parse(raw);
}
std::string digest(const fs::path &path) {
  physical(path);
  struct Descriptor {
    int value;
    ~Descriptor() {
      if (value >= 0)
        ::close(value);
    }
  } file{::open(path.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)};
  require(file.value >= 0, "cannot open prelaunch hash input");
  struct stat before{}, after{}, named{};
  require(::fstat(file.value, &before) == 0 && S_ISREG(before.st_mode) &&
              before.st_size >= 0 &&
              static_cast<std::uint64_t>(before.st_size) <=
                  8ULL * 1024 * 1024 * 1024,
          "invalid or oversized prelaunch hash input");
  const auto value =
      sha256_descriptor(file.value, static_cast<std::uint64_t>(before.st_size));
  require(::fstat(file.value, &after) == 0 &&
              ::lstat(path.c_str(), &named) == 0 &&
              stamp(before) == stamp(after) && stamp(before) == stamp(named),
          "prelaunch hash input identity changed");
  return value;
}

bool hex(const std::string &value, std::size_t size) {
  return value.size() == size &&
         value.find_first_not_of("0123456789abcdef") == value.npos;
}
std::string guid(const std::string &value) {
  std::uint64_t parsed{};
  const auto [end, error] =
      std::from_chars(value.data(), value.data() + value.size(), parsed);
  require(error == std::errc{} && end == value.data() + value.size() &&
              parsed != 0 && std::to_string(parsed) == value,
          "invalid native dataset GUID");
  return value;
}
std::vector<std::string> fields(const std::string &line, char delimiter) {
  std::vector<std::string> result;
  std::istringstream input(line);
  for (std::string part; std::getline(input, part, delimiter);)
    result.push_back(part);
  return result;
}
fs::path case_path() { return relative_path(pins().at("case")); }
fs::path suite_path() { return relative_path(pins().at("suite")); }
fs::path base_path() { return case_path().parent_path().parent_path(); }
fs::path disposition_path() {
  return base_path() / "prelaunch-dispositions" / case_path().filename();
}
void inventory(const fs::path &owner, const fs::path &directory, json &result) {
  physical(directory);
  require(fs::is_directory(directory), "prelaunch inventory directory missing");
  for (const auto &entry : fs::directory_iterator(directory)) {
    require(!entry.is_symlink(), "linked prelaunch inventory entry");
    if (entry.is_directory())
      inventory(owner, entry.path(), result);
    else {
      require(entry.is_regular_file(), "unexpected prelaunch evidence type");
      result[entry.path().lexically_relative(owner).generic_string()] =
          digest(entry.path());
    }
  }
}
void verification_tools(const json &tools) {
  require(tools.is_object() && tools.size() == 2 &&
              std::regex_match(tools.at("id").get<std::string>(),
                               std::regex("sha256:[0-9a-f]{64}")) &&
              tools.at("source_sha256") ==
                  pins().at("verification_helper_sha256"),
          "capture-producing immutable image/helper source proof differs");
}
void original_evidence(const fs::path &owner, const json &candidate) {
  require(candidate.at("status") == "failed-before-launch-candidate" &&
              candidate.at("passed") == false &&
              candidate.at("requires_authority_review") == true &&
              candidate.at("case") == pins().at("case") &&
              candidate.at("suite") == pins().at("suite") &&
              candidate.at("original_sha256") == pins().at("raw_sha256") &&
              candidate.at("original_source_sha256") ==
                  pins().at("source_sha256") &&
              candidate.at("source_checkpoint_scope") ==
                  pins().at("source_checkpoint_scope") &&
              candidate.at("source_checkpoint") == "afeb7aa" &&
              pins().at("source_checkpoint") == "afeb7aa" &&
              candidate.at("intended_dataset_guid") ==
                  pins().at("disk_test").at("dataset_guid") &&
              candidate.at("disk_test_sha256") ==
                  pins().at("disk_test").at("sha256"),
          "not the explicitly bound failed-before-launch candidate");
  json actual = json::object();
  inventory(owner, owner / case_path(), actual);
  inventory(owner, owner / suite_path(), actual);
  require(actual == pins().at("raw_sha256"),
          "prelaunch failure has added/changed evidence, ACKs or launch "
          "obligations");
  const auto &observation = candidate.at("observations");
  verification_tools(observation.at("tools_image"));
  const auto source = owner / relative_path(observation.at("source_archive"));
  for (const auto &[name, expected] : pins().at("source_sha256").items())
    require(digest(source / relative_path(name)) == expected.get<std::string>(),
            "original prelaunch source changed: " + name);
  const auto config = document(owner / case_path() / "config.json");
  require(config.at("source_sha256") == pins().at("source_sha256") &&
              config.at("table") == "live_" + case_path().filename().string(),
          "prelaunch configuration/source roster differs");
  const auto disk = owner / relative_path(pins().at("disk_test").at("path"));
  require(digest(disk) ==
                  pins().at("disk_test").at("sha256").get<std::string>() &&
              document(disk).at("dataset_guid") ==
                  pins().at("disk_test").at("dataset_guid"),
          "original intended disk generation changed");
  require(
      observation.at("endpoint").get<std::string>().starts_with("unix:///") &&
          !observation.at("daemon_id").get<std::string>().empty() &&
          observation.at("fixture").is_object() &&
          !observation.at("fixture").empty() &&
          observation.at("observed_utc_ns").is_number_unsigned() &&
          observation.at("observed_utc_ns") > 0,
      "prelaunch observation has no local fixture identity");
  const auto &controller = observation.at("controller");
  require(controller.at("lookup_exit_code") == 0 &&
              controller.at("lookup_complete") == true &&
              controller.at("all_ids") == json::array() &&
              controller.at("name") == "duckdb-zfs-recovery-live-" +
                                           case_path().filename().string() &&
              controller.at("daemon_id") == observation.at("daemon_id") &&
              controller.at("fixture") == observation.at("fixture"),
          "prelaunch controller absence is not established");
  const auto &old = observation.at("old_primary");
  require(hex(old.at("id"), 64), "invalid old-primary container identity");
  if (old.at("mode") == "stopped-vm")
    require(old.at("running") == false && old.at("pid") == 0,
            "old primary VM remains active");
  else {
    require(old.at("mode") == "running-vm" && old.at("running") == true &&
                old.at("main_pid") == "0" && old.at("service") == "inactive" &&
                old.at("processes").at("healthy_proc_listing") == true &&
                old.at("processes").at("helpers") == json::array() &&
                old.at("processes").at("servers") == json::array(),
            "old-primary server/helper closure is unproven");
  }
}
} // namespace

namespace prelaunch_detail {
void catalogue(const json &value, const std::set<std::string> &expected) {
  require(value.is_object() && value.size() == 9 && value.at("format") == 1 &&
              value.at("database") == "events" && value.at("tables").is_array(),
          "unsupported verification catalogue metadata");
  for (const auto kind :
       {"schemas", "views", "sequences", "functions", "types"})
    require(value.at(kind) == json::array(),
            "unsupported persisted non-table catalogue objects");
  std::set<std::string> actual;
  for (const auto &row : value.at("tables"))
    require(row.is_array() && row.size() == 2 && row[0] == "main" &&
                row[1].is_string() &&
                actual.insert(row[1].get<std::string>()).second,
            "foreign, repeated or non-main persisted table");
  require(
      actual == expected && value.at("empty") == expected.empty(),
      "complete native catalogue differs from independently witnessed tables");
}
// The live Rust manager invokes body replay first, then collects this short
// observation lease. This checker only validates that supported call path; it
// neither collects runtime state itself nor authorizes resource deletion.
void current_runtime(const fs::path &owner, const json &receipt,
                     const json &observed) {
  const auto now = static_cast<std::uint64_t>(
      std::chrono::duration_cast<std::chrono::nanoseconds>(
          std::chrono::system_clock::now().time_since_epoch())
          .count());
  constexpr std::uint64_t second = 1000000000;
  const auto timestamp = observed.at("observed_utc_ns").get<std::uint64_t>();
  require(timestamp >= receipt.at("observed_utc_ns").get<std::uint64_t>() &&
              timestamp <= now + second &&
              (timestamp >= now || now - timestamp <= 60 * second),
          "stale or future prelaunch runtime observation");
  const auto &session = observed.at("management_session");
  require(session.at("path") == "results/host-archive-session.json" &&
              session.at("pid").get<pid_t>() == ::getppid() &&
              std::regex_match(
                  session.at("nonce").get<std::string>(),
                  std::regex("duckdb-zfs-recovery-archive-[0-9a-f]{32}")),
          "prelaunch runtime is not from the current parent session");
  const auto lease_path = owner / "results/host-archive-session.json";
  physical(lease_path);
  struct stat identity{};
  require(::lstat(lease_path.c_str(), &identity) == 0 &&
              S_ISREG(identity.st_mode) && identity.st_uid == ::getuid() &&
              identity.st_nlink == 1 && (identity.st_mode & 0777) == 0600,
          "private prelaunch management lease required");
  const auto lease = document(lease_path);
  struct stat retained{};
  require(::lstat(lease_path.c_str(), &retained) == 0 &&
              stamp(identity) == stamp(retained) &&
              retained.st_uid == identity.st_uid &&
              retained.st_mode == identity.st_mode && retained.st_nlink == 1,
          "prelaunch management lease changed during admission");
  const auto &replay = observed.at("archive_replay");
  require(lease.at("controller_pid") == session.at("pid") &&
              lease.at("nonce") == session.at("nonce") &&
              hex(lease.at("source_sha256"), 64) &&
              lease.at("source_sha256") ==
                  observed.at("collector_source_sha256") &&
              lease.at("audit_source_sha256") == prelaunch_source_sha256() &&
              lease.at("audit_source_sha256") == replay.at("source_sha256") &&
              hex(lease.at("audit_binary_sha256"), 64) &&
              lease.at("audit_binary_sha256") == replay.at("binary_sha256"),
          "prelaunch collector/replay identity differs from owned lease");
  const auto start = replay.at("start_utc_ns").get<std::uint64_t>();
  const auto end = replay.at("end_utc_ns").get<std::uint64_t>();
  require(
      start > 0 && start < end && end <= timestamp &&
          replay.at("archive") == receipt.at("archive").at("path") &&
          replay.at("result_sha256") ==
              receipt.at("archive").at("result_sha256") &&
          replay.at("reply") ==
              json({{"passed", true},
                    {"scope", "Offline replay only; no native fencing, fixture "
                              "registration or teardown authorization."},
                    {"source_sha256", prelaunch_source_sha256()}}),
      "actual successful body replay must precede fresh runtime collection");
  require(
      observed.at("owner") == owner.generic_string() &&
          observed.at("endpoint") == receipt.at("endpoint") &&
          observed.at("daemon_id") == receipt.at("daemon_id") &&
          observed.at("volumes") == receipt.at("volumes"),
      "fresh runtime/fixture differs from final failed-prelaunch disposition");
  require(observed.at("tools_image") == receipt.at("tools_image"),
          "fresh capture image differs from reviewed final disposition");
  verify_prelaunch_fences(observed.at("native_fences"));
}
std::string capture(const fs::path &archive, const std::string &stem,
                    const std::string &node, const std::string &command,
                    const json &native_argv) {
  require(std::regex_match(stem, std::regex("native-ssh-[A-Za-z0-9-]+")),
          "invalid native capture identity");
  const auto metadata = document(archive / (stem + ".json"));
  require(metadata.at("returncode") == 0 && metadata.at("timed_out") == false &&
              metadata.at("node") == node &&
              metadata.at("ssh_command") == command &&
              metadata.at("native_argv") == native_argv &&
              metadata.at("utc_ns").is_number_unsigned() &&
              metadata.at("utc_ns") > 0 &&
              metadata.at("stdout_file") == stem + ".stdout" &&
              metadata.at("stderr_file") == stem + ".stderr",
          "native helper/metadata capture provenance differs");
  const auto started = document(archive / "started.json").at("utc_ns");
  require(started.is_number_unsigned() && started > 0 &&
              metadata.at("utc_ns") > started,
          "native capture predates this archive attempt");
  const auto output = bytes(archive / (stem + ".stdout"));
  const auto error = bytes(archive / (stem + ".stderr"));
  require(digest(archive / (stem + ".stdout")) ==
                  metadata.at("stdout_sha256").get<std::string>() &&
              digest(archive / (stem + ".stderr")) ==
                  metadata.at("stderr_sha256").get<std::string>() &&
              error.empty(),
          "failed, changed or truncated native SSH capture");
  return output;
}
void properties(const std::string &raw, const std::string &dataset,
                const std::string &snapshot, const std::string &clone,
                const std::string &expected_guid) {
  std::map<std::pair<std::string, std::string>, std::string> values;
  std::istringstream rows(raw);
  for (std::string line; std::getline(rows, line);) {
    const auto row = fields(line, '\t');
    require(row.size() == 3 &&
                (row[0] == dataset || row[0] == snapshot || row[0] == clone) &&
                (row[1] == "guid" || row[1] == "origin" ||
                 row[1] == "readonly" || row[1] == "mountpoint" ||
                 row[1] == "mounted") &&
                values.emplace(std::make_pair(row[0], row[1]), row[2]).second,
            "incomplete, repeated or foreign native clone properties");
  }
  require(values.size() == 15 &&
              guid(values.at({dataset, "guid"})) == expected_guid &&
              guid(values.at({snapshot, "guid"})) != expected_guid &&
              guid(values.at({clone, "guid"})) != expected_guid &&
              values.at({snapshot, "guid"}) != values.at({clone, "guid"}) &&
              values.at({clone, "origin"}) == snapshot &&
              values.at({clone, "readonly"}) == "on" &&
              values.at({clone, "mounted"}) == "yes" &&
              values.at({clone, "mountpoint"}) ==
                  "/srv/ducklab/" + clone.substr(8),
          "native source GUID, snapshot or read-only clone lineage differs");
}
} // namespace prelaunch_detail

namespace {
std::string trim(const std::string &value) {
  const auto first = value.find_first_not_of(" \t\r\n");
  if (first == value.npos)
    return {};
  return value.substr(first, value.find_last_not_of(" \t\r\n") - first + 1);
}
bool source_dataset(const std::string &name) {
  return name == "ducklab/data" ||
         std::regex_match(name,
                          std::regex("ducklab/retained-data-[A-Za-z0-9-]+"));
}
std::string joined(const json &arguments) {
  std::string command;
  require(arguments.is_array() && !arguments.empty(), "native argv missing");
  for (const auto &argument : arguments) {
    const auto word = argument.get<std::string>();
    require(!word.empty() &&
                std::regex_match(word, std::regex("[A-Za-z0-9_./,@%+=:-]+")),
            "unexpected native helper argument");
    command += (command.empty() ? "" : " ") + word;
  }
  return command;
}
std::set<std::string> table_set(const json &tables) {
  require(tables.is_array(), "native table inventory missing");
  std::set<std::string> result;
  for (const auto &value : tables) {
    const auto table = value.get<std::string>();
    require(std::regex_match(table, std::regex("events|live_[0-9a-f]{32}")) &&
                result.insert(table).second,
            "unknown or repeated native table");
  }
  return result;
}
std::map<std::string, std::string> native_datasets(const fs::path &archive,
                                                   const json &result) {
  const auto raw = prelaunch_detail::capture(
      archive, "native-ssh-dataset-guids", "primary",
      "zfs get -Hpr -o name,value guid ducklab", nullptr);
  std::map<std::string, std::string> all, selected;
  std::istringstream rows(raw);
  for (std::string line; std::getline(rows, line);) {
    const auto row = fields(line, '\t');
    require(row.size() == 2 && row[0].starts_with("ducklab") &&
                all.emplace(row[0], guid(row[1])).second,
            "missing, repeated or malformed native GUID inventory");
    if (source_dataset(row[0]))
      selected.emplace(row[0], row[1]);
  }
  require(!selected.empty() &&
              json(selected) == result.at("dataset_guid_by_name"),
          "declared dataset GUID map differs from captured native reply");
  return selected;
}
struct NativeInventory {
  std::map<std::string, std::pair<std::string, std::string>> datasets;
  std::set<std::string> files;
  std::set<std::string> mounted;
};
NativeInventory parse_inventory(const std::string &raw) {
  NativeInventory inventory;
  std::istringstream rows(raw);
  for (std::string line; std::getline(rows, line);) {
    if (line.starts_with("/srv/ducklab/")) {
      require((line.ends_with("/events.duckdb") ||
               line.ends_with("/events.duckdb.wal")) &&
                  line.find("/../") == line.npos &&
                  inventory.files.insert(line).second,
              "foreign or repeated native database path");
    } else {
      const auto row = fields(line, '\t');
      require(row.size() == 5 && row[0].starts_with("ducklab") &&
                  (row[4] == "yes" || row[4] == "no") &&
                  inventory.datasets
                      .emplace(row[0], std::make_pair(guid(row[1]), row[3]))
                      .second,
              "incomplete or repeated native generation inventory");
      if (row[4] == "yes")
        inventory.mounted.insert(row[0]);
      std::uint64_t used{};
      const auto [end, error] =
          std::from_chars(row[2].data(), row[2].data() + row[2].size(), used);
      require(error == std::errc{} && end == row[2].data() + row[2].size(),
              "invalid native generation byte count");
    }
  }
  require(inventory.datasets.contains("ducklab/data"),
          "native data generation missing");
  return inventory;
}
NativeInventory generation_inventory(const fs::path &archive,
                                     const json &result,
                                     const std::string &node) {
  const std::string command =
      "zfs list -Hp -o name,guid,used,mountpoint,mounted -r ducklab; find "
      "/srv/ducklab -name events.duckdb -o -name events.duckdb.wal";
  const auto raw = prelaunch_detail::capture(
      archive, "native-ssh-generation-inventory-" + node, node, command,
      nullptr);
  require(trim(raw) == result.at("all_native_generation_inventory")
                           .at(node)
                           .get<std::string>(),
          "declared generation inventory differs from captured native reply");
  return parse_inventory(raw);
}

json capture_hashes(const fs::path &owner, const fs::path &archive) {
  json result = json::object();
  for (const auto &entry : fs::directory_iterator(archive)) {
    const auto name = entry.path().filename().string();
    if (!name.starts_with("native-ssh-"))
      continue;
    require(std::regex_match(
                name,
                std::regex("native-ssh-[A-Za-z0-9-]+[.](json|stdout|stderr)")),
            "unexpected native capture artifact");
    result[entry.path().lexically_relative(owner).generic_string()] =
        digest(entry.path());
  }
  require(!result.empty(), "native response captures missing");
  return result;
}
json replay_evidence(const fs::path &owner, const fs::path &archive) {
  json hashes = json::object();
  for (const auto &entry : fs::recursive_directory_iterator(archive)) {
    require(!entry.is_symlink(), "linked archive replay evidence");
    if (entry.is_directory())
      continue;
    hashes[entry.path().lexically_relative(owner).generic_string()] =
        digest(entry.path());
  }
  const auto witnesses = witness_hashes(owner / base_path());
  require(document(archive / "result.json").at("history_sha256") == witnesses,
          "archive witnesses changed after body replay");
  for (const auto &[name, expected] : witnesses.items()) {
    const auto path = owner / base_path() / relative_path(name);
    const auto value = digest(path);
    require(value == expected.get<std::string>(),
            "witness changed while binding body replay");
    hashes[path.lexically_relative(owner).generic_string()] = value;
  }
  return hashes;
}
void native_binding(const fs::path &owner, const fs::path &archive,
                    const json &result) {
  const auto tools = document(owner / disposition_path() / "candidate.json")
                         .at("observations")
                         .at("tools_image");
  verification_tools(tools);
  require(
      document(archive / "started.json").at("producer_image") == tools,
      "archive producer image differs from reviewed candidate capture source");
  const auto datasets = native_datasets(archive, result);
  const auto primary = generation_inventory(archive, result, "primary");
  const auto standby = generation_inventory(archive, result, "standby");
  prelaunch_detail::source_inventory(
      json(datasets),
      result.at("all_native_generation_inventory").at("primary"));
  for (const auto &file : standby.files)
    require(file.find("/retained-data-") == file.npos,
            "unwitnessed retained standby database");
  std::map<std::string, std::set<std::string>> expected;
  std::map<std::string, std::pair<std::string, std::string>> logical;
  const auto base = owner / base_path();
  for (const auto &entry : fs::directory_iterator(base / "live")) {
    const auto generation = entry.path() / "generation.json";
    if (!present(generation))
      continue;
    const auto name = entry.path().filename().string();
    require(hex(name, 32), "invalid independently witnessed live case");
    const auto value =
        document(generation).at("dataset_guid").get<std::string>();
    std::vector<std::string> matches;
    for (const auto &[dataset, candidate] : datasets)
      if (candidate == value)
        matches.push_back(dataset);
    require(matches.size() == 1,
            "witnessed generation is missing or ambiguous");
    const auto table =
        document(entry.path() / "config.json").at("table").get<std::string>();
    require(table == "live_" + name, "historical table identity differs");
    expected[matches.front()].insert(table);
    logical.emplace(name, std::make_pair(matches.front(), table));
  }
  const auto intended_guid =
      pins().at("disk_test").at("dataset_guid").get<std::string>();
  std::vector<std::string> intended;
  for (const auto &[dataset, value] : datasets) {
    require(primary.datasets.contains(dataset) &&
                primary.datasets.at(dataset).first == value,
            "GUID and complete native generation inventories disagree");
    if (value == intended_guid)
      intended.push_back(dataset);
  }
  require(intended.size() == 1 && intended.front() != "ducklab/data",
          "one distinct retained intended generation is required");
  expected[intended.front()].insert("events");
  expected["ducklab/data"].insert("events");
  logical.emplace("legacy-disk", std::make_pair(intended.front(), "events"));
  logical.emplace("fenced-primary-source",
                  std::make_pair("ducklab/data", "events"));
  for (const auto &file : primary.files) {
    bool known = std::regex_match(
        file, std::regex(
                  "/srv/ducklab/verify-[0-9a-f]{32}/events[.]duckdb([.]wal)?"));
    for (const auto &[dataset, value] : datasets) {
      (void)value;
      const auto &mount = primary.datasets.at(dataset).second;
      known |= file == mount + "/events.duckdb" ||
               file == mount + "/events.duckdb.wal";
    }
    require(known,
            "unwitnessed native database outside inventoried generations");
  }
  std::map<std::string, std::size_t> seen;
  std::map<std::string, std::set<std::string>> csv_bindings;
  std::set<std::string> tokens;
  require(result.at("native").is_array(), "native clone records missing");
  for (const auto &record : result.at("native")) {
    const auto dataset = record.at("dataset").get<std::string>();
    require(datasets.contains(dataset), "foreign native source generation");
    ++seen[dataset];
    if (record.value("database", "") == "absent") {
      require(dataset != intended.front() && dataset != "ducklab/data" &&
                  expected[dataset].empty(),
              "an independently witnessed database cannot be absent");
      prelaunch_detail::source_inventory(
          json(datasets),
          result.at("all_native_generation_inventory").at("primary"), dataset);
      continue;
    }
    prelaunch_detail::recovered_generation(
        result.at("all_native_generation_inventory").at("primary"), dataset);
    const auto clone = record.at("read_only_clone").get<std::string>();
    require(clone.starts_with("ducklab/verify-") && hex(clone.substr(15), 32),
            "invalid native verification clone");
    const auto token = clone.substr(15);
    require(tokens.insert(token).second &&
                record.at("snapshot") == dataset + "@verify-" + token,
            "repeated native clone or snapshot lineage mismatch");
    const auto snapshot = record.at("snapshot").get<std::string>();
    const auto properties_command = "zfs get -Hp -o name,property,value "
                                    "guid,origin,readonly,mountpoint,mounted " +
                                    dataset + " " + snapshot + " " + clone;
    prelaunch_detail::properties(
        prelaunch_detail::capture(archive,
                                  "native-ssh-" + token + "-properties",
                                  "primary", properties_command, nullptr),
        dataset, snapshot, clone, datasets.at(dataset));
    const std::string helper =
        "/tmp/ducklab-archive-" + token + "/archive_guest.py";
    const std::string database =
        "/srv/ducklab/verify-" + token + "/events.duckdb";
    const std::string output = "/tmp/ducklab-export-" + token;
    json sources = {
        {"archive_guest.py",
         pins().at("verification_helper_sha256").at("archive_guest.py")},
        {"export_csv.py",
         pins().at("verification_helper_sha256").at("export_csv.py")}};
    const auto properties_time =
        document(archive / ("native-ssh-" + token + "-properties.json"))
            .at("utc_ns");
    json recovery_time;
    for (const auto mode : {"recover", "export"}) {
      const auto stem = "native-ssh-" + token + "-" + mode;
      const auto metadata = document(archive / (stem + ".json"));
      const auto arguments = metadata.at("native_argv");
      require(arguments.is_array() && arguments.size() >= 5 &&
                  arguments[0] == "/opt/venv/bin/python" &&
                  arguments[1] == helper && arguments[2] == mode &&
                  arguments[3] == database && arguments[4] == output,
              "native helper argv does not address the witnessed clone");
      json requested = json::array();
      for (std::size_t index = 5; index < arguments.size(); ++index)
        requested.push_back(arguments[index]);
      require((std::string_view(mode) == "recover" && requested.empty()) ||
                  (std::string_view(mode) == "export" &&
                   table_set(requested) == expected[dataset]),
              "native export request table set differs");
      const auto observation = json::parse(prelaunch_detail::capture(
          archive, stem, "primary", joined(arguments), arguments));
      prelaunch_detail::catalogue(observation.at("catalogue"),
                                  expected[dataset]);
      if (std::string_view(mode) == "export")
        require(observation.at("catalogue") ==
                    record.at("native_recovery").at("catalogue"),
                "verification catalogue changed between recovery and read-only "
                "export");
      require(observation == record.at(std::string("native_") +
                                       (std::string_view(mode) == "recover"
                                            ? "recovery"
                                            : "export")) &&
                  observation.at("mode") == mode &&
                  observation.at("duckdb_version") == "1.5.5" &&
                  observation.at("source_sha256") == sources &&
                  table_set(observation.at("tables")) == expected[dataset] &&
                  !table_set(observation.at("tables"))
                       .contains("live_" + case_path().filename().string()),
              "actual native inventory/helper/version differs or contains the "
              "orphan table");
      const auto job =
          document(archive / ("native-job-" + token + "-" + mode + ".json"));
      require(job.at("argv") == arguments &&
                  job.at("utc_ns").is_number_unsigned() &&
                  job.at("utc_ns") > 0 &&
                  job.at("utc_ns") < metadata.at("utc_ns"),
              "native job intent differs from successful response capture");
      if (std::string_view(mode) == "recover") {
        recovery_time = metadata.at("utc_ns");
        require(recovery_time < properties_time,
                "read-only clone properties were captured before recovery "
                "completed");
      } else {
        require(recovery_time < properties_time &&
                    properties_time < job.at("utc_ns"),
                "native export did not follow completed recovery and read-only "
                "lineage proof");
      }
    }
    for (const auto &[name, binding] : logical)
      if (binding.first == dataset)
        csv_bindings[name].insert(token + "/" + binding.second + ".csv");
  }
  for (const auto &[dataset, value] : datasets) {
    (void)value;
    require(seen.contains(dataset) && seen.at(dataset) == 1,
            "missing or repeated native source-generation record");
  }
  require(seen.at(intended.front()) == 1,
          "intended native generation is ambiguous");
  for (const auto &[name, binding] : csv_bindings)
    require(
        binding.contains(result.at("csv_files").at(name).get<std::string>()),
        "body export is not bound to its captured native clone");
}
fs::path owner_for_archive(const fs::path &requested) {
  const auto archive = absolute_input(requested);
  auto owner = archive.parent_path();
  for (const auto &part : base_path()) {
    (void)part;
    owner = owner.parent_path();
  }
  require(owner / base_path() == archive.parent_path(),
          "prelaunch archive belongs to another result base");
  physical(owner);
  return owner;
}
} // namespace

namespace prelaunch_detail {
void source_inventory(const json &guid_map, const std::string &raw,
                      const std::string &absent) {
  const auto inventory = parse_inventory(raw);
  std::map<std::string, std::string> sources;
  for (const auto &[name, value] : inventory.datasets) {
    if (!source_dataset(name))
      continue;
    require(
        value.second == "/srv/ducklab/" + name.substr(8),
        "source generation is mounted outside the captured inspection tree");
    sources.emplace(name, value.first);
  }
  require(
      json(sources) == guid_map,
      "captured GUID map omits a source generation from the full native list");
  if (!absent.empty()) {
    require(sources.contains(absent),
            "absent native source is not inventoried");
    const auto mount = inventory.datasets.at(absent).second;
    require(
        inventory.mounted.contains(absent) &&
            !inventory.files.contains(mount + "/events.duckdb") &&
            !inventory.files.contains(mount + "/events.duckdb.wal"),
        "native database absence is not established on a mounted generation");
  }
}
void recovered_generation(const std::string &raw, const std::string &dataset) {
  const auto inventory = parse_inventory(raw);
  require(source_dataset(dataset) && inventory.datasets.contains(dataset),
          "recovery source is not inventoried");
  const auto mount = inventory.datasets.at(dataset).second;
  require(inventory.mounted.contains(dataset) &&
              inventory.files.contains(mount + "/events.duckdb"),
          "native recovery requires an original mounted base database; "
          "WAL-only or missing-base sources are not empty databases");
}
} // namespace prelaunch_detail

namespace {
void witness_tree(const fs::path &directory) {
  physical(directory);
  require(fs::is_directory(directory), "owned prelaunch witness tree required");
  for (const auto &entry : fs::recursive_directory_iterator(directory)) {
    const auto kind = entry.symlink_status();
    require(!fs::is_symlink(kind) &&
                (fs::is_directory(kind) || fs::is_regular_file(kind)),
            "linked or special prelaunch witness evidence");
  }
}
} // namespace

void prelaunch_archive_guard(const fs::path &archive) {
  // Admit lexical ancestry before normalization can erase a linked parent/.. .
  for (const auto &part : archive) {
    if (part != base_path().filename())
      continue;
    const auto base = absolute_input(archive).parent_path();
    if (base.filename() == base_path().filename() &&
        base.parent_path().filename() == "results")
      witness_tree(base);
    return;
  }
}

bool prelaunch_archive_case(const fs::path &requested,
                            const fs::path &directory,
                            const json &archive_result) {
  if (directory.filename() != case_path().filename())
    return false;
  const auto owner = owner_for_archive(requested);
  require(absolute_input(directory) == owner / case_path(),
          "prelaunch case moved outside its original fixture");
  const auto archive = physical(absolute_input(requested));
  require(archive.filename().string().starts_with("archive-verification-"),
          "expected an actual all-history archive");
  const auto candidate =
      document(owner / disposition_path() / "candidate.json");
  original_evidence(owner, candidate);
  require(candidate.at("observations").at("observed_utc_ns") <
              document(archive / "started.json").at("utc_ns"),
          "archive predates preparation of the fixed prelaunch candidate");
  native_binding(owner, archive, archive_result);
  return true;
}

namespace {
fs::path owned_reference(const fs::path &owner, const json &value) {
  const auto path = owner / relative_path(value.get<std::string>());
  require(within(path, owner / "results"),
          "prelaunch reference escapes owned results");
  return physical(path);
}
json final_metadata(const fs::path &owner, const fs::path &path) {
  const auto receipt = document(path);
  const auto candidate_path = owner / disposition_path() / "candidate.json";
  require(receipt.at("status") == "failed-before-launch" &&
              receipt.at("passed") == false &&
              receipt.at("owner") == owner.generic_string() &&
              receipt.at("case") == pins().at("case") &&
              receipt.at("suite") == pins().at("suite") &&
              receipt.at("source_checkpoint_scope") ==
                  pins().at("source_checkpoint_scope") &&
              receipt.at("source_checkpoint") == "afeb7aa" &&
              receipt.at("original_sha256") == pins().at("raw_sha256") &&
              receipt.at("original_source_sha256") ==
                  pins().at("source_sha256") &&
              receipt.at("disk_test_sha256") ==
                  pins().at("disk_test").at("sha256") &&
              receipt.at("intended_dataset_guid") ==
                  pins().at("disk_test").at("dataset_guid") &&
              receipt.at("observed_utc_ns").is_number_unsigned() &&
              receipt.at("observed_utc_ns") > 0 &&
              owned_reference(owner, receipt.at("candidate").at("path")) ==
                  candidate_path &&
              digest(candidate_path) ==
                  receipt.at("candidate").at("sha256").get<std::string>(),
          "invalid or copied final failed-prelaunch disposition");
  const auto candidate = document(candidate_path);
  original_evidence(owner, candidate);
  const auto &observation = candidate.at("observations");
  require(receipt.at("source_archive") == observation.at("source_archive") &&
              receipt.at("endpoint") == observation.at("endpoint") &&
              receipt.at("daemon_id") == observation.at("daemon_id") &&
              receipt.at("volumes") == observation.at("fixture") &&
              receipt.at("observed_utc_ns") >=
                  observation.at("observed_utc_ns"),
          "final disposition differs from admitted original fixture");
  require(receipt.at("tools_image") == observation.at("tools_image"),
          "final capture image differs from reviewed candidate");
  const auto &volumes = receipt.at("volumes");
  require(volumes.is_object() && volumes.size() == 2,
          "complete fixture volumes required");
  for (const auto role : {"primary", "standby"}) {
    const auto &volume = volumes.at(role);
    require(
        volume.at("Name") == std::string("duckdb-zfs-recovery_") + role &&
            !volume.at("CreatedAt").get<std::string>().empty() &&
            fs::path(volume.at("Mountpoint").get<std::string>()).is_absolute(),
        "final disposition has an incomplete fixture identity");
  }
  const auto archive = owned_reference(owner, receipt.at("archive").at("path"));
  require(
      archive.parent_path() == owner / base_path() &&
          std::regex_match(archive.filename().string(),
                           std::regex("archive-verification-[0-9a-f]{32}")) &&
          digest(archive / "result.json") ==
              receipt.at("archive").at("result_sha256").get<std::string>() &&
          capture_hashes(owner, archive) == receipt.at("native_capture_sha256"),
      "final prelaunch archive or native capture bytes changed");
  for (const auto &entry : fs::directory_iterator(archive)) {
    const auto name = entry.path().filename().string();
    if (name.starts_with("native-ssh-") && name.ends_with(".json"))
      require(receipt.at("observed_utc_ns") >=
                  document(entry.path()).at("utc_ns"),
              "final disposition predates native archive captures");
  }
  const auto &registrations = receipt.at("registrations");
  require(registrations.is_array() && !registrations.empty() &&
              receipt.at("registration_sha256").is_object(),
          "original pre-mutation fixture registration required");
  std::set<std::string> declared;
  for (const auto &value : registrations) {
    const auto name = value.get<std::string>();
    const auto registration = owned_reference(owner, value);
    require(
        registration.parent_path() == owner / "results" &&
            std::regex_match(
                registration.filename().string(),
                std::regex("fixture-registration-[0-9a-f]{32}[.]json")) &&
            declared.insert(name).second &&
            digest(registration) ==
                receipt.at("registration_sha256").at(name).get<std::string>(),
        "changed, foreign or repeated fixture registration");
    const auto data = document(registration);
    require(data.at("volumes") == volumes &&
                data.at("results_base") == base_path().generic_string(),
            "prelaunch fixture differs from original registration");
  }
  require(declared.size() == receipt.at("registration_sha256").size(),
          "fixture registration hash inventory differs");
  std::set<std::string> observed;
  for (const auto &entry : fs::directory_iterator(owner / "results")) {
    if (!std::regex_match(
            entry.path().filename().string(),
            std::regex("fixture-registration-[0-9a-f]{32}[.]json")))
      continue;
    const auto data = document(entry.path());
    if (data.at("volumes") == volumes &&
        data.at("results_base") == base_path().generic_string())
      observed.insert(entry.path().lexically_relative(owner).generic_string());
  }
  require(observed == declared, "new or missing original fixture registration");
  verify_prelaunch_fences(receipt.at("native_fences"));
  return receipt;
}
} // namespace

std::optional<fs::path>
prelaunch_final_obligation(const fs::path &requested_owner,
                           const fs::path &directory) {
  const auto owner = absolute_input(requested_owner);
  const auto candidate = absolute_input(directory);
  if (candidate != owner / case_path() && candidate != owner / suite_path())
    return std::nullopt;
  const auto final = owner / disposition_path() / "final.json";
  if (!present(final))
    return std::nullopt;
  final_metadata(owner, final);
  return final;
}

namespace prelaunch_detail {
// The caller has already admitted the receipt. Snapshot bytes without repeating
// its catalogue/registration validation on both sides of the final hash check.
json selection_hashes(const fs::path &owner, const fs::path &receipt_path,
                      const json &receipt) {
  json hashes = json::object();
  inventory(owner, owner / case_path(), hashes);
  inventory(owner, owner / suite_path(), hashes);
  const auto disk = relative_path(pins().at("disk_test").at("path"));
  hashes[disk.generic_string()] = digest(owner / disk);
  for (const auto &entry : fs::directory_iterator(owner / "results"))
    if (std::regex_match(
            entry.path().filename().string(),
            std::regex("fixture-registration-[0-9a-f]{32}[.]json")))
      hashes[entry.path().lexically_relative(owner).generic_string()] =
          digest(entry.path());
  for (const auto field : {"registration_sha256", "native_capture_sha256"})
    for (const auto &[name, expected] : receipt.at(field).items()) {
      (void)expected;
      hashes[name] = digest(owner / relative_path(name));
    }
  const auto original = owner / relative_path(receipt.at("source_archive"));
  for (const auto &[name, expected] :
       receipt.at("original_source_sha256").items()) {
    (void)expected;
    const auto path = original / relative_path(name);
    hashes[path.lexically_relative(owner).generic_string()] = digest(path);
  }
  hashes[receipt_path.lexically_relative(owner).generic_string()] =
      digest(receipt_path);
  const auto candidate_path =
      owned_reference(owner, receipt.at("candidate").at("path"));
  hashes[candidate_path.lexically_relative(owner).generic_string()] =
      digest(candidate_path);
  const auto archive = owned_reference(owner, receipt.at("archive").at("path"));
  hashes[(archive / "result.json").lexically_relative(owner).generic_string()] =
      digest(archive / "result.json");
  // A repeated selection must notice an appended ACK, not just a new filename.
  const auto witnesses = witness_hashes(owner / base_path());
  for (const auto &[name, value] : witnesses.items())
    hashes[(base_path() / relative_path(name)).generic_string()] = value;
  return hashes;
}

} // namespace prelaunch_detail

json prelaunch_selection_evidence(const fs::path &owner,
                                  const fs::path &receipt_path) {
  physical(owner);
  physical(receipt_path);
  witness_tree(owner / base_path());
  return prelaunch_detail::selection_hashes(
      owner, receipt_path, final_metadata(owner, receipt_path));
}

json validate_prelaunch(const fs::path &requested_owner,
                        const fs::path &requested_receipt,
                        const json &current_runtime) {
  const auto owner = absolute_input(requested_owner);
  require(fs::canonical(owner) == owner,
          "physical current fixture owner required");
  const auto path = absolute_input(requested_receipt);
  const auto fixed = owner / disposition_path() / "final.json";
  const auto name = path.parent_path().filename().string();
  require(path == fixed ||
              (path.parent_path().parent_path() == owner / base_path() &&
               std::regex_match(
                   name, std::regex("prelaunch-management-[0-9a-f]{32}")) &&
               path.filename() == "final-review.json"),
          "final prelaunch proposal is outside owned review/selection space");
  witness_tree(owner / base_path());
  const auto receipt = final_metadata(owner, path);
  prelaunch_detail::current_runtime(owner, receipt, current_runtime);
  const auto before = prelaunch_detail::selection_hashes(owner, path, receipt);
  const auto archive = owned_reference(owner, receipt.at("archive").at("path"));
  require(replay_evidence(owner, archive) ==
                  current_runtime.at("archive_replay").at("evidence_sha256") &&
              prelaunch_detail::selection_hashes(owner, path, receipt) ==
                  before,
          "prelaunch/body/witness evidence changed after actual replay");
  // Recheck age after bounded evidence hashing; never parse all bodies again
  // after the fresh runtime/fence collection.
  prelaunch_detail::current_runtime(owner, receipt, current_runtime);
  // A successful archive does not turn the original failed wrapper or never-
  // started workload into a successful experiment or a deletion command.
  return receipt;
}
} // namespace ducklab
