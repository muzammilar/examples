#include "journal.hpp"
#include <algorithm>
#include <cerrno>
#include <cmath>
#include <fcntl.h>
#include <fstream>
#include <regex>
#include <system_error>
#include <unistd.h>
namespace ducklab {
std::string_view journal_source_sha256() noexcept {
  return DUCKLAB_SOURCE_DIGEST;
}
namespace {
[[noreturn]] void system_error(const char *operation) {
  throw std::system_error(errno, std::generic_category(), operation);
}
void write_all(int descriptor, const std::string &bytes) {
  std::size_t offset = 0;
  while (offset < bytes.size()) {
    auto count =
        ::write(descriptor, bytes.data() + offset, bytes.size() - offset);
    if (count < 0) {
      if (errno == EINTR)
        continue;
      system_error("write journal");
    }
    if (count == 0)
      throw std::runtime_error("journal write made no progress");
    offset += static_cast<std::size_t>(count);
  }
  if (::fsync(descriptor) != 0)
    system_error("fsync journal");
}
std::vector<fs::path> writers(const fs::path &root) {
  std::vector<fs::path> result;
  for (const auto &entry : fs::directory_iterator(root))
    if (entry.is_regular_file() &&
        std::regex_match(entry.path().filename().string(),
                         std::regex("writer-.*[.]jsonl")))
      result.push_back(entry.path());
  std::sort(result.begin(), result.end());
  return result;
}
} // namespace
Journal::Journal(const fs::path &path) {
  descriptor_ =
      ::open(path.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0666);
  if (descriptor_ < 0)
    system_error("exclusive journal create");
}
Journal::~Journal() {
  if (descriptor_ >= 0)
    ::close(descriptor_);
}
void Journal::emit(const json &value) {
  if (descriptor_ < 0)
    throw std::runtime_error("journal already closed");
  write_all(descriptor_, value.dump() + '\n');
}
void Journal::close() {
  const auto descriptor = descriptor_;
  descriptor_ = -1;
  if (descriptor >= 0 && ::close(descriptor) != 0)
    system_error("close journal");
}
void save(const fs::path &path, const json &value) {
  Journal stream(path);
  stream.emit(value);
  stream.close();
  auto parent = path.parent_path();
  if (parent.empty())
    parent = ".";
  const auto directory =
      ::open(parent.c_str(), O_RDONLY | O_DIRECTORY | O_CLOEXEC);
  if (directory < 0)
    system_error("open metadata directory");
  const auto result = ::fsync(directory), error = errno;
  const auto closed = ::close(directory), close_error = errno;
  if (result != 0)
    throw std::system_error(error, std::generic_category(),
                            "fsync metadata directory");
  if (closed != 0)
    throw std::system_error(close_error, std::generic_category(),
                            "close metadata directory");
}
json Acknowledgements::poll() {
  for (const auto &path : writers(root_)) {
    auto offset = offsets_[path];
    if (fs::file_size(path) < offset)
      throw std::runtime_error("live witness was truncated");
    std::ifstream stream(path, std::ios::binary);
    if (!stream)
      throw std::runtime_error("cannot open live witness");
    stream.seekg(static_cast<std::streamoff>(offset));
    if (!stream)
      throw std::runtime_error("cannot seek live witness");
    std::string line;
    while (std::getline(stream, line)) {
      if (stream.eof())
        break; // Keep a partial final record for next poll.
      offset += line.size() + 1;
      auto event = json::parse(line);
      if (event.at("kind") == "ok" &&
          (latest_.is_null() || event.at("ended_ns") > latest_.at("ended_ns")))
        latest_ = event;
    }
    if (!stream.eof())
      throw std::runtime_error("live witness read failed");
    offsets_[path] = offset;
  }
  return latest_;
}
json summaries(const fs::path &root, std::int64_t now_ns) {
  const auto phases = events(root / "phases.jsonl");
  json output = json::object();
  auto writer_paths = writers(root);
  for (std::size_t index = 0; index < phases.size(); ++index) {
    const auto start = phases[index].at("monotonic_ns").get<std::int64_t>();
    const auto end =
        index + 1 < phases.size()
            ? phases[index + 1].at("monotonic_ns").get<std::int64_t>()
            : now_ns;
    if (end <= start)
      throw std::runtime_error("non-increasing phase timestamps");
    json values = json::object();
    for (const auto &role : {std::string("writer"), std::string("reader")}) {
      auto paths = role == "writer"
                       ? writer_paths
                       : std::vector<fs::path>{root / "reader.jsonl"};
      std::vector<json> selected;
      for (const auto &path : paths)
        for (const auto &event : events(path)) {
          if (event.at("kind") == "intent")
            continue;
          const auto started = event.at("started_ns").get<std::int64_t>();
          if (start <= started && started < end)
            selected.push_back(event);
        }
      for (const auto &kind : {"ok", "fail", "ambiguous", "mismatch"}) {
        std::vector<double> durations;
        for (const auto &event : selected)
          if (event.at("kind") == kind)
            durations.push_back(event.at("elapsed_ns").get<double>() / 1e6);
        std::sort(durations.begin(), durations.end());
        json p50 = nullptr, p99 = nullptr;
        if (!durations.empty()) {
          const auto count = durations.size();
          p50 = count % 2
                    ? durations[count / 2]
                    : (durations[count / 2 - 1] + durations[count / 2]) / 2;
          p99 = durations[static_cast<std::size_t>(std::ceil(count * .99)) - 1];
        }
        values[role][kind] = {
            {"count", durations.size()},
            {"rate_per_second", durations.size() * 1e9 / (end - start)},
            {"p50_ms", p50},
            {"p99_ms", p99}};
      }
    }
    output[phases[index].at("name").get<std::string>()] = {
        {"seconds", (end - start) / 1e9}, {"operations", values}};
  }
  return output;
}
} // namespace ducklab
