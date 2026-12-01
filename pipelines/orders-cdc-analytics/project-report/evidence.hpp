#pragma once
#include <algorithm>
#include <array>
#include <cerrno>
#include <charconv>
#include <cmath>
#include <cstdint>
#include <fcntl.h>
#include <filesystem>
#include <functional>
#include <memory>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <optional>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

namespace project_report {
namespace fs = std::filesystem;
// Preserve source record and receipt order in derived evidence arrays.
using Json = nlohmann::ordered_json;
inline void require(bool b, const char *s) {
  if (!b)
    throw std::runtime_error(s);
}
inline Json parse(std::string_view raw) {
  require(raw.find('\0') == raw.npos, "NUL in report JSON");
  using Event = Json::parse_event_t;
  std::vector<std::set<std::string>> keys;
  auto value = Json::parse(raw, [&](int depth, Event event, Json &item) {
    require(depth <= 64, "Report JSON nesting exceeds 64");
    if (event == Event::object_start)
      keys.emplace_back();
    else if (event == Event::key)
      require(keys.back().insert(item.get<std::string>()).second,
              "Duplicate report JSON key");
    else if (event == Event::object_end)
      keys.pop_back();
    else if (event == Event::value && item.is_number_float())
      require(std::isfinite(item.get<double>()),
              "Nonfinite report JSON number");
    return true;
  });
  // nlohmann converts an overflowing integer token to double. Refuse instead
  // of publishing a rounded value that Python originally retained exactly.
  bool quoted = false;
  for (std::size_t i = 0; i < raw.size(); ++i) {
    if (raw[i] == '\\' && quoted) {
      ++i;
      continue;
    }
    if (raw[i] == '"') {
      quoted = !quoted;
      continue;
    }
    if (quoted || (raw[i] != '-' && (raw[i] < '0' || raw[i] > '9')))
      continue;
    const auto start = i;
    while (i + 1 < raw.size() &&
           std::string_view("0123456789.eE+-").find(raw[i + 1]) !=
               std::string_view::npos)
      ++i;
    const auto token = raw.substr(start, i - start + 1);
    if (token.find_first_of(".eE") != token.npos)
      continue;
    std::errc error;
    if (token.front() == '-') {
      std::int64_t n{};
      error = std::from_chars(token.data(), token.data() + token.size(), n).ec;
    } else {
      std::uint64_t n{};
      error = std::from_chars(token.data(), token.data() + token.size(), n).ec;
    }
    require(error == std::errc{}, "Report JSON integer exceeds 64 bits");
  }
  return value;
}
inline Json stamp(const struct stat &s) {
#ifdef __APPLE__
  const auto m = s.st_mtimespec, c = s.st_ctimespec;
#else
  const auto m = s.st_mtim, c = s.st_ctim;
#endif
  return Json::array({s.st_dev, s.st_ino, s.st_mode, s.st_size,
                      Json::array({m.tv_sec, m.tv_nsec}),
                      Json::array({c.tv_sec, c.tv_nsec})});
}
class Inputs {
  fs::path root_;
  Json pins_ = Json::object();
  fs::path safe(const fs::path &p) const {
    const auto relative = p.lexically_relative(root_);
    require(p.string().find('\0') == std::string::npos && p.is_absolute() &&
                p == p.lexically_normal() && !relative.empty() &&
                std::ranges::none_of(
                    relative, [](const auto &part) { return part == ".."; }),
            "Report input escaped owned results");
    for (auto parent = p; parent != root_; parent = parent.parent_path())
      require(!fs::is_symlink(fs::symlink_status(parent)),
              "Linked report input");
    require(fs::canonical(root_) == root_, "Linked report ancestry");
    return p;
  }
  void remember(const fs::path &p, const Json &value) {
    const auto key = p.string();
    if (pins_.contains(key))
      require(pins_[key] == value, "Report input changed");
    else
      pins_[key] = value;
  }

public:
  explicit Inputs(const fs::path &root) : root_(root) { watch(root); }
  void watch(const fs::path &p) {
    safe(p);
    struct stat info{};
    require(::lstat(p.c_str(), &info) == 0 &&
                (S_ISDIR(info.st_mode) || S_ISREG(info.st_mode)),
            "Missing or special report input");
    remember(p, stamp(info));
  }
  bool exists(const fs::path &p) {
    safe(p);
    struct stat info{};
    if (::lstat(p.c_str(), &info) < 0) {
      require(errno == ENOENT, "Cannot inspect report input");
      remember(p, nullptr);
      return false;
    }
    require(S_ISREG(info.st_mode), "Expected regular report input");
    remember(p, stamp(info));
    return true;
  }
  void stream(const fs::path &p,
              const std::function<void(std::string_view)> &consume) {
    safe(p);
    const int fd =
        ::open(p.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
    require(fd >= 0, "Cannot open report input");
    struct Close {
      int fd;
      ~Close() { ::close(fd); }
    } close{fd};
    struct stat before{};
    require(::fstat(fd, &before) == 0 && S_ISREG(before.st_mode) &&
                before.st_size >= 0,
            "Expected regular report evidence");
    remember(p, stamp(before));
    std::array<char, 65536> block{};
    off_t bytes = 0;
    for (;;) {
      ssize_t n;
      do {
        n = ::read(fd, block.data(), block.size());
      } while (n < 0 && errno == EINTR);
      require(n >= 0 && n <= before.st_size - bytes,
              "Report input changed while reading");
      if (!n)
        break;
      bytes += n;
      consume({block.data(), static_cast<std::size_t>(n)});
    }
    struct stat after{}, named{};
    require(bytes == before.st_size && ::fstat(fd, &after) == 0 &&
                ::lstat(p.c_str(), &named) == 0 &&
                stamp(before) == stamp(after) && stamp(before) == stamp(named),
            "Report input changed while reading");
    safe(p);
  }
  Json get(const fs::path &p) {
    std::string raw;
    stream(p, [&](std::string_view part) {
      require(raw.size() + part.size() <= 32 * 1024 * 1024,
              "Report metadata exceeds 32 MiB");
      raw += part;
    });
    require(raw.find('\0') == raw.npos, "NUL in report metadata");
    return parse(raw);
  }
  void lines(const fs::path &p,
             const std::function<void(const std::string &, bool)> &consume) {
    std::string line;
    stream(p, [&](std::string_view part) {
      for (char c : part) {
        if (c == '\n') {
          consume(line, true);
          line.clear();
        } else {
          require(line.size() < 64 * 1024 * 1024,
                  "Report log line exceeds 64 MiB");
          line += c;
        }
      }
    });
    if (!line.empty())
      consume(line, false);
  }
  Json finish() {
    for (const auto &[p, expected] : pins_.items()) {
      safe(p);
      struct stat s{};
      if (expected.is_null())
        require(::lstat(p.c_str(), &s) < 0 && errno == ENOENT,
                "Report input appeared");
      else
        require(::lstat(p.c_str(), &s) == 0 && stamp(s) == expected,
                "Report input changed before return");
    }
    return pins_;
  }
};
} // namespace project_report
