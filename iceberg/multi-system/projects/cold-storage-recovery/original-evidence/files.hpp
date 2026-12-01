#pragma once
#include <algorithm>
#include <array>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <memory>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <sstream>
#include <stdexcept>
namespace evidence_files {
namespace fs = std::filesystem;
using nlohmann::json;
inline void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
inline fs::path owned(const fs::path &path, const fs::path &case_path) {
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
inline std::string string(const json &value) {
  return value.get<std::string>();
}
inline bool uuid_v4(std::string_view id) {
  if (id.size() != 36 || id[14] != '4' ||
      std::string_view("89ab").find(id[19]) == id.npos)
    return false;
  for (std::size_t i = 0; i < id.size(); ++i) {
    const auto delimiter = i == 8 || i == 13 || i == 18 || i == 23;
    if (delimiter ? id[i] != '-'
                  : std::string_view("0123456789abcdef").find(id[i]) == id.npos)
      return false;
  }
  return true;
}
inline std::int64_t integer(const json &value) {
  require(value.is_number_integer() &&
              (!value.is_number_unsigned() ||
               value.get<std::uint64_t>() <= INT64_MAX),
          "expected bounded integer");
  return value.get<std::int64_t>();
}
inline bool truth(const json &v) {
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
inline std::string hex(const unsigned char *bytes, unsigned length) {
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < length; ++i)
    out << std::setw(2) << unsigned(bytes[i]);
  return out.str();
}
inline std::string digest(const fs::path &path, const fs::path &root) {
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
inline std::string hash(const std::string &body) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
  unsigned length = 0;
  require(EVP_Digest(body.data(), body.size(), bytes.data(), &length,
                     EVP_sha256(), nullptr) == 1,
          "SHA failed");
  return hex(bytes.data(), length);
}
inline std::string bytes(const fs::path &path, const fs::path &root) {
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
inline std::string bound_bytes(const fs::path &path, const fs::path &root,
                               const json &files) {
  const auto p = owned(path, root);
  const auto data = bytes(p, root);
  const auto key = p.lexically_relative(root).generic_string();
  require(files.contains(key) && hash(data) == files.at(key).get<std::string>(),
          "evidence changed after inventory");
  return data;
}
inline json load(const fs::path &path, const fs::path &root,
                 const json &files) {
  return json::parse(bound_bytes(path, root, files));
}

} // namespace evidence_files
