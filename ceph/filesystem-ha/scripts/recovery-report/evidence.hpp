#pragma once
#include <array>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <memory>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <sstream>
#include <stdexcept>
namespace recovery_report::detail {
namespace fs = std::filesystem;
using nlohmann::json;
inline void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
// Match Python text-mode CR/LF framing while bounding a single record.
inline bool read_line(std::istream &input, std::string &line,
                      bool *complete_lf = nullptr) {
  line.clear();
  if (complete_lf)
    *complete_lf = false;
  char c;
  while (input.get(c)) {
    if (c == '\n' || c == '\r') {
      if (complete_lf)
        *complete_lf = c == '\n';
      if (c == '\r' && input.peek() == '\n')
        input.get(c);
      return true;
    }
    require(line.size() < 32 * 1024 * 1024, "oversized report record");
    line += c;
  }
  return !line.empty();
}
inline fs::path owned(const fs::path &path, const fs::path &root,
                      bool directory = false) {
  const auto absolute = fs::absolute(path).lexically_normal();
  const auto base = fs::canonical(root);
  const auto relative = absolute.lexically_relative(base);
  require(!relative.empty() && *relative.begin() != "..",
          "evidence escaped owned root");
  for (auto p = absolute;; p = p.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(p)), "symlinked evidence");
    if (p == p.root_path())
      break;
  }
  require(directory ? fs::is_directory(absolute)
                    : fs::is_regular_file(absolute),
          "missing or invalid evidence type");
  return absolute;
}
inline json load(const fs::path &path, const fs::path &root) {
  std::ifstream input(owned(path, root), std::ios::binary);
  require(static_cast<bool>(input), "cannot read evidence");
  json value = json::parse(input);
  require(!input.bad(), "evidence read failed");
  return value;
}
inline std::string digest(const fs::path &path, const fs::path &root) {
  std::ifstream input(owned(path, root), std::ios::binary);
  require(static_cast<bool>(input), "cannot hash evidence");
  using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
  Context context(EVP_MD_CTX_new(), EVP_MD_CTX_free);
  require(context &&
              EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) == 1,
          "SHA initialization failed");
  std::array<char, 65536> block{};
  while (input.read(block.data(), block.size()) || input.gcount())
    require(EVP_DigestUpdate(context.get(), block.data(), input.gcount()) == 1,
            "SHA update failed");
  require(input.eof() && !input.bad(), "SHA read failed");
  std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
  unsigned length = 0;
  require(EVP_DigestFinal_ex(context.get(), bytes.data(), &length) == 1,
          "SHA finalization failed");
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < length; ++i)
    out << std::setw(2) << static_cast<unsigned>(bytes[i]);
  return out.str();
}
inline std::uint64_t count(const json &v) {
  require(v.is_number_integer(), "expected nonnegative integer");
  if (v.is_number_integer() && !v.is_number_unsigned())
    require(v.get<std::int64_t>() >= 0, "negative counter");
  return v.get<std::uint64_t>();
}
inline void add(std::uint64_t &total, std::uint64_t n) {
  require(n <= UINT64_MAX - total, "counter overflow");
  total += n;
}

} // namespace recovery_report::detail
