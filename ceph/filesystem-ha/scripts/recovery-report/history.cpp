#include "evidence.hpp"
#include "report.hpp"
#include <cerrno>
#include <fcntl.h>
#include <map>
#include <regex>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

namespace recovery_report {
std::string_view history_source_sha256() { return REPORT_SOURCE_SHA256; }
namespace {
using namespace detail;
void valid(bool condition, const char *message) {
  if (!condition)
    throw InvalidHistory(message);
}
std::uint64_t integer(const json &value, const char *message) {
  valid(value.is_number_unsigned() ||
            (value.is_number_integer() && value.get<std::int64_t>() >= 0),
        message);
  return value.get<std::uint64_t>();
}
std::string payload_hash(std::string_view run, std::uint64_t sequence,
                         std::uint64_t size) {
  const auto seed =
      "42193:" + std::string(run) + ":" + std::to_string(sequence);
  using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
  Context context(EVP_MD_CTX_new(), EVP_MD_CTX_free);
  require(context &&
              EVP_DigestInit_ex(context.get(), EVP_shake256(), nullptr) == 1 &&
              EVP_DigestUpdate(context.get(), seed.data(), seed.size()) == 1,
          "SHAKE256 initialization failed");
  std::vector<unsigned char> payload(size);
  require(EVP_DigestFinalXOF(context.get(), payload.data(), payload.size()) ==
              1,
          "SHAKE256 payload failed");
  std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
  unsigned length = 0;
  require(EVP_Digest(payload.data(), payload.size(), bytes.data(), &length,
                     EVP_sha256(), nullptr) == 1 &&
              length == 32,
          "SHA256 payload failed");
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < length; ++i)
    out << std::setw(2) << static_cast<unsigned>(bytes[i]);
  return out.str();
}
struct File {
  int fd;
  ~File() {
    if (fd >= 0)
      close(fd);
  }
};
bool unchanged(const struct stat &a, const struct stat &b) {
#ifdef __APPLE__
  const auto am = a.st_mtimespec, bm = b.st_mtimespec;
  const auto ac = a.st_ctimespec, bc = b.st_ctimespec;
#else
  const auto am = a.st_mtim, bm = b.st_mtim;
  const auto ac = a.st_ctim, bc = b.st_ctim;
#endif
  return a.st_dev == b.st_dev && a.st_ino == b.st_ino &&
         a.st_size == b.st_size && am.tv_sec == bm.tv_sec &&
         am.tv_nsec == bm.tv_nsec && ac.tv_sec == bc.tv_sec &&
         ac.tv_nsec == bc.tv_nsec;
}
struct Attempt {
  std::uint64_t size;
  std::string sha;
  bool completed = false;
};
} // namespace

