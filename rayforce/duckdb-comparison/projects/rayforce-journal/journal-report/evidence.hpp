#pragma once

#include <algorithm>
#include <array>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <map>
#include <memory>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <sstream>
#include <stdexcept>
#include <string_view>

namespace journal_report::evidence {
namespace fs = std::filesystem;
using nlohmann::json;
inline void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
inline std::uint64_t integer(const json &v) {
  require(v.is_number_integer() &&
              (v.is_number_unsigned() || v.get<std::int64_t>() >= 0),
          "invalid nonnegative counter");
  return v.get<std::uint64_t>();
}
inline std::string encoded(const unsigned char *bytes, unsigned count) {
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < count; ++i)
    out << std::setw(2) << unsigned(bytes[i]);
  return out.str();
}
inline std::string hash(const std::string &bytes) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> result{};
  unsigned size = 0;
  require(EVP_Digest(bytes.data(), bytes.size(), result.data(), &size,
                     EVP_sha256(), nullptr) == 1,
          "SHA failed");
  return encoded(result.data(), size);
}
class Sha256 {
  std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)> context{
      EVP_MD_CTX_new(), EVP_MD_CTX_free};

public:
  Sha256() {
    require(context &&
                EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) == 1,
            "SHA initialization failed");
  }
  void update(std::string_view body) {
    require(EVP_DigestUpdate(context.get(), body.data(), body.size()) == 1,
            "SHA update failed");
  }
  std::string finish() {
    std::array<unsigned char, EVP_MAX_MD_SIZE> output{};
    unsigned size{};
    require(EVP_DigestFinal_ex(context.get(), output.data(), &size) == 1,
            "SHA finalization failed");
    return encoded(output.data(), size);
  }
};
class Evidence {
  fs::path root;
  std::map<fs::path, std::string> used;

public:
  explicit Evidence(const fs::path &path) : root(fs::canonical(path)) {}
  fs::path owned(const fs::path &path, bool directory = false) const {
    const auto absolute = fs::absolute(path).lexically_normal(),
               relative = absolute.lexically_relative(root);
    require(!relative.empty() && *relative.begin() != "..",
            "evidence escaped example");
    for (auto p = absolute;; p = p.parent_path()) {
      require(!fs::is_symlink(fs::symlink_status(p)), "linked evidence");
      if (p == p.root_path())
        break;
    }
    require(directory ? fs::is_directory(absolute)
                      : fs::is_regular_file(absolute),
            "missing/non-regular evidence");
    return absolute;
  }
  std::string digest(const fs::path &path) const {
    std::ifstream input(owned(path), std::ios::binary);
    require(bool(input), "cannot hash evidence");
    Sha256 checksum;
    std::array<char, 65536> block{};
    while (input.read(block.data(), block.size()) || input.gcount())
      checksum.update({block.data(), static_cast<std::size_t>(input.gcount())});
    require(input.eof() && !input.bad(), "evidence read failed");
    return checksum.finish();
  }
  std::string sha(const fs::path &path) {
    const auto p = owned(path);
    if (!used.contains(p))
      used[p] = digest(p);
    return used.at(p);
  }
  std::string bytes(const fs::path &path) {
    const auto p = owned(path);
    const auto expected = sha(p);
    std::ifstream input(p, std::ios::binary);
    require(bool(input), "cannot read evidence");
    std::string body;
    std::array<char, 65536> block{};
    while (input.read(block.data(), block.size()) || input.gcount()) {
      require(body.size() + input.gcount() <= 256 * 1024 * 1024,
              "journal evidence exceeds 256 MiB");
      body.append(block.data(), input.gcount());
    }
    require(input.eof() && !input.bad() && hash(body) == expected,
            "evidence changed before parsing");
    return body;
  }
  std::string text(const fs::path &path) {
    const auto raw = bytes(path);
    std::string result;
    result.reserve(raw.size());
    for (std::size_t i = 0; i < raw.size(); ++i) {
      if (raw[i] == '\r') {
        result += '\n';
        if (i + 1 < raw.size() && raw[i + 1] == '\n')
          ++i;
      } else
        result += raw[i];
    }
    return result;
  }
  json get(const fs::path &path) { return json::parse(bytes(path)); }
  fs::path local(const fs::path &base, const std::string &name) const {
    const fs::path relative(name);
    require(!relative.empty() && !relative.is_absolute() &&
                std::find(relative.begin(), relative.end(), "..") ==
                    relative.end(),
            "invalid relative evidence path");
    return owned(base / relative);
  }
  void finish() const {
    for (const auto &[p, expected] : used)
      require(digest(p) == expected, "evidence changed during reduction");
  }
};
} // namespace journal_report::evidence
