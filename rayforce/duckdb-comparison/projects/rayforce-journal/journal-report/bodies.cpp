#include "evidence.hpp"
#include "report.hpp"
#include <cerrno>
#include <charconv>
#include <fcntl.h>
#include <limits>
#include <optional>
#include <set>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

namespace journal_report {
namespace {
using namespace evidence;
using Row = std::array<std::int64_t, 6>;

void physical(const fs::path &path) {
  require(path.is_absolute() && path == path.lexically_normal(),
          "body proof requires normalized absolute paths");
  for (const auto &part : path)
    require(part != "..", "parent traversal in body proof path");
  for (auto at = path;; at = at.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(at)), "linked body proof path");
    if (at == at.root_path())
      break;
  }
}
bool unchanged(const struct stat &a, const struct stat &b) {
#ifdef __APPLE__
  const auto am = a.st_mtimespec, bm = b.st_mtimespec, ac = a.st_ctimespec,
             bc = b.st_ctimespec;
#else
  const auto am = a.st_mtim, bm = b.st_mtim, ac = a.st_ctim, bc = b.st_ctim;
#endif
  return S_ISREG(b.st_mode) && a.st_dev == b.st_dev && a.st_ino == b.st_ino &&
         a.st_size == b.st_size && am.tv_sec == bm.tv_sec &&
         am.tv_nsec == bm.tv_nsec && ac.tv_sec == bc.tv_sec &&
         ac.tv_nsec == bc.tv_nsec;
}
// Fixed six-BIGINT native exporter, not a general CSV reader. Hash the exact
// bytes from this descriptor, including original line endings and final
// newline.
class BodyFile {
  fs::path path;
  int fd = -1;
  struct stat before{};
  Sha256 checksum;
  std::array<char, 65536> buffer{};
  std::size_t position = 0, available = 0;
  std::uint64_t remaining = 0;
  bool ended = false, after_cr = false;

  std::optional<char> byte() {
    if (position == available) {
      if (remaining == 0) {
        ended = true;
        return std::nullopt;
      }
      const auto wanted = static_cast<std::size_t>(
          std::min<std::uint64_t>(remaining, buffer.size()));
      ssize_t count;
      do {
        count = ::read(fd, buffer.data(), wanted);
      } while (count < 0 && errno == EINTR);
      require(count > 0, "native body export shortened or read failed");
      remaining -= static_cast<std::uint64_t>(count);
      position = 0;
      available = static_cast<std::size_t>(count);
      checksum.update({buffer.data(), available});
    }
    return buffer[position++];
  }

public:
  explicit BodyFile(const fs::path &input) : path(input) {
    physical(path);
    struct stat named{};
    require(::lstat(path.c_str(), &named) == 0 && S_ISREG(named.st_mode),
            "body proof requires a regular file");
    fd = ::open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    require(fd >= 0, "cannot open native body export");
    if (::fstat(fd, &before) != 0 || before.st_size < 0 ||
        !unchanged(named, before)) {
      ::close(fd);
      fd = -1;
      throw std::runtime_error("native body export changed before open");
    }
    remaining = static_cast<std::uint64_t>(before.st_size);
  }
  ~BodyFile() {
    if (fd >= 0)
      ::close(fd);
  }
  BodyFile(const BodyFile &) = delete;
  BodyFile &operator=(const BodyFile &) = delete;
  std::optional<std::string> line() {
    std::string result;
    while (const auto c = byte()) {
      if (after_cr) {
        after_cr = false;
        if (*c == '\n')
          continue;
      }
      if (*c == '\n' || *c == '\r') {
        after_cr = *c == '\r';
        return result;
      }
      require(result.size() < 128, "oversized six-BIGINT export row");
      result += *c;
    }
    if (result.empty())
      return std::nullopt;
    return result;
  }
  std::string finish() {
    require(ended && position == available,
            "body export was not fully consumed");
    struct stat after{}, named{};
    require(::fstat(fd, &after) == 0 && ::lstat(path.c_str(), &named) == 0 &&
                unchanged(before, after) && unchanged(before, named),
            "native body export changed during proof");
    physical(path);
    return checksum.finish();
  }
};
std::int64_t bigint(const json &value) {
  require(value.is_number_integer() &&
              (!value.is_number_unsigned() ||
               value.get<std::uint64_t>() <= INT64_MAX),
          "witness body requires signed BIGINT values");
  return value.get<std::int64_t>();
}
Row body(std::string_view text) {
  Row result{};
  for (std::size_t i = 0; i < result.size(); ++i) {
    const auto separator = text.find(',');
    require((i + 1 == result.size()) == (separator == text.npos),
            "native export must contain exactly six BIGINT columns");
    const auto token = text.substr(0, separator);
    const auto end = token.data() + token.size();
    const auto parsed = std::from_chars(token.data(), end, result[i]);
    require(!token.empty() && parsed.ec == std::errc{} && parsed.ptr == end &&
                std::to_string(result[i]) == token,
            "noncanonical or overflowing BIGINT export field");
    if (separator != text.npos)
      text.remove_prefix(separator + 1);
  }
  return result;
}
struct Intent {
  Row row;
  bool completed = false, acknowledged = false, seen = false;
};
} // namespace

