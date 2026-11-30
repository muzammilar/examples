#include "cedar.hpp"
#include "compiled-source.hpp"
#include <algorithm>
#include <array>
#include <atomic>
#include <boost/hash2/sha2.hpp>
#include <boost/uuid/random_generator.hpp>
#include <boost/uuid/uuid_io.hpp>
#include <cmath>
#include <fcntl.h>
#include <fstream>
#include <iomanip>
#include <sstream>
#include <sys/file.h>
#include <unistd.h>
namespace cedar {
void require(bool condition, const std::string &message) {
  if (!condition)
    throw std::runtime_error(message);
}
int64_t now_ns() {
  return std::chrono::duration_cast<std::chrono::nanoseconds>(
             std::chrono::system_clock::now().time_since_epoch())
      .count();
}
std::string unique() {
  auto value = boost::uuids::to_string(boost::uuids::random_generator()());
  std::erase(value, '-');
  return value;
}
void directory(const fs::path &path) {
  auto absolute = fs::absolute(path).lexically_normal();
  fs::path current;
  for (const auto &part : absolute) {
    current /= part;
    auto kind = fs::symlink_status(current);
    if (kind.type() == fs::file_type::not_found)
      fs::create_directory(current);
    else
      require(fs::is_directory(kind),
              "Non-real directory: " + current.string());
  }
}
void regular_file(const fs::path &path) {
  fs::path parent;
  for (const auto &part : fs::absolute(path).parent_path()) {
    parent /= part;
    require(fs::is_directory(fs::symlink_status(parent)),
            "Evidence has a non-real parent: " + parent.string());
  }
  require(fs::is_regular_file(fs::symlink_status(path)),
          "Non-regular evidence: " + path.string());
}
std::string read(const fs::path &path) {
  regular_file(path);
  std::ifstream stream(path, std::ios::binary);
  require(bool(stream), "Cannot read " + path.string());
  std::string data{std::istreambuf_iterator<char>(stream), {}};
  require(!stream.bad(), "Evidence read failed: " + path.string());
  return data;
}
Json load(const fs::path &path) { return Json::parse(read(path)); }
static std::string digest(boost::hash2::sha2_256 &hash) {
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (auto byte : hash.result())
    out << std::setw(2) << unsigned(byte);
  return out.str();
}
std::string sha256(const std::string &bytes) {
  boost::hash2::sha2_256 hash;
  hash.update(bytes.data(), bytes.size());
  return digest(hash);
}
std::string file_hash(const fs::path &path) {
  regular_file(path);
  std::ifstream in(path, std::ios::binary);
  require(bool(in), "Cannot hash file");
  boost::hash2::sha2_256 hash;
  std::array<char, 1024 * 1024> bytes{};
  while (in.read(bytes.data(), bytes.size()) || in.gcount())
    hash.update(bytes.data(), std::size_t(in.gcount()));
  require(!in.bad(), "Hash source read failed");
  return digest(hash);
}
Json source_hashes(const fs::path &root) {
  Json result = Json::object();
  for (auto it = fs::recursive_directory_iterator(root);
       it != fs::recursive_directory_iterator(); ++it) {
    auto relative = fs::relative(it->path(), root);
    if (it->is_directory() && (it->path().filename() == "results" ||
                               it->path().filename() == ".build" ||
                               it->path().filename() == "reports" ||
                               it->path().filename() == "__pycache__")) {
      it.disable_recursion_pending();
      continue;
    }
    require(!fs::is_symlink(it->symlink_status()),
            "Source directory/file symlink is not an allowed build input: " +
                relative.string());
    auto extension = it->path().extension().string();
    auto filename = it->path().filename().string();
    if (extension == ".cpp" || extension == ".hpp" || extension == ".go" ||
        extension == ".json" || extension == ".yml" || extension == ".sh" ||
        filename == "CMakeLists.txt" || filename == "Dockerfile" ||
        filename == "go.mod" || filename == "go.sum") {
      require(fs::is_regular_file(it->symlink_status()),
              "Source must be regular: " + relative.string());
      result[relative.generic_string()] = file_hash(it->path());
    }
  }
  auto compiled = Json::parse(compiled_manifest);
  Json controller_inputs = Json::object();
  for (const auto &[name, hash] : result.items())
    if (name.starts_with("deployment-controller/") ||
        name.find("/deployment-controller/") != std::string::npos)
      controller_inputs[name] = hash;
  require(controller_inputs == compiled,
          "Controller source inventory differs from the compiled binary; "
          "rebuild it");
  for (const auto &[name, hash] : compiled.items())
    require(result.contains(name) && result.at(name) == hash,
            "Controller source differs from the compiled binary: " + name);
  return result;
}
void sync_directory(const fs::path &path) {
  int fd = ::open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
  require(fd >= 0, "Cannot open evidence directory");
  int rc = ::fsync(fd);
  ::close(fd);
  require(rc == 0, "Cannot sync evidence directory");
}
static fs::path temporary(const fs::path &path, const std::string &bytes) {
  directory(path.parent_path());
  auto target = path.parent_path() / (".controller-" + unique());
  int fd = ::open(target.c_str(),
                  O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC | O_NOFOLLOW, 0600);
  require(fd >= 0, "Cannot reserve evidence temporary");
  std::size_t offset = 0;
  while (offset < bytes.size()) {
    auto count = ::write(fd, bytes.data() + offset, bytes.size() - offset);
    if (count < 0 && errno == EINTR)
      continue;
    if (count <= 0) {
      ::close(fd);
      throw std::runtime_error("Cannot write evidence");
    }
    offset += std::size_t(count);
  }
  int rc = ::fsync(fd);
  ::close(fd);
  require(rc == 0, "Cannot sync evidence");
  return target;
}
void seal(const fs::path &path, const std::string &bytes) {
  auto kind = fs::symlink_status(path);
  if (kind.type() != fs::file_type::not_found) {
    require(fs::is_regular_file(kind) && read(path) == bytes,
            "Immutable evidence collision: " + path.string());
    int fd = ::open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    require(fd >= 0, "Cannot reopen evidence");
    int rc = ::fsync(fd);
    ::close(fd);
    require(rc == 0, "Cannot resync evidence");
    sync_directory(path.parent_path());
    return;
  }
  auto tmp = temporary(path, bytes);
  if (::link(tmp.c_str(), path.c_str()) != 0) {
    fs::remove(tmp);
    throw std::runtime_error("Evidence publication collision");
  }
  sync_directory(path.parent_path());
  fs::remove(tmp);
  sync_directory(path.parent_path());
}
void replace(const fs::path &path, const std::string &bytes) {
  auto kind = fs::symlink_status(path);
  require(kind.type() == fs::file_type::not_found || fs::is_regular_file(kind),
          "Non-regular report destination");
  auto tmp = temporary(path, bytes);
  fs::rename(tmp, path);
  sync_directory(path.parent_path());
}
void publish_capture(const fs::path &source, const fs::path &destination) {
  regular_file(source);
  auto kind = fs::symlink_status(destination);
  require(kind.type() == fs::file_type::not_found || fs::is_regular_file(kind),
          "Non-regular capture destination");
  directory(destination.parent_path());
  auto tmp = destination.parent_path() / (".controller-" + unique());
  fs::copy_file(source, tmp);
  fs::permissions(tmp, fs::perms::owner_read | fs::perms::owner_write);
  int fd = ::open(tmp.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
  require(fd >= 0, "Cannot open captured evidence for synchronization");
  int rc = ::fsync(fd);
  ::close(fd);
  require(rc == 0, "Cannot sync captured evidence");
  fs::rename(tmp, destination);
  sync_directory(destination.parent_path());
}
void save(const fs::path &path, const Json &value) {
  replace(path, value.dump(2) + "\n");
}
std::string setting(const std::string &name, const std::string &fallback) {
  const char *value = std::getenv(name.c_str());
  return value ? value : fallback;
}
int bounded_setting(const std::string &name, int fallback, int low, int high) {
  auto text = setting(name, std::to_string(fallback));
  std::size_t used = 0;
  auto value = std::stoi(text, &used);
  require(used == text.size() && value >= low && value <= high,
          name + " outside supported bounds");
  return value;
}
double median(std::vector<double> values) {
  require(!values.empty(), "Empty median");
  std::sort(values.begin(), values.end());
  auto n = values.size();
  return n % 2 ? values[n / 2] : (values[n / 2 - 1] + values[n / 2]) / 2;
}
double percentile(std::vector<double> values, double q) {
  require(!values.empty() && q > 0 && q <= 1, "Invalid percentile");
  std::sort(values.begin(), values.end());
  return values[std::size_t(std::ceil(q * double(values.size()))) - 1];
}
Json json_lines(const std::string &text) {
  Json records = Json::array();
  std::istringstream stream(text);
  std::string line;
  while (std::getline(stream, line)) {
    require(!line.empty(), "Blank JSONL record");
    records.push_back(Json::parse(line));
  }
  return records;
}
Json journal(const fs::path &path, bool active, std::uintmax_t max_bytes) {
  if (!fs::exists(path))
    return Json::array();
  regular_file(path);
  require(!max_bytes || fs::file_size(path) <= max_bytes,
          "Journal exceeds capture limit: " + path.string());
  std::ifstream stream(path, std::ios::binary);
  require(bool(stream), "Cannot read " + path.string());
  Json records = Json::array();
  std::string line;
  while (std::getline(stream, line)) {
    if (stream.eof()) {
      require(active, "Incomplete durable journal tail");
      break;
    }
    require(!line.empty(), "Blank JSONL record");
    records.push_back(Json::parse(line));
  }
  require(!stream.bad(), "Evidence read failed: " + path.string());
  return records;
}
Lock::Lock(const fs::path &path) {
  directory(path);
  fd_ = ::open((path / "controller.lock").c_str(),
               O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
  require(fd_ >= 0, "Cannot open controller lock");
  if (::flock(fd_, LOCK_EX | LOCK_NB) != 0) {
    ::close(fd_);
    throw std::runtime_error("Another controller owns this lab");
  }
}
Lock::~Lock() {
  ::flock(fd_, LOCK_UN);
  ::close(fd_);
}
} // namespace cedar
