#include "report.hpp"

#include <archive.h>
#include <archive_entry.h>
#include <array>
#include <cerrno>
#include <fcntl.h>
#include <iomanip>
#include <map>
#include <memory>
#include <openssl/evp.h>
#include <set>
#include <sstream>
#include <stdexcept>
#include <sys/stat.h>
#include <system_error>
#include <unistd.h>
#include <vector>

namespace backup {
std::string_view archive_source_sha256() { return REPORT_SOURCE_SHA256; }

namespace {
namespace fs = std::filesystem;
using nlohmann::json;
constexpr auto journal_limit = 16 * 1024 * 1024;
constexpr auto body_limit = 16 * 1024 * 1024;

void require(bool condition, const char *error) {
  if (!condition)
    throw std::runtime_error(error);
}

bool id(const std::string_view value) {
  return value.size() == 32 &&
         value.find_first_not_of("0123456789abcdef") == value.npos;
}

std::uint64_t number(const json &value) {
  if (value.is_number_unsigned())
    return value.get<std::uint64_t>();
  require(value.is_number_integer() && value.get<std::int64_t>() >= 0,
          "Invalid nonnegative archive counter");
  return value.get<std::uint64_t>();
}

fs::path owned(const fs::path &path, const fs::path &root) {
  const auto absolute = fs::absolute(path);
  const auto relative = absolute.lexically_relative(root);
  require(!relative.empty() && relative != "." && *relative.begin() != ".." &&
              fs::canonical(absolute) == absolute &&
              fs::is_regular_file(absolute),
          "Expected a regular unlinked file in owned backup results");
  return absolute;
}

fs::path results(const fs::path &root) {
  const auto folder = fs::absolute(root) / "results";
  require(fs::canonical(folder) == folder && fs::is_directory(folder),
          "Expected owned backup results");
  return folder;
}

timespec modified(const struct stat &info) {
#ifdef __APPLE__
  return info.st_mtimespec;
#else
  return info.st_mtim;
#endif
}
timespec changed(const struct stat &info) {
#ifdef __APPLE__
  return info.st_ctimespec;
#else
  return info.st_ctim;
#endif
}
bool same_file(const struct stat &a, const struct stat &b) {
  const auto am = modified(a), bm = modified(b);
  const auto ac = changed(a), bc = changed(b);
  return a.st_dev == b.st_dev && a.st_ino == b.st_ino &&
         a.st_size == b.st_size && am.tv_sec == bm.tv_sec &&
         am.tv_nsec == bm.tv_nsec && ac.tv_sec == bc.tv_sec &&
         ac.tv_nsec == bc.tv_nsec;
}

class File {
public:
  explicit File(const fs::path &path) : path_(path) {
    fd_ = ::open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (fd_ < 0)
      throw std::system_error(errno, std::generic_category(), path.string());
    if (::fstat(fd_, &before_) != 0 || !S_ISREG(before_.st_mode) ||
        before_.st_size < 0) {
      ::close(fd_);
      throw std::runtime_error("Cannot open regular backup evidence");
    }
  }
  ~File() { ::close(fd_); }
  File(const File &) = delete;
  File &operator=(const File &) = delete;

