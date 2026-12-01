#pragma once
#include <algorithm>
#include <array>
#include <cerrno>
#include <cmath>
#include <cstdint>
#include <fcntl.h>
#include <filesystem>
#include <functional>
#include <memory>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <optional>
#include <stdexcept>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

namespace lake {
namespace fs = std::filesystem;
// Source object order determines the reported born/stopped/unavailable role
// arrays.
using Json = nlohmann::ordered_json;
inline void require(bool b, const char *s) {
  if (!b)
    throw std::runtime_error(s);
}
inline std::uint64_t count(const Json &v) {
  require(v.is_number_integer() &&
              (v.is_number_unsigned() || v.get<std::int64_t>() >= 0),
          "Invalid native counter");
  return v.get<std::uint64_t>();
}
inline double number(const Json &v) {
  require(v.is_number(), "Expected numeric sample");
  auto d = v.get<double>();
  require(std::isfinite(d), "Nonfinite sample");
  return d;
}
inline void add(std::uint64_t &a, std::uint64_t b) {
  require(b <= UINT64_MAX - a, "Counter overflow");
  a += b;
}
inline bool truth(const Json &v) {
  if (v.is_null())
    return false;
  if (v.is_boolean())
    return v.get<bool>();
  if (v.is_number())
    return number(v) != 0;
  if (v.is_string())
    return !v.get_ref<const std::string &>().empty();
  return !v.empty();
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
    require(p.is_absolute() && p == p.lexically_normal() && !relative.empty() &&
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
  std::string stream(const fs::path &p,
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
    using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
    Context hash(EVP_MD_CTX_new(), EVP_MD_CTX_free);
    require(hash && EVP_DigestInit_ex(hash.get(), EVP_sha256(), nullptr) == 1,
            "Cannot initialize input hash");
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
      require(EVP_DigestUpdate(hash.get(), block.data(), n) == 1,
              "Cannot hash report input");
      consume({block.data(), static_cast<std::size_t>(n)});
    }
    struct stat after{}, named{};
    require(bytes == before.st_size && ::fstat(fd, &after) == 0 &&
                ::lstat(p.c_str(), &named) == 0 &&
                stamp(before) == stamp(after) && stamp(before) == stamp(named),
            "Report input changed while reading");
    safe(p);
    std::array<unsigned char, 32> digest{};
    unsigned length = 0;
    require(EVP_DigestFinal_ex(hash.get(), digest.data(), &length) == 1 &&
                length == 32,
            "Cannot finish input hash");
    std::string encoded;
    for (auto b : digest) {
      encoded += "0123456789abcdef"[b >> 4];
      encoded += "0123456789abcdef"[b & 15];
    }
    return encoded;
  }
  Json get(const fs::path &p) {
    std::string raw;
    stream(p, [&](std::string_view part) {
      require(raw.size() + part.size() <= 32 * 1024 * 1024,
              "Report metadata exceeds 32 MiB");
      raw += part;
    });
    require(raw.find('\0') == raw.npos, "NUL in report metadata");
    return Json::parse(raw);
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
struct Logs {
  Json producers = Json::array(), reads = Json::array(),
       compactions = Json::array(), actors = Json::array();
};
Json counters(const std::string &text);
double memory_bytes(const std::string &text);
std::int64_t microseconds(const std::string &text);
Logs logs(Inputs &inputs, const fs::path &path, bool workload_records = true);
Json resources(Inputs &inputs, const fs::path &path, const Json &status,
               const Logs &data);
std::string_view resource_source_sha256();
} // namespace lake
