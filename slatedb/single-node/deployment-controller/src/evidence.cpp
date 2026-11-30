#include "controller.hpp"
#include <array>
#include <atomic>
#include <boost/hash2/sha2.hpp>
#include <fcntl.h>
#include <fstream>
#include <iomanip>
#include <sstream>
#include <sys/file.h>
#include <unistd.h>
namespace slate {
void require(bool condition, const std::string &message) {
  if (!condition)
    throw std::runtime_error(message);
}
void real_path(const fs::path &path, bool allow_missing) {
  fs::path current;
  for (const auto &component : path) {
    current /= component;
    std::error_code error;
    auto kind = fs::symlink_status(current, error);
    if (error == std::errc::no_such_file_or_directory ||
        (!error && kind.type() == fs::file_type::not_found)) {
      require(allow_missing, "Missing owned path " + current.string());
      continue;
    }
    require(!error && !fs::is_symlink(kind),
            "Linked or unreadable owned path " + current.string());
    require(current == path || fs::is_directory(kind),
            "Non-directory owned ancestor " + current.string());
  }
}
std::string read(const fs::path &path) {
  real_path(path);
  std::ifstream stream(path, std::ios::binary);
  require(bool(stream), "Cannot read " + path.string());
  return {std::istreambuf_iterator<char>(stream), {}};
}
Json load(const fs::path &path) { return Json::parse(read(path)); }
std::string sha256(const std::string &bytes) {
  boost::hash2::sha2_256 hash;
  hash.update(bytes.data(), bytes.size());
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (auto byte : hash.result())
    out << std::setw(2) << unsigned(byte);
  return out.str();
}
std::string file_hash(const fs::path &path) { return sha256(read(path)); }
std::string project_name(const fs::path &root) {
  return "slatedb-single-node-" +
         sha256(fs::canonical(root).string()).substr(0, 12);
}
std::string unique() {
  static std::atomic<unsigned> sequence{0};
  return std::to_string(std::chrono::duration_cast<std::chrono::nanoseconds>(
                            std::chrono::system_clock::now().time_since_epoch())
                            .count()) +
         "-" + std::to_string(getpid()) + "-" + std::to_string(sequence++);
}
void sync_directory(const fs::path &path) {
  real_path(path);
  int fd = ::open(path.c_str(), O_RDONLY | O_CLOEXEC);
  require(fd >= 0, "Cannot open directory " + path.string());
  int code = ::fsync(fd);
  ::close(fd);
  require(code == 0, "Directory fsync failed " + path.string());
}
static fs::path durable_temporary(const fs::path &path,
                                  const std::string &bytes) {
  real_path(path, true);
  auto temporary = path.parent_path() / (".controller-" + unique());
  int fd =
      ::open(temporary.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
  require(fd >= 0, "Cannot create receipt temporary");
  std::size_t offset = 0;
  while (offset < bytes.size()) {
    auto n = ::write(fd, bytes.data() + offset, bytes.size() - offset);
    if (n < 0 && errno == EINTR)
      continue;
    if (n <= 0) {
      ::close(fd);
      throw std::runtime_error("Cannot write receipt temporary");
    }
    offset += std::size_t(n);
  }
  int code = ::fsync(fd);
  ::close(fd);
  require(code == 0, "Receipt fsync failed");
  return temporary;
}
void seal(const fs::path &path, const std::string &bytes) {
  real_path(path, true);
  auto kind = fs::symlink_status(path);
  if (kind.type() != fs::file_type::not_found) {
    require(fs::is_regular_file(kind) && read(path) == bytes,
            "Existing immutable receipt differs: " + path.string());
    int fd = ::open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    require(fd >= 0, "Cannot open existing immutable receipt");
    int code = ::fsync(fd);
    ::close(fd);
    require(code == 0, "Existing receipt fsync failed");
    sync_directory(path.parent_path());
    return;
  }
  auto temporary = durable_temporary(path, bytes);
  if (::link(temporary.c_str(), path.c_str()) != 0) {
    fs::remove(temporary);
    throw std::runtime_error("Receipt publication collision: " + path.string());
  }
  sync_directory(path.parent_path());
  fs::remove(temporary);
  sync_directory(path.parent_path());
}
void seal_json(const fs::path &path, const Json &value) {
  seal(path, value.dump(2) + "\n");
}
void replace(const fs::path &path, const std::string &bytes) {
  auto temporary = durable_temporary(path, bytes);
  fs::rename(temporary, path);
  sync_directory(path.parent_path());
}
Lock::Lock(const fs::path &results) {
  real_path(results, true);
  fs::create_directories(results);
  require(!fs::exists(results / "controller-lock"),
          "Legacy controller lock exists; inspect it manually");
  auto path = results / "controller.lock";
  fd_ = ::open(path.c_str(), O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
  require(fd_ >= 0, "Cannot open controller lock");
  if (::flock(fd_, LOCK_EX | LOCK_NB) != 0) {
    ::close(fd_);
    throw std::runtime_error("Another controller owns this example");
  }
}
Lock::~Lock() {
  ::flock(fd_, LOCK_UN);
  ::close(fd_);
}
void run_name(const std::string &run) {
  require(run.starts_with("run-") && run.size() > 4 &&
              run.find_first_not_of("0123456789", 4) == std::string::npos,
          "Invalid workload run identifier");
}
void complete(const std::string &run, const Json &f, const Json &done) {
  run_name(run);
  require(f.at("run") == run && f.at("rows") == 100 &&
              f.at("payload_bytes") == 1024 && f.at("batch_size") == 10,
          "Fixture differs from minimal 100-key corpus");
  require(done.at("acknowledged_keys") == 100,
          "Incomplete writer; preserve partial/ambiguous effects and do not "
          "replay");
}
void exact(const Json &result) {
  require(result.at("passed") == true && result.at("acknowledged") == 100 &&
              result.at("stored_keys") == 100 &&
              result.at("logical_ack_value_bytes") == 102400 &&
              result.at("ambiguous_present") == 0 &&
              result.at("missing_ack_sample").is_array() &&
              result.at("missing_ack_sample").empty(),
          "Full exact-body readback did not pass");
}
std::string witness(const fs::path &directory) {
  Json hashes = Json::object();
  for (const auto &entry : fs::directory_iterator(directory)) {
    auto name = entry.path().filename().string();
    if (name == "fixture.json" || name == "done-a.json" || name == "a.jsonl") {
      require(fs::is_regular_file(entry.symlink_status()),
              "Non-regular witness");
      hashes[name] = file_hash(entry.path());
    }
  }
  require(hashes.contains("fixture.json") && hashes.contains("done-a.json") &&
              hashes.size() >= 3,
          "Missing durable source witnesses");
  return sha256(hashes.dump());
}
Json tree_hashes(const fs::path &directory) {
  require(fs::is_directory(fs::symlink_status(directory)),
          "Evidence root must be a real directory");
  Json hashes = Json::object();
  for (const auto &entry : fs::recursive_directory_iterator(directory)) {
    auto kind = entry.symlink_status();
    require(!fs::is_symlink(kind), "Symlink in archived evidence");
    if (fs::is_directory(kind))
      continue;
    require(fs::is_regular_file(kind), "Non-regular archived evidence");
    hashes[fs::relative(entry.path(), directory).generic_string()] =
        file_hash(entry.path());
  }
  return hashes;
}
void check_network_names(const Json &expected, const Json &observed) {
  for (const auto &[name, identity] : expected.items()) {
    std::vector<std::string> ids;
    for (const auto &row : observed)
      if (row.at(1) == name)
        ids.push_back(row.at(0).get<std::string>());
    require(ids.empty() || (ids.size() == 1 && identity.at("Id") == ids[0]),
            "Duplicate or replaced global owned network name");
  }
}
std::string immutable_image(const Json &receipt) {
  auto id = receipt.at("id").get<std::string>();
  require(id.starts_with("sha256:") && id.size() == 71 &&
              id.find_first_not_of("0123456789abcdef", 7) == std::string::npos,
          "Invalid immutable workload image ID");
  return id;
}
Json resource_observation(const fs::path &directory,
                          const std::set<std::string> &before,
                          const std::string &prefix) {
  Json captures = Json::object();
  for (const auto &entry : fs::directory_iterator(directory)) {
    auto name = entry.path().filename().string();
    if (!name.starts_with(prefix) || !name.ends_with(".json") ||
        before.contains(name))
      continue;
    require(fs::is_regular_file(entry.symlink_status()),
            "Non-regular native cgroup capture");
    Json unavailable = Json::object();
    auto value = load(entry.path());
    for (const auto &field :
         Args{"cpu.stat", "memory.peak", "memory.events", "io.stat"}) {
      if (!value.contains(field))
        unavailable[field] = "Field missing";
      else if (value[field].is_object())
        unavailable[field] = value[field];
      else if (!value[field].is_string() ||
               value[field].get<std::string>().empty())
        unavailable[field] = "Native counter empty or invalid";
    }
    captures[name] = {{"sha256", file_hash(entry.path())},
                      {"unavailable_fields", unavailable},
                      {"available_fields", 4 - unavailable.size()}};
  }
  return {{"expected_new_captures", 1},
          {"observed_new_captures", captures.size()},
          {"captures", captures},
          {"complete", captures.size() == 1},
          {"scope", "Independent invocation/container-lifetime cgroup "
                    "snapshot; never summed; missing captures and native "
                    "unavailable fields do not become zero"}};
}
Json resource_summary(const fs::path &cases, const std::string &run,
                      const Json &frozen_files) {
  Json summary = {{"invocations", 0},
                  {"single_retained_capture_invocations", 0},
                  {"missing_or_ambiguous_capture_invocations", 0},
                  {"available_fields", 0},
                  {"unavailable_fields", 0},
                  {"details", Json::object()}};
  auto directory = cases / run;
  for (const auto &entry : fs::directory_iterator(directory)) {
    auto name = entry.path().filename().string();
    if (!name.starts_with("resources-") || !name.ends_with(".json"))
      continue;
    auto item = load(entry.path());
    int retained = 0;
    Json details = Json::object();
    summary["invocations"] = summary["invocations"].get<int>() + 1;
    for (const auto &[capture, observed] : item.at("captures").items()) {
      auto key = run + "/" + capture;
      auto path = directory / capture;
      bool safe = fs::path(capture).filename() == fs::path(capture) &&
                  capture.starts_with("cgroup-");
      bool present = safe && fs::is_regular_file(fs::symlink_status(path));
      bool matches =
          present && frozen_files.contains(key) &&
          observed.at("sha256") == frozen_files.at(key) &&
          file_hash(path) == observed.at("sha256").get<std::string>();
      details[capture] = {{"retained", matches},
                          {"invocation_sha256", observed.at("sha256")}};
      if (matches) {
        ++retained;
        summary["available_fields"] =
            summary["available_fields"].get<int>() +
            observed.at("available_fields").get<int>();
        summary["unavailable_fields"] =
            summary["unavailable_fields"].get<int>() +
            observed.at("unavailable_fields").size();
      } else {
        details[capture]["unavailable"] =
            present ? "Capture differs from original invocation hash or frozen "
                      "inventory"
                    : "Original capture missing/non-regular";
        summary["unavailable_fields"] =
            summary["unavailable_fields"].get<int>() + 4;
      }
    }
    bool complete = item.at("expected_new_captures") == 1 &&
                    item.at("observed_new_captures") == 1 && retained == 1;
    auto field = complete ? "single_retained_capture_invocations"
                          : "missing_or_ambiguous_capture_invocations";
    summary[field] = summary[field].get<int>() + 1;
    if (item.at("captures").empty())
      summary["unavailable_fields"] =
          summary["unavailable_fields"].get<int>() + 4;
    summary["details"][name] = {{"observation_sha256", file_hash(entry.path())},
                                {"retained_capture_count", retained},
                                {"captures", details}};
  }
  summary["scope"] = "Capture retention reconciled against each invocation "
                     "hash, frozen case-file inventory and actual archived "
                     "file; resource gaps are separate from data correctness";
  return summary;
}
std::string materialize(const fs::path &root) {
  auto link = root / "kv-workload";
  require(fs::is_symlink(fs::symlink_status(link)),
          "kv-workload must be the tracked source symlink");
  auto source = fs::canonical(link);
  require(source ==
              fs::canonical(root.parent_path() / "writer-fencing/kv-workload"),
          "Unexpected workload source");
  auto owned_root = fs::canonical(root);
  auto build = owned_root / ".build";
  require(!fs::is_symlink(fs::symlink_status(build)),
          "Build parent cannot be a symlink");
  require(!fs::exists(build) || fs::is_directory(fs::symlink_status(build)),
          "Build parent is not a directory");
  auto target = build / "kv-workload";
  require(!fs::is_symlink(fs::symlink_status(target)),
          "Generated Docker context cannot be a symlink");
  require(!fs::exists(target) || fs::is_directory(fs::symlink_status(target)),
          "Generated context is not an owned directory");
  auto canonical_target = fs::weakly_canonical(target);
  auto under = [](const fs::path &child, const fs::path &parent) {
    auto relative = child.lexically_relative(parent);
    return !relative.empty() && *relative.begin() != "..";
  };
  require(
      canonical_target == target && !under(canonical_target, source) &&
          !under(source, canonical_target),
      "Generated context overlaps source or escapes its owned build parent");
  fs::remove_all(target);
  fs::create_directories(target);
  for (fs::recursive_directory_iterator it(source), end; it != end; ++it) {
    auto name = it->path().filename().string();
    if (name == "target" || name == ".git" || name == ".build") {
      if (it->is_directory())
        it.disable_recursion_pending();
      continue;
    }
    require(!fs::is_symlink(it->symlink_status()),
            "Nested workload symlinks are unsupported");
    auto path = target / it->path().lexically_relative(source);
    if (it->is_directory())
      fs::create_directories(path);
    else {
      require(fs::is_regular_file(it->symlink_status()),
              "Unsupported workload source entry");
      fs::create_directories(path.parent_path());
      std::error_code error;
      fs::create_hard_link(it->path(), path, error);
      if (error)
        fs::copy_file(it->path(), path);
    }
  }
  std::vector<fs::path> names{"Cargo.toml", "Cargo.lock", "Dockerfile",
                              ".dockerignore"},
      rust;
  for (const auto &entry : fs::directory_iterator(target / "src")) {
    require(entry.is_regular_file() && entry.path().extension() == ".rs",
            "Update embedded workload inventory before adding nested/non-Rust "
            "inputs");
    rust.push_back(fs::relative(entry.path(), target));
  }
  std::sort(rust.begin(), rust.end());
  names.insert(names.end(), rust.begin(), rust.end());
  std::string manifest;
  for (const auto &name : names)
    manifest += file_hash(target / name) + "  " + name.generic_string() + "\n";
  replace(root / ".build/source.sha256", manifest);
  return manifest;
}
} // namespace slate