  int fd() const { return fd_; }
  std::uint64_t size() const { return before_.st_size; }
  json identity() const {
    const auto mtime = modified(before_), ctime = changed(before_);
    return {{"device", before_.st_dev},
            {"inode", before_.st_ino},
            {"size", before_.st_size},
            {"mtime", {mtime.tv_sec, mtime.tv_nsec}},
            {"ctime", {ctime.tv_sec, ctime.tv_nsec}}};
  }
  void unchanged() const {
    struct stat descriptor{}, pathname{};
    require(::fstat(fd_, &descriptor) == 0 &&
                ::lstat(path_.c_str(), &pathname) == 0 &&
                !S_ISLNK(pathname.st_mode) && fs::canonical(path_) == path_ &&
                same_file(before_, descriptor) && same_file(before_, pathname),
            "Backup evidence changed during read");
  }
  std::size_t read(char *buffer, std::size_t size) const {
    ssize_t count;
    do {
      count = ::read(fd_, buffer, size);
    } while (count < 0 && errno == EINTR);
    if (count < 0)
      throw std::system_error(errno, std::generic_category(), path_.string());
    return static_cast<std::size_t>(count);
  }

private:
  fs::path path_;
  int fd_;
  struct stat before_{};
};

std::string small_file(const File &file) {
  require(file.size() > 0 && file.size() <= journal_limit,
          "Missing or oversized backup evidence");
  std::string text(file.size(), '\0');
  for (std::size_t offset = 0; offset < text.size();) {
    const auto size = file.read(text.data() + offset, text.size() - offset);
    require(size > 0, "Truncated backup evidence");
    offset += size;
  }
  file.unchanged();
  return text;
}

json parse_json(std::string_view text) {
  require(text.find('\0') == text.npos, "Raw NUL in archive JSON evidence");
  return json::parse(text);
}

using Digest = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
Digest context(const EVP_MD *algorithm) {
  Digest result(EVP_MD_CTX_new(), EVP_MD_CTX_free);
  require(result && EVP_DigestInit_ex(result.get(), algorithm, nullptr) == 1,
          "Cannot initialize archive digest");
  return result;
}
void update(const Digest &digest, const void *data, std::size_t bytes) {
  require(EVP_DigestUpdate(digest.get(), data, bytes) == 1,
          "Cannot hash archive bytes");
}
std::string finish(const Digest &digest) {
  std::array<unsigned char, 32> bytes{};
  unsigned size = 0;
  require(EVP_DigestFinal_ex(digest.get(), bytes.data(), &size) == 1 &&
              size == bytes.size(),
          "Cannot finish archive digest");
  std::ostringstream text;
  text << std::hex << std::setfill('0');
  for (const auto byte : bytes)
    text << std::setw(2) << static_cast<unsigned>(byte);
  return text.str();
}
std::string sha256(const void *data, std::size_t bytes) {
  auto digest = context(EVP_sha256());
  update(digest, data, bytes);
  return finish(digest);
}
std::string file_sha256(const File &file) {
  auto digest = context(EVP_sha256());
  std::array<char, 65536> buffer{};
  while (const auto size = file.read(buffer.data(), buffer.size()))
    update(digest, buffer.data(), size);
  require(::lseek(file.fd(), 0, SEEK_SET) == 0, "Cannot rewind backup archive");
  return finish(digest);
}
std::string expected_body(std::string_view run, std::string_view sequence,
                          std::size_t size) {
  const auto label = "42193:" + std::string(run) + ":" + std::string(sequence);
  auto shake = context(EVP_shake256());
  update(shake, label.data(), label.size());
  std::vector<unsigned char> body(size);
  require(EVP_DigestFinalXOF(shake.get(), body.data(), body.size()) == 1,
          "Cannot derive independent expected archive body");
  return sha256(body.data(), body.size());
}

struct Body {
  std::uint64_t bytes;
  std::string hash;
  bool operator==(const Body &) const = default;
};
struct Attempt {
  Body expected;
  std::string outcome;
};
struct Archive {
  std::string journal;
  std::map<std::string, Body> bodies;
};

Archive read_tar(const File &file) {
  std::unique_ptr<struct archive, decltype(&archive_read_free)> tar(
      archive_read_new(), archive_read_free);
  require(tar && archive_read_support_filter_none(tar.get()) == ARCHIVE_OK &&
              archive_read_support_format_tar(tar.get()) == ARCHIVE_OK &&
              archive_read_open_fd(tar.get(), file.fd(), 65536) == ARCHIVE_OK,
          "Cannot open uncompressed backup TAR");
  Archive result;
  std::set<std::string> names;
  struct archive_entry *entry = nullptr;
  for (int state;
       (state = archive_read_next_header(tar.get(), &entry)) != ARCHIVE_EOF;) {
    require(state == ARCHIVE_OK && entry,
            "Invalid or truncated backup TAR header");
    const auto filename = archive_entry_pathname(entry);
    require(filename, "Missing backup member pathname");
    const std::string name = filename;
    const auto type = archive_entry_filetype(entry);
    const auto bytes = archive_entry_size(entry);
    const bool directory = name == "bodies" || name == "bodies/";
    require(!archive_entry_symlink(entry) && !archive_entry_hardlink(entry) &&
                archive_entry_sparse_count(entry) == 0 &&
                (directory ? type == AE_IFDIR && bytes == 0
                           : type == AE_IFREG && bytes > 0),
            "Unexpected archive entry or link");
    require(names.insert(directory ? "bodies" : name).second,
            "Duplicate archive member");
    if (directory)
      continue;
    const bool journal = name == "journal.jsonl";
    std::string_view sequence(name);
    if (!journal) {
      require(sequence.starts_with("bodies/"),
              "Unexpected archive entry or link");
      sequence.remove_prefix(7);
      require(!sequence.empty() &&
                  sequence.find_first_not_of("0123456789") == sequence.npos,
              "Unexpected archive entry or link");
    }
    require(bytes <= (journal ? journal_limit : body_limit),
            "Oversized archive member");
    auto digest = context(EVP_sha256());
    std::array<char, 65536> buffer{};
    std::int64_t read = 0;
    for (;;) {
      const auto size =
          archive_read_data(tar.get(), buffer.data(), buffer.size());
      require(size >= 0 && size <= bytes - read, "Truncated backup member");
      if (size == 0)
        break;
      if (journal)
        result.journal.append(buffer.data(), size);
      else
        update(digest, buffer.data(), size);
      read += size;
    }
    require(read == bytes, "Truncated backup member");
    if (!journal)
      result.bodies.emplace(
          sequence, Body{static_cast<std::uint64_t>(bytes), finish(digest)});
  }
  return result;
}

json proof(const fs::path &path, std::string_view run,
           const std::string *witness = nullptr, json *identity = nullptr) {
  File file(path);
  const auto sha = file_sha256(file);
  const auto archive = read_tar(file);
  if (witness)
    require(archive.journal == *witness,
            "Backup witness differs from external ACK cut");
  require(!archive.journal.empty() && archive.journal.back() == '\n',
          "Truncated or missing backup witness");
  std::map<std::string, Attempt> attempts;
  std::istringstream records(archive.journal);
  for (std::string line; std::getline(records, line);) {
    const auto row = parse_json(line);
    const auto sequence = std::to_string(number(row.at("sequence")));
    const auto bytes = number(row.at("bytes"));
    require(row.at("run") == run &&
                row.at("path") ==
                    "/objects/" + std::string(run) + "/" + sequence &&
                bytes > 0 && bytes <= body_limit,
            "Backup witness path, identity or size differs");
    const auto event = row.at("event").get<std::string>();
    const Body body{bytes, row.at("sha256").get<std::string>()};
    if (event == "attempt") {
      require(expected_body(run, sequence, bytes) == body.hash,
              "Witness differs from independent corpus oracle");
      require(attempts.emplace(sequence, Attempt{body, ""}).second,
              "Duplicate witness intent");
    } else {
      auto match = attempts.find(sequence);
      require((event == "ack" || event == "ambiguous") &&
                  match != attempts.end() && match->second.outcome.empty() &&
                  match->second.expected == body,
              "Invalid or duplicate witness outcome");
      match->second.outcome = event;
    }
  }
  std::uint64_t acks = 0, bytes = 0;
  for (const auto &[sequence, attempt] : attempts) {
    if (attempt.outcome != "ack")
      continue;
    const auto body = archive.bodies.find(sequence);
    require(body != archive.bodies.end(),
            "Backup bodies do not cover exactly the ACK set");
    require(body->second == attempt.expected,
            "Actual backup bytes fail independent corpus oracle");
    ++acks;
    bytes += body->second.bytes;
  }
  require(acks > 0 && acks == archive.bodies.size(),
          "Backup bodies do not cover exactly the ACK set");
  file.unchanged();
  if (identity)
    *identity = file.identity();
  return {{"acks", acks},
          {"bytes", bytes},
          {"archive_bytes", file.size()},
          {"sha256", sha},
          {"journal_sha256",
           sha256(archive.journal.data(), archive.journal.size())},
          {"ambiguous_or_incomplete", attempts.size() - acks}};
}
json external_proof(const fs::path &folder, const fs::path &archive,
                    std::string_view run, const fs::path &witness,
                    json *identity = nullptr) {
  const auto file = owned(archive, folder / "backups");
  require(id(run) && file.filename() == std::string(run) + ".tar" &&
              id(file.parent_path().filename().string()) &&
              file.parent_path().parent_path() == folder / "backups",
          "Backup archive path identity differs");
  File external(owned(witness, folder / "exports"));
  auto journal = small_file(external);
  auto verdict = proof(file, run, &journal, identity);
  external.unchanged();
  return verdict;
}
} // namespace

json validate_archive(const fs::path &root, const fs::path &archive,
                      std::string_view run, const fs::path &witness) {
  return external_proof(results(root), archive, run, witness);
}

json backup_manifest(const fs::path &root, const json &request) {
  const auto folder = results(root);
  const auto backup = request.at("backup").get<std::string>();
  const auto &source = request.at("fixture");
  const auto &members = request.at("members");
  require(id(backup) && id(source.at("id").get<std::string>()) &&
              !source.at("fsid").get<std::string>().empty() &&
              members.is_array() && !members.empty(),
          "Invalid backup fixture or empty manifest");
  std::set<std::string> runs;
  json entries = json::array();
  std::uint64_t acks = 0, bytes = 0;
  for (const auto &member : members) {
    const auto run = member.at("run").get<std::string>();
    require(id(run) && runs.insert(run).second,
            "Invalid or duplicate backup run");
    const auto &receipts = member.at("receipts");
    require(receipts.is_array() && receipts.size() == 1,
            "Expected one guest backup transfer receipt");
    auto entry = receipts.front();
    const auto relative = fs::path("backups") / backup / (run + ".tar");
    require(entry.at("event") == "backup_archive" &&
                entry.at("path") == relative.generic_string(),
            "Guest archive path differs from backup case");
    const auto before = member.at("witness_before").get<std::string>();
    const auto after = member.at("witness_after").get<std::string>();
    json identity;
    const auto actual =
        external_proof(folder, folder / relative, run, before, &identity);
    require(entry.at("sha256") == actual.at("sha256") &&
                number(entry.at("archive_bytes")) ==
                    number(actual.at("archive_bytes")),
            "Archive differs from guest transfer receipt");
    File witness(owned(after, folder / "exports"));
    require(witness.size() <= journal_limit &&
                file_sha256(witness) ==
                    actual.at("journal_sha256").get<std::string>(),
            "ACK cut changed while backing up");
    witness.unchanged();
    File archive(owned(folder / relative, folder / "backups"));
    require(archive.identity() == identity,
            "Archive changed after native validation");
    archive.unchanged();
    const auto row_acks = number(actual.at("acks")),
               row_bytes = number(actual.at("bytes"));
    require(row_acks <= UINT64_MAX - acks && row_bytes <= UINT64_MAX - bytes,
            "Backup manifest counter overflow");
    acks += row_acks;
    bytes += row_bytes;
    entry.update(actual);
    entry["run"] = run;
    entries.push_back(std::move(entry));
  }
  const auto &audit = request.at("audit");
  require(acks == number(audit.at("total_acks")) &&
              bytes == number(audit.at("acknowledged_bytes")) &&
              runs.contains(source.at("run").get<std::string>()),
          "Backup is missing an acknowledged case");
  return {{"backup", backup},       {"source_fixture", source},
          {"entries", entries},     {"total_acks", acks},
          {"total_bytes", bytes},   {"quiescent_cut", true},
          {"file_level_only", true}};
}

json validate_manifest(const fs::path &root, const fs::path &path) {
  const auto folder = results(root);
  const auto manifest_path = owned(path, folder / "backups");
  File file(manifest_path);
  const auto manifest = parse_json(small_file(file));
  const auto backup = manifest.at("backup").get<std::string>();
  require(id(backup) &&
              manifest_path == folder / "backups" / backup / "manifest.json",
          "Manifest path identity differs");
  const auto &entries = manifest.at("entries");
  const auto &source = manifest.at("source_fixture");
  require(manifest.at("quiescent_cut") == true &&
              manifest.at("file_level_only") == true && entries.is_array() &&
              !entries.empty() && id(source.at("id").get<std::string>()) &&
              !source.at("fsid").get<std::string>().empty(),
          "Unsupported or empty backup manifest");
  std::set<std::string> runs;
  std::uint64_t acks = 0, bytes = 0;
  json archives = json::object();
  for (const auto &row : entries) {
    const auto run = row.at("run").get<std::string>();
    require(id(run) && runs.insert(run).second,
            "Invalid or duplicate backup run");
    const auto relative = fs::path("backups") / backup / (run + ".tar");
    require(row.at("path") == relative.generic_string(),
            "Backup archive path identity differs");
    const auto actual =
        proof(owned(folder / relative, manifest_path.parent_path()), run,
              nullptr, &archives[relative.generic_string()]);
    for (const auto &[name, value] : actual.items())
      require(row.at(name) == value, "Backup archive differs from manifest");
    const auto row_acks = number(row.at("acks")),
               row_bytes = number(row.at("bytes"));
    require(row_acks <= UINT64_MAX - acks && row_bytes <= UINT64_MAX - bytes,
            "Backup manifest counter overflow");
    acks += row_acks;
    bytes += row_bytes;
  }
  require(acks == number(manifest.at("total_acks")) &&
              bytes == number(manifest.at("total_bytes")) &&
              runs.contains(source.at("run").get<std::string>()),
          "Backup totals or baseline run differ from manifest");
  file.unchanged();
  return {{"manifest", manifest}, {"archives", archives}};
}
} // namespace backup
