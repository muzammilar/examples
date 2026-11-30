#include "report.hpp"
#include <array>
#include <charconv>
#include <fcntl.h>
#include <limits>
#include <memory>
#include <openssl/evp.h>
#include <stdexcept>
#include <sys/stat.h>
#include <unistd.h>

namespace orders {
namespace {
using nlohmann::json;
void require(bool value, const char *message) {
  if (!value)
    throw std::runtime_error(message);
}
class Hash {
  std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)> context{
      EVP_MD_CTX_new(), EVP_MD_CTX_free};

public:
  Hash() {
    require(context &&
                EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) == 1,
            "SHA256 initialization failed");
  }
  void add(std::string_view bytes) {
    require(EVP_DigestUpdate(context.get(), bytes.data(), bytes.size()) == 1,
            "SHA256 update failed");
  }
  std::string finish() {
    std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
    unsigned int size = 0;
    require(EVP_DigestFinal_ex(context.get(), bytes.data(), &size) == 1 &&
                size == 32,
            "SHA256 completion failed");
    std::string result;
    for (unsigned int i = 0; i < size; ++i) {
      result += "0123456789abcdef"[bytes[i] >> 4];
      result += "0123456789abcdef"[bytes[i] & 15];
    }
    return result;
  }
};
std::string hash(std::string_view bytes) {
  Hash result;
  result.add(bytes);
  return result.finish();
}
bool hexadecimal(std::string_view value, std::size_t size) {
  return value.size() == size &&
         value.find_first_not_of("0123456789abcdef") == std::string_view::npos;
}
std::uint64_t integer(const json &value) {
  require(value.is_number_unsigned() ||
              (value.is_number_integer() && value.get<std::int64_t>() >= 0),
          "physical record count must be a nonnegative integer");
  const auto result = value.get<std::uint64_t>();
  require(result <= std::numeric_limits<std::int64_t>::max(),
          "physical record count exceeds signed offset range");
  return result;
}
struct File {
  int descriptor;
  ~File() { close(descriptor); }
};
bool unchanged(const struct stat &a, const struct stat &b) {
  return a.st_dev == b.st_dev && a.st_ino == b.st_ino &&
         a.st_size == b.st_size && a.st_mtime == b.st_mtime &&
         a.st_ctime == b.st_ctime;
}
} // namespace
std::string_view physical_source_sha256() noexcept {
  return ORDER_REPORT_SOURCE_SHA256;
}
json physical_capture(const json &request, bool diagnostic) {
  namespace fs = std::filesystem;
  const fs::path root = request.at("root").get<std::string>();
  require(root.is_absolute() && fs::canonical(root) == root,
          "physical capture root must have real ancestry");
  const auto owned = [&](const fs::path &path) {
    require(path.is_absolute() && fs::canonical(path) == path,
            "physical capture path must have real ancestry");
    const auto relative = path.lexically_relative(root);
    require(!relative.empty() && *relative.begin() != ".." && path != root,
            "physical capture escapes owned root");
  };
  const auto case_id = request.at("case_id").get<std::string>();
  require(hexadecimal(case_id, 32), "invalid case identity");
  json expected;
  if (!diagnostic) {
    const fs::path journal = request.at("journal").get<std::string>();
    owned(journal);
    expected = capture_intents(journal);
    owned(journal);
    require(!expected.empty(), "durable intent journal is empty");
    const auto intent_sha = hash(expected.dump());
    if (request.value("intents_only", false))
      return {{"intents", expected.size()}, {"intent_sha256", intent_sha}};
    require(request.at("intent_sha256") == intent_sha,
            "durable intents changed after preflight");
  }
  const fs::path path = request.at("path").get<std::string>();
  owned(path);
  const auto expected_count = integer(request.at("records"));
  const auto expected_digest = request.at("physical_sha256").get<std::string>();
  require(hexadecimal(expected_digest, 64), "invalid physical digest");
  struct stat before{}, after{}, named{};
  require(lstat(path.c_str(), &before) == 0 && S_ISREG(before.st_mode),
          "physical capture must be a regular file");
  File file{open(path.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK)};
  require(file.descriptor >= 0 && fstat(file.descriptor, &after) == 0 &&
              unchanged(before, after),
          "physical capture changed before reading");
  constexpr std::string_view separator = "__KAFKA_RECORD_END__";
  Hash raw_hash, physical_hash;
  std::uint64_t bytes = 0, count = 0;
  std::string frame;
  auto consume = [&] {
    const auto first = frame.find('\t');
    const auto second =
        frame.find('\t', first == std::string::npos ? first : first + 1);
    require(first != std::string::npos && second != std::string::npos,
            "incomplete native record fields");
    require(frame.substr(0, first) == "Offset:" + std::to_string(count),
            "unexpected native offset, gap or contaminated stdout");
    const auto identity = frame.substr(first + 1, second - first - 1);
    const auto prefix = case_id + "-order-";
    require(identity.starts_with(prefix),
            "native body differs from durable intent");
    const auto decimal = std::string_view(identity).substr(prefix.size());
    std::uint64_t sequence = 0;
    const auto parsed = std::from_chars(
        decimal.data(), decimal.data() + decimal.size(), sequence);
    require(parsed.ec == std::errc{} &&
                parsed.ptr == decimal.data() + decimal.size() &&
                decimal == std::to_string(sequence),
            "native body differs from durable intent");
    const auto payload_hash = hash(std::string_view(frame).substr(second + 1));
    require(diagnostic ||
                (expected.contains(identity) &&
                 expected.at(identity).is_string() &&
                 expected.at(identity).get<std::string>() == payload_hash),
            "native body differs from durable intent");
    require(count < expected_count,
            "independent Java/Rust physical record proofs disagree");
    std::array<char, 16> encoded{};
    for (unsigned int i = 0; i < 8; ++i) {
      encoded[7 - i] = static_cast<char>(count >> (i * 8));
      encoded[15 - i] = static_cast<char>(sequence >> (i * 8));
    }
    physical_hash.add({encoded.data(), encoded.size()});
    physical_hash.add(payload_hash);
    ++count;
  };
  std::array<char, 65536> buffer{};
  for (;;) {
    const auto size = read(file.descriptor, buffer.data(), buffer.size());
    require(size >= 0, "physical capture read failed");
    if (!size)
      break;
    raw_hash.add({buffer.data(), static_cast<std::size_t>(size)});
    bytes += static_cast<std::uint64_t>(size);
    for (ssize_t i = 0; i < size; ++i) {
      frame += buffer[static_cast<std::size_t>(i)];
      require(frame.size() <= 16 * 1024 * 1024, "native record exceeds 16 MiB");
      if (frame.ends_with(separator)) {
        frame.resize(frame.size() - separator.size());
        consume();
        frame.clear();
      }
    }
  }
  require(frame.empty(), "incomplete native record framing");
  const auto digest = physical_hash.finish();
  require(count == expected_count && digest == expected_digest,
          "independent Java/Rust physical record proofs disagree");
  require(fstat(file.descriptor, &after) == 0 &&
              lstat(path.c_str(), &named) == 0 && unchanged(before, after) &&
              unchanged(before, named) && fs::canonical(path) == path,
          "physical capture changed while reading");
  return {{"records", count},
          {"physical_sha256", digest},
          {"raw_bytes", bytes},
          {"raw_sha256", raw_hash.finish()}};
}
} // namespace orders