std::string_view body_source_sha256() { return JOURNAL_SOURCE_SHA256; }
json reconcile_bodies(const fs::path &seed, const fs::path &exported,
                      std::istream &events) {
  constexpr std::size_t witness_limit = 64 * 1024 * 1024;
  std::string witness;
  std::array<char, 65536> block{};
  while (events.read(block.data(), block.size()) || events.gcount()) {
    require(witness.size() + static_cast<std::size_t>(events.gcount()) <=
                witness_limit,
            "body witness exceeds 64 MiB");
    witness.append(block.data(), static_cast<std::size_t>(events.gcount()));
  }
  require(events.eof() && !events.bad(), "body witness read failed");
  require(witness.find('\0') == witness.npos, "raw NUL in body witness");
  std::vector<std::set<std::string>> keys;
  const auto history = json::parse(
      witness, [&](int depth, json::parse_event_t phase, json &value) {
        require(depth <= 64, "body witness exceeds nesting limit");
        if (phase == json::parse_event_t::object_start)
          keys.emplace_back();
        else if (phase == json::parse_event_t::object_end)
          keys.pop_back();
        else if (phase == json::parse_event_t::key)
          require(keys.back().insert(value.get<std::string>()).second,
                  "duplicate body witness field");
        return true;
      });
  require(history.is_array(), "expected complete witness event array");
  std::map<std::int64_t, Intent> intents;
  std::uint64_t acknowledged = 0;
  for (const auto &event : history) {
    const auto kind = event.at("kind").get<std::string>();
    if (kind == "intent") {
      const auto id = bigint(event.at("id"));
      const auto &raw = event.at("row");
      require(raw.is_array() && raw.size() == Row{}.size(),
              "witness intent requires six BIGINT columns");
      Row row{};
      std::transform(raw.begin(), raw.end(), row.begin(), bigint);
      require(row.front() == id, "witness intent ID differs from body");
      require(intents.emplace(id, Intent{row}).second,
              "witness reused an operation ID");
    } else if (kind == "write") {
      const auto id = bigint(event.at("id"));
      auto intent = intents.find(id);
      require(intent != intents.end() && !intent->second.completed,
              "write has no unique preceding intent");
      intent->second.completed = true;
      require(event.at("status").is_string(), "write status must be a string");
      if (event.at("status") == "ok") {
        intent->second.acknowledged = true;
        ++acknowledged;
      }
    }
  }
  BodyFile source(seed), output(exported);
  const auto header = source.line(), output_header = output.line();
  require(header && *header == "id,customer,symbol,day,qty,price" &&
              output_header == header,
          "export schema differs");
  std::uint64_t seed_rows = 0;
  std::optional<std::int64_t> previous;
  while (const auto expected = source.line()) {
    const auto row = body(*expected);
    require(!previous || row.front() > *previous,
            "seed IDs must be strictly increasing and unique");
    previous = row.front();
    require(!intents.contains(row.front()), "live intent overlaps seed ID");
    require(output.line() == expected, "seed body lost, duplicated or changed");
    ++seed_rows;
  }
  std::uint64_t seen = 0, unacknowledged = 0;
  while (const auto actual = output.line()) {
    const auto row = body(*actual);
    auto intent = intents.find(row.front());
    require(intent != intents.end() && !intent->second.seen &&
                intent->second.row == row,
            "unexpected, duplicate or corrupt live body");
    intent->second.seen = true;
    ++seen;
    if (!intent->second.acknowledged)
      ++unacknowledged;
  }
  for (const auto &[id, intent] : intents) {
    (void)id;
    require(!intent.acknowledged || intent.seen, "acknowledged bodies missing");
  }
  source.finish();
  const auto digest = output.finish();
  return {{"seed_rows_verified", seed_rows},
          {"intents", intents.size()},
          {"acknowledged", acknowledged},
          {"live_rows_verified", seen},
          {"applied_unacknowledged_intents", unacknowledged},
          {"acknowledged_loss", 0},
          {"wrong_or_duplicate_bodies", 0},
          {"export_sha256", digest}};
}
} // namespace journal_report
