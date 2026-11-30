// Read-only verifier for the integer/string SDK export schema, not Lance files.
#include <algorithm>
#include <array>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <limits>
#include <map>
#include <memory>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <set>
#include <stdexcept>
#include <string>
#include <vector>
#include <zlib.h>
using json = nlohmann::json;
namespace fs = std::filesystem;
namespace {
constexpr std::size_t limit = 4 * 1024 * 1024;
void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
class Digest {
  std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)> context{
      EVP_MD_CTX_new(), EVP_MD_CTX_free};

public:
  Digest() {
    require(context &&
                EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) == 1,
            "initialize SHA256");
  }
  void update(const char *bytes, std::size_t size) {
    require(EVP_DigestUpdate(context.get(), bytes, size) == 1, "update SHA256");
  }
  std::string finish() {
    std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
    unsigned int size{};
    require(EVP_DigestFinal_ex(context.get(), bytes.data(), &size) == 1 &&
                size == 32,
            "finish SHA256");
    constexpr char hex[] = "0123456789abcdef";
    std::string result;
    for (unsigned int index = 0; index < size; ++index) {
      result += hex[bytes[index] >> 4];
      result += hex[bytes[index] & 15];
    }
    return result;
  }
};
void ancestry(const fs::path &path) {
  for (auto parent = path;; parent = parent.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(parent)),
            "linked catalog evidence");
    if (parent == parent.root_path())
      break;
  }
}
std::ifstream open(const fs::path &path) {
  ancestry(path);
  require(fs::is_regular_file(path), "missing or nonregular catalog evidence");
  std::ifstream stream(path, std::ios::binary);
  require(bool(stream), "cannot read catalog evidence");
  return stream;
}
std::uint64_t integer(const json &value) {
  require(value.is_number_unsigned() ||
              (value.is_number_integer() && value.get<std::int64_t>() >= 0),
          "expected exact nonnegative 64-bit integer");
  return value.get<std::uint64_t>();
}
json parse(const std::string &text) {
  require(text.find('\0') == text.npos, "NUL in JSON evidence");
  std::vector<std::set<std::string>> keys;
  return json::parse(text, [&](int, json::parse_event_t event, json &value) {
    if (event == json::parse_event_t::object_start)
      keys.emplace_back();
    else if (event == json::parse_event_t::object_end)
      keys.pop_back();
    else if (event == json::parse_event_t::key)
      require(keys.back().insert(value.get<std::string>()).second,
              "duplicate JSON evidence field");
    return true;
  });
}
// SDK rows contain integer inventory fields and text/vector fingerprints.
// Reject floats (including out-of-range integers parsed as doubles) rather than
// silently changing Python's canonical JSON number representation.
void integer_schema(const json &value) {
  require(!value.is_number_float(),
          "floating JSON fields are outside the SDK export schema");
  if (value.is_structured())
    for (const auto &child : value)
      integer_schema(child);
}
std::string canonical(const json &value) {
  integer_schema(value);
  const auto encoded = value.dump(-1, ' ', true);
  // Python ensure_ascii also escapes DEL; nlohmann escapes non-ASCII only.
  std::string result;
  for (const auto byte : encoded)
    if (byte == '\x7f')
      result += "\\u007f";
    else
      result += byte;
  return result + '\n';
}
template <class Accept> class Lines {
  std::string pending;
  Accept accept;

public:
  explicit Lines(Accept consumer) : accept(std::move(consumer)) {}
  void append(const char *bytes, std::size_t size) {
    for (std::size_t index = 0; index < size; ++index) {
      if (bytes[index] == '\n') {
        accept(parse(pending));
        pending.clear();
      } else {
        require(pending.size() < limit, "oversized catalog evidence line");
        pending += bytes[index];
      }
    }
  }
  void finish() {
    require(pending.empty(), "incomplete catalog evidence line");
  }
};
template <class Accept> void journal(const fs::path &path, Accept accept) {
  auto stream = open(path);
  Lines lines(accept);
  std::array<char, 65536> bytes{};
  while (stream.read(bytes.data(), bytes.size()) || stream.gcount())
    lines.append(bytes.data(), static_cast<std::size_t>(stream.gcount()));
  require(stream.eof() && !stream.bad(), "journal read failed");
  lines.finish();
}
template <class Accept>
std::string gzip_rows(const fs::path &path, Accept accept) {
  auto stream = open(path);
  Digest raw;
  z_stream state{};
  require(inflateInit2(&state, 15 + 16) == Z_OK, "initialize gzip reader");
  struct End {
    z_stream &state;
    ~End() { inflateEnd(&state); }
  } end{state};
  std::array<unsigned char, 65536> input{}, output{};
  Lines lines(accept);
  bool complete = false;
  for (;;) {
    if (!state.avail_in) {
      stream.read(reinterpret_cast<char *>(input.data()), input.size());
      const auto size = stream.gcount();
      if (!size)
        break;
      raw.update(reinterpret_cast<const char *>(input.data()),
                 static_cast<std::size_t>(size));
      state.next_in = input.data();
      state.avail_in = static_cast<unsigned int>(size);
    }
    if (complete) {
      // Python gzip permits zero padding after/between complete members. Keep
      // it in the raw digest, but do not feed padding to the next gzip header.
      while (state.avail_in && *state.next_in == 0) {
        ++state.next_in;
        --state.avail_in;
      }
      if (!state.avail_in)
        continue;
      const auto remaining = state.avail_in;
      auto *next = state.next_in;
      require(inflateReset2(&state, 15 + 16) == Z_OK, "reset gzip member");
      state.next_in = next;
      state.avail_in = remaining;
      complete = false;
    }
    state.next_out = output.data();
    state.avail_out = static_cast<unsigned int>(output.size());
    const auto status = inflate(&state, Z_NO_FLUSH);
    lines.append(reinterpret_cast<const char *>(output.data()),
                 output.size() - state.avail_out);
    require(status == Z_OK || status == Z_STREAM_END, "corrupt gzip export");
    complete = status == Z_STREAM_END;
  }
  require(stream.eof() && !stream.bad() && complete, "truncated gzip export");
  lines.finish();
  return raw.finish();
}
json audit(const fs::path &root, const json &request) {
  ancestry(root);
  require(fs::is_directory(root), "catalog evidence root missing");
  const auto &report = request.at("report");
  require(report.at("scope") == "views-of-one-shared-catalog",
          "invalid catalog view scope");
  const auto documents = integer(request.at("documents"));
  require(documents <= std::numeric_limits<std::uint64_t>::max() / 384,
          "vector coordinate coverage overflow");
  require(request.at("members").is_array(), "required views must be an array");
  std::set<std::string> members;
  for (const auto &member : request.at("members"))
    require(members.insert(member.get<std::string>()).second,
            "duplicate required view");
  const auto &views = report.at("views");
  require(views.is_object() && !members.empty() &&
              views.size() == members.size(),
          "invalid or incomplete catalog-view proof");
  for (const auto &[host, value] : views.items()) {
    (void)value;
    require(members.contains(host), "unexpected catalog view");
  }
  std::map<std::string, std::uint64_t> floors;
  const auto cases = root / "cases";
  if (fs::symlink_status(cases).type() != fs::file_type::not_found) {
    ancestry(cases);
    require(fs::is_directory(cases), "cases must be a real directory");
    std::vector<fs::path> witnesses;
    for (const auto &entry : fs::directory_iterator(cases)) {
      ancestry(entry.path());
      if (!entry.is_directory())
        continue;
      const auto path = entry.path() / "writer.jsonl";
      if (fs::exists(path) || fs::is_symlink(fs::symlink_status(path)))
        witnesses.push_back(path);
    }
    std::sort(witnesses.begin(), witnesses.end());
    for (const auto &path : witnesses)
      journal(path, [&](const json &event) {
        if (event.at("stage") == "ack")
          for (const auto &row : event.at("rows")) {
            const auto id = row.at("id").get<std::string>();
            floors[id] = std::max(floors[id], integer(row.at("version")));
          }
      });
  }
  json results = json::object();
  std::set<std::string> logical_hashes;
  for (const auto &[host, info] : views.items()) {
    require(integer(info.at("rows")) == documents &&
                integer(info.at("vector_coordinates")) == documents * 384,
            "native row/vector coverage differs from input manifest");
    const auto raw_name = info.at("raw").get<std::string>();
    require(raw_name.find('\0') == raw_name.npos, "NUL in native export path");
    const fs::path name(raw_name);
    require(!name.empty() && name != "." && name != ".." &&
                name.filename() == name,
            "unsafe native export path");
    const auto path = root / name;
    Digest logical;
    std::uint64_t count = 0, visible = 0;
    const auto raw_hash = gzip_rows(path, [&](const json &row) {
      require(row.at("id") == std::to_string(count),
              "missing, duplicate or reordered exported product");
      const auto version = integer(row.at("version"));
      const auto found = floors.find(std::to_string(count));
      const auto floor = found == floors.end() ? 0 : found->second;
      require(version >= floor, "export regressed below acknowledged version");
      visible += version > floor;
      const auto hash = row.at("vector_sha256").get<std::string>();
      require(hash.size() == 64 &&
                  hash.find_first_not_of("0123456789abcdef") == hash.npos,
              "invalid vector fingerprint");
      const auto body = canonical(row);
      logical.update(body.data(), body.size());
      require(count < documents, "export exceeds declared row count");
      ++count;
    });
    require(raw_hash == info.at("raw_sha256").get<std::string>(),
            "native export bytes changed");
    require(count == documents, "truncated native row export");
    const auto hash = logical.finish();
    logical_hashes.insert(hash);
    results[host] = {{"rows", count},
                     {"logical_sha256", hash},
                     {"visible_latest_nonack_versions", visible}};
  }
  require(logical_hashes.size() == 1, "catalog views differ at quiescence");
  return {{"scope", "views-of-one-shared-catalog"},
          {"views", results},
          {"all_required_views_identical", true}};
}
} // namespace
int main(int argc, char **argv) {
  try {
    if (argc == 2 && std::string(argv[1]) == "source-sha256") {
      std::cout << VIEW_SOURCE_SHA256 << '\n';
    } else {
      require(argc == 3 && std::string(argv[1]) == "audit",
              "usage: lancedb-view-audit audit ROOT < REQUEST");
      std::string body;
      std::array<char, 65536> bytes{};
      while (std::cin.read(bytes.data(), bytes.size()) || std::cin.gcount()) {
        require(body.size() + static_cast<std::size_t>(std::cin.gcount()) <=
                    limit,
                "oversized catalog audit request");
        body.append(bytes.data(), std::cin.gcount());
      }
      require(std::cin.eof() && !std::cin.bad(), "request read failed");
      const fs::path root(argv[2]);
      require(root.is_absolute() && root == root.lexically_normal(),
              "catalog evidence root must be a normalized absolute path");
      std::cout << audit(root, parse(body)).dump(2) << '\n';
    }
    require(bool(std::cout << std::flush), "catalog proof output failed");
    return 0;
  } catch (const std::exception &error) {
    std::cerr << "lancedb-view-audit: " << error.what() << '\n';
    return 1;
  }
}