nlohmann::json history(const std::filesystem::path &root,
                       const std::filesystem::path &path,
                       const std::string &run) {
  valid(std::regex_match(run, std::regex("[0-9a-f]{32}")),
        "Invalid run identity");
  const auto selected = owned(path, root);
  struct stat before{}, opened{}, after{}, named{};
  require(lstat(selected.c_str(), &before) == 0 && S_ISREG(before.st_mode),
          "Invalid witness file");
  File file{
      open(selected.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)};
  require(file.fd >= 0 && fstat(file.fd, &opened) == 0 &&
              unchanged(before, opened),
          "Witness changed before read");
  char last = 0;
  require(before.st_size > 0 &&
              pread(file.fd, &last, 1, before.st_size - 1) == 1 && last == '\n',
          "Incomplete or absent witness");
  using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
  Context raw(EVP_MD_CTX_new(), EVP_MD_CTX_free);
  require(raw && EVP_DigestInit_ex(raw.get(), EVP_sha256(), nullptr) == 1,
          "Witness SHA initialization failed");
  std::map<std::uint64_t, Attempt> attempts;
  std::uint64_t acks = 0, acknowledged_bytes = 0;
  std::string line;
  const auto consume = [&] {
    try {
      const auto row = json::parse(line);
      const auto sequence = integer(row.at("sequence"), "Invalid sequence");
      const auto expected_path =
          "/objects/" + run + "/" + std::to_string(sequence);
      valid(row.at("path") == expected_path && row.at("run") == run,
            "Witness path/identity mismatch");
      const auto size = integer(row.at("bytes"), "Invalid payload size");
      valid(size >= 1 && size <= 16777216, "Invalid payload size");
      const auto before = attempts.find(sequence);
      // An outcome repeats the same deterministic payload. Reuse the
      // independently checked attempt hash, rather than generating and hashing
      // its body twice.
      const auto expected =
          before != attempts.end() && before->second.size == size
              ? before->second.sha
              : payload_hash(run, sequence, size);
      require(row.at("sha256") == expected,
              "Payload differs from independent SHAKE/SHA256 oracle");
      const auto event = row.at("event").get<std::string>();
      if (event == "attempt") {
        valid(attempts.emplace(sequence, Attempt{size, expected}).second,
              "Duplicate attempt");
      } else if (event == "ack" || event == "ambiguous") {
        valid(before != attempts.end() && !before->second.completed,
              "Outcome without unique prior attempt");
        valid(size == before->second.size && expected == before->second.sha,
              "Outcome differs from attempt");
        before->second.completed = true;
        if (event == "ack") {
          add(acks, 1);
          add(acknowledged_bytes, size);
        }
      } else {
        throw InvalidHistory("Unknown publication event");
      }
    } catch (const json::exception &error) {
      throw InvalidHistory(error.what());
    }
  };
  bool previous_cr = false;
  std::array<char, 65536> buffer{};
  for (;;) {
    ssize_t count;
    do {
      count = read(file.fd, buffer.data(), buffer.size());
    } while (count < 0 && errno == EINTR);
    require(count >= 0, "Witness read failed");
    if (count == 0)
      break;
    require(EVP_DigestUpdate(raw.get(), buffer.data(), count) == 1,
            "Witness SHA update failed");
    for (ssize_t i = 0; i < count; ++i) {
      const auto c = buffer[static_cast<std::size_t>(i)];
      last = c;
      valid(c != '\0', "Raw NUL in witness JSON");
      if (c == '\n' && previous_cr) {
        previous_cr = false;
        continue;
      }
      if (c == '\r' || c == '\n') {
        consume();
        line.clear();
        previous_cr = c == '\r';
      } else {
        previous_cr = false;
        require(line.size() < 32 * 1024 * 1024, "Oversized witness record");
        line += c;
      }
    }
  }
  require(line.empty() && last == '\n', "Incomplete or absent witness");
  require(fstat(file.fd, &after) == 0 && lstat(selected.c_str(), &named) == 0 &&
              unchanged(before, after) && unchanged(before, named) &&
              owned(selected, root) == selected,
          "Witness changed during read");
  std::array<unsigned char, 32> digest{};
  unsigned length = 0;
  require(EVP_DigestFinal_ex(raw.get(), digest.data(), &length) == 1 &&
              length == 32,
          "Witness SHA finalization failed");
  std::ostringstream checksum;
  checksum << std::hex << std::setfill('0');
  for (const auto byte : digest)
    checksum << std::setw(2) << static_cast<unsigned>(byte);
  return {
      {"summary",
       {{"attempts", attempts.size()},
        {"acks", acks},
        {"ambiguous_or_incomplete", attempts.size() - acks},
        {"acknowledged_bytes", acknowledged_bytes}}},
      {"journal_sha256", checksum.str()},
      {"identity",
       {{"device", before.st_dev},
        {"inode", before.st_ino},
        {"size", before.st_size},
#ifdef __APPLE__
        {"mtime", {before.st_mtimespec.tv_sec, before.st_mtimespec.tv_nsec}},
        {"ctime", {before.st_ctimespec.tv_sec, before.st_ctimespec.tv_nsec}}
#else
        {"mtime", {before.st_mtim.tv_sec, before.st_mtim.tv_nsec}},
        {"ctime", {before.st_ctim.tv_sec, before.st_ctim.tv_nsec}}
#endif
       }}};
}
} // namespace recovery_report
