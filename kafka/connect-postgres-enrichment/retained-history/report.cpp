#include "report.hpp"
#include <algorithm>
#include <array>
#include <cmath>
#include <fstream>
#include <functional>
#include <iomanip>
#include <map>
#include <memory>
#include <openssl/evp.h>
#include <set>
#include <sstream>
#include <stdexcept>
#include <vector>
#include <zlib.h>
namespace retained {
std::string_view source_sha256() { return RETAINED_SOURCE_SHA256; }
namespace {
namespace fs = std::filesystem;
using nlohmann::json;
void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
std::uint64_t integer(const json &v) {
  require(v.is_number_integer() &&
              (v.is_number_unsigned() || v.get<std::int64_t>() >= 0),
          "invalid nonnegative counter");
  return v.get<std::uint64_t>();
}
double number(const json &v) {
  require(v.is_number(), "invalid numeric measurement");
  const auto n = v.get<double>();
  require(std::isfinite(n), "non-finite measurement");
  return n;
}
std::uint64_t decimal(const std::string &text) {
  require(!text.empty() && text.find_first_not_of("0123456789") == text.npos,
          "invalid native integer");
  return std::stoull(text);
}
std::string encoded(const unsigned char *bytes, unsigned count) {
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < count; ++i)
    out << std::setw(2) << unsigned(bytes[i]);
  return out.str();
}
std::string hash(const std::string &bytes) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> result{};
  unsigned size = 0;
  require(EVP_Digest(bytes.data(), bytes.size(), result.data(), &size,
                     EVP_sha256(), nullptr) == 1,
          "SHA failed");
  return encoded(result.data(), size);
}
json parse_json(const std::string &body) {
  require(body.find('\0') == body.npos, "raw NUL in retained JSON evidence");
  return json::parse(body);
}
class Evidence {
  fs::path root;
  std::map<fs::path, std::string> used;
  std::set<fs::path> absent;

public:
  explicit Evidence(const fs::path &path) : root(fs::canonical(path)) {}
  fs::path safe(const fs::path &path) const {
    const auto absolute = fs::absolute(path).lexically_normal(),
               relative = absolute.lexically_relative(root);
    require(!relative.empty() && *relative.begin() != "..",
            "evidence escaped example");
    for (auto p = absolute;; p = p.parent_path()) {
      require(!fs::is_symlink(fs::symlink_status(p)), "linked evidence");
      if (p == p.root_path())
        break;
    }
    return absolute;
  }
  fs::path owned(const fs::path &path, bool directory = false) const {
    const auto p = safe(path);
    require(directory ? fs::is_directory(p) : fs::is_regular_file(p),
            "missing/non-regular evidence");
    return p;
  }
  bool present(const fs::path &path) {
    const auto p = safe(path);
    if (fs::symlink_status(p).type() == fs::file_type::not_found) {
      absent.insert(p);
      return false;
    }
    owned(p);
    return true;
  }
  std::string digest(const fs::path &path) const {
    std::ifstream input(owned(path), std::ios::binary);
    require(bool(input), "cannot hash evidence");
    using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
    Context context(EVP_MD_CTX_new(), EVP_MD_CTX_free);
    require(context &&
                EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) == 1,
            "SHA initialization failed");
    std::array<char, 65536> block{};
    while (input.read(block.data(), block.size()) || input.gcount())
      require(EVP_DigestUpdate(context.get(), block.data(), input.gcount()) ==
                  1,
              "SHA update failed");
    require(input.eof() && !input.bad(), "evidence read failed");
    std::array<unsigned char, EVP_MAX_MD_SIZE> output{};
    unsigned size = 0;
    require(EVP_DigestFinal_ex(context.get(), output.data(), &size) == 1,
            "SHA finalization failed");
    return encoded(output.data(), size);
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
      require(body.size() + input.gcount() <= 32 * 1024 * 1024,
              "retained evidence exceeds 32 MiB");
      body.append(block.data(), input.gcount());
    }
    require(input.eof() && !input.bad() && hash(body) == expected,
            "evidence changed before parsing");
    return body;
  }
  json get(const fs::path &path) { return parse_json(bytes(path)); }
  fs::path local(const fs::path &base, const std::string &name,
                 bool directory = false) const {
    const fs::path relative(name);
    require(!relative.empty() && !relative.is_absolute() &&
                std::find(relative.begin(), relative.end(), "..") ==
                    relative.end(),
            "invalid relative evidence path");
    return owned(base / relative, directory);
  }
  void finish() const {
    for (const auto &p : absent)
      require(fs::symlink_status(safe(p)).type() == fs::file_type::not_found,
              "previously absent evidence appeared");
    for (const auto &[p, expected] : used)
      require(digest(p) == expected, "evidence changed during reduction");
  }
};
// Strict maintained-zlib framing, also used by the Kafka history reporter.
void events(const std::string &compressed,
            const std::function<void(const json &)> &consume) {
  std::istringstream file(compressed);
  if (file.peek() == std::char_traits<char>::eof()) {
    require(!file.bad(), "journal read failed");
    return; // gzip.open also permits an empty physical file.
  }
  z_stream stream{};
  require(inflateInit2(&stream, 31) == Z_OK, "cannot initialize gzip reader");
  struct End {
    z_stream &stream;
    ~End() { inflateEnd(&stream); }
  } end{stream};
  std::array<unsigned char, 65536> input{}, output{};
  std::string line;
  bool complete = false, member = false, input_done = false;
  for (;;) {
    if (!stream.avail_in && !input_done) {
      file.read(reinterpret_cast<char *>(input.data()), input.size());
      require(!file.bad(), "journal read failed");
      stream.avail_in = static_cast<uInt>(file.gcount());
      stream.next_in = input.data();
      if (!stream.avail_in)
        input_done = true;
    }
    if (input_done && !stream.avail_in && complete)
      break;
    if (complete) {
      // Python gzip accepts zero padding between/after complete members.
      while (stream.avail_in && *stream.next_in == 0) {
        ++stream.next_in;
        --stream.avail_in;
      }
      if (!stream.avail_in)
        continue;
      require(inflateReset2(&stream, 31) == Z_OK, "cannot reset gzip reader");
      complete = false;
    }
    stream.next_out = output.data();
    stream.avail_out = output.size();
    const auto status = inflate(&stream, Z_NO_FLUSH);
    require(status == Z_OK || status == Z_STREAM_END,
            "incomplete or corrupt gzip journal");
    for (std::size_t i = 0; i < output.size() - stream.avail_out; ++i) {
      if (output[i] == '\n') {
        consume(parse_json(line));
        line.clear();
      } else {
        require(line.size() < 1024 * 1024, "journal record exceeds 1 MiB");
        line += static_cast<char>(output[i]);
      }
    }
    if (status == Z_STREAM_END) {
      complete = true;
      member = true;
    }
  }
  require(member && complete, "incomplete or corrupt gzip journal");
  if (!line.empty())
    consume(parse_json(line));
}
struct Histogram {
  std::map<double, std::uint64_t> bins;
  std::uint64_t count = 0;
  double first = 0, last = 0, gap = 0;
  void add(double seconds, double timestamp) {
    require(std::isfinite(seconds) && seconds >= 0, "invalid measured latency");
    const auto bucket = std::ceil(seconds * 1000000);
    require(std::isfinite(bucket), "latency overflow");
    ++bins[bucket];
    if (!count)
      first = timestamp;
    else
      gap = std::max(gap, timestamp - last);
    ++count;
    last = timestamp;
  }
  json summary(double duration) const {
    const auto percentile = [&](double fraction) -> json {
      const auto threshold = std::ceil(count * fraction);
      std::uint64_t accumulated = 0;
      for (const auto &[bucket, n] : bins) {
        accumulated += n;
        if (accumulated >= threshold)
          return bucket / 1000;
      }
      return nullptr;
    };
    return {
        {"count", count},
        {"rate_per_second", duration ? json(count / duration) : json(nullptr)},
        {"p50_ms", percentile(.5)},
        {"p99_ms", percentile(.99)},
        {"longest_completion_gap_seconds", gap},
        {"latency_resolution_microseconds", 1}};
  }
};
std::vector<fs::path> cases(Evidence &files, const fs::path &state) {
  std::vector<fs::path> result;
  for (const auto &entry :
       fs::directory_iterator(files.owned(state / "cases", true)))
    result.push_back(files.owned(entry.path(), true));
  require(result.size() <= 10000, "too many retained cases");
  std::sort(result.begin(), result.end());
  return result;
}
std::string identity(const json &event) {
  const auto id = event.at("id").get<std::string>();
  require(!id.empty() && id.size() <= 128, "invalid SQL operation identity");
  return id;
}
json sql(Evidence &files, const fs::path &state, const fs::path &root,
         const json &facts) {
  const auto &actual = facts.at("actual"), &phases = facts.at("phases");
  require(actual.is_object() && phases.is_array(),
          "invalid SQL snapshot/phases");
  for (const auto &[id, value] : actual.items()) {
    require(!id.empty() && id.size() <= 128, "invalid SQL snapshot identity");
    integer(value);
  }
  double previous_phase = -1;
  for (const auto &phase : phases) {
    const auto stamp = number(phase.at("time"));
    require(stamp >= previous_phase && stamp >= 0, "invalid phase clock");
    previous_phase = stamp;
    require(!phase.at("phase").get<std::string>().empty(),
            "missing phase label");
  }
  std::set<std::string> intents, completed, ambiguous;
  std::map<std::string, std::uint64_t> acknowledged;
  std::map<std::string, Histogram> histograms;
  const auto selected = cases(files, state);
  std::uint64_t records = 0;
  for (const auto &case_path : selected) {
    for (const auto *kind : {"writer", "reader"}) {
      const auto path =
          case_path / (std::string("postgres-") + kind + ".jsonl.gz");
      if (!files.present(path))
        continue;
      events(files.bytes(path), [&](const json &event) {
        require(++records <= 2000000, "SQL history exceeds2M records");
        const auto stage = event.at("stage").get<std::string>(),
                   id = identity(event);
        const double stamp = number(event.at("time"));
        require(stamp >= 0, "negative SQL event time");
        if (std::string_view(kind) == "writer") {
          if (stage == "intent")
            require(intents.insert(id).second, "duplicate SQL intent");
          else {
            require((stage == "ack" || stage == "ambiguous") &&
                        intents.contains(id) && completed.insert(id).second,
                    "SQL outcome lacks a unique preceding intent");
            if (stage == "ack")
              acknowledged[id] = integer(event.at("version"));
            else
              ambiguous.insert(id);
          }
        } else
          require(stage == "intent" || stage == "read" || stage == "read_error",
                  "unknown SQL reader stage");
        if (stage != "intent") {
          const double seconds = number(event.at("seconds"));
          require(seconds >= 0, "invalid measured latency");
          if (case_path == root) {
            std::string phase = "setup";
            for (auto p = phases.rbegin(); p != phases.rend(); ++p)
              if (number(p->at("time")) <= stamp) {
                phase = p->at("phase").get<std::string>();
                break;
              }
            histograms[phase + ":" + stage].add(seconds, stamp);
          }
        }
      });
    }
  }
  for (const auto &[id, version] : acknowledged)
    require(actual.contains(id) && integer(actual.at(id)) == version,
            "PostgreSQL lost/corrupted an acknowledged probe");
  for (const auto &[id, value] : actual.items()) {
    (void)value;
    require(intents.contains(id), "PostgreSQL has unwitnessed operations");
  }
  std::uint64_t applied = 0;
  for (const auto &id : ambiguous)
    applied += actual.contains(id);
  json summaries = json::object();
  for (const auto &[name, h] : histograms) {
    require(h.last >= h.first, "SQL observation window moved backward");
    summaries[name] = h.summary(h.last - h.first);
  }
  require(cases(files, state) == selected, "retained case inventory changed");
  return {{"acknowledged", acknowledged.size()},
          {"loss", 0},
          {"ambiguous_applied", applied},
          {"ambiguous_absent", ambiguous.size() - applied},
          {"phases", summaries}};
}
json interrupted(Evidence &files, const fs::path &state, const fs::path &root) {
  const auto path = root / "post-interruption-reconciliation.json";
  if (!files.present(path))
    return false;
  const auto receipt = files.get(path);
  require(receipt.at("original_status") == "failed" &&
              files.get(root / "failure.json").value("passed", json()) == false,
          "original interrupted failure verdict changed");
  const auto metadata = files.get(root / "experiment.json");
  std::uint64_t source_acknowledged = 0;
  for (const auto *name : {"failure.json", "experiment.json"})
    require(files.sha(root / name) ==
                receipt.at("sha256").at(name).get<std::string>(),
            "original interrupted case changed");
  for (const auto *side : {"source", "enriched"}) {
    const auto &proof = receipt.at("proofs").at(side);
    const auto directory =
        files.local(state, proof.at("path").get<std::string>(), true);
    const auto relative =
        directory.lexically_relative(root / side / "verifications");
    require(!relative.empty() && *relative.begin() != "..",
            "verification is outside the interrupted case");
    const auto report = directory / "verification.json";
    const auto body = files.bytes(report);
    require(hash(body) == proof.at("sha256").get<std::string>(),
            "post-interruption verification changed");
    const auto result = parse_json(body);
    require(proof.at("result").dump() == result.dump(),
            "embedded interrupted proof differs from its verified file");
    const auto acknowledged = integer(result.at("acknowledged"));
    if (std::string_view(side) == "source")
      source_acknowledged = acknowledged;
    else
      require(acknowledged == source_acknowledged,
              "source/enriched acknowledged counts differ");
    verify_receipt(
        result, root.filename().string(),
        metadata.at(std::string_view(side) == "source" ? "input" : "output")
            .get<std::string>(),
        std::string_view(side) == "enriched");
  }
  return true;
}
json setup(Evidence &files, const fs::path &root, const json &facts,
           bool inputs_only) {
  const bool seal = facts.at("seal").get<bool>();
  const auto receipt_path = root / "setup-only-reconciliation.json";
  if (!seal && !files.present(receipt_path))
    return {{"eligible", false}};
  const auto metadata = files.get(root / "experiment.json");
  const auto owner = facts.at("owner").get<std::string>();
  require(!owner.empty() && metadata.at("owner").at("owner") == owner,
          "setup failure belongs to a different lab");
  for (const auto *side : {"source", "enriched"})
    for (const auto *name : {"producer.jsonl.gz", "reader.jsonl.gz"})
      require(!files.present(root / side / name),
              "cannot seal a setup failure after workload journals started");
  require(files.get(root / "failure.json").value("passed", json()) == false,
          "setup receipt requires an original failed verdict");
  const auto failure = files.sha(root / "failure.json");
  const auto input = metadata.at("input").get<std::string>(),
             output = metadata.at("output").get<std::string>();
  require(!input.empty() && !output.empty() && input != output,
          "invalid setup topic identities");
  if (inputs_only)
    return {{"eligible", true}, {"input", input}, {"output", output}};
  const auto &captured = facts.at("offsets");
  require(captured.is_object() && captured.size() == 2 &&
              captured.contains(input) && captured.contains(output),
          "incomplete setup topic offsets");
  json offsets = json::object();
  for (const auto &topic : {input, output}) {
    std::istringstream lines(captured.at(topic).get<std::string>());
    json rows = json::object();
    for (std::string line; std::getline(lines, line);) {
      if (!line.empty() && line.back() == '\r')
        line.pop_back();
      const auto last = line.rfind(':'),
                 prior =
                     last == line.npos ? line.npos : line.rfind(':', last - 1);
      require(last != line.npos && prior != line.npos &&
                  line.substr(0, prior) == topic,
              "invalid setup offset topic");
      const auto p = decimal(line.substr(prior + 1, last - prior - 1)),
                 n = decimal(line.substr(last + 1));
      require(p < 6 && n == 0 && !rows.contains(std::to_string(p)),
              "failed setup has Kafka data or duplicate partitions");
      rows[std::to_string(p)] = 0;
    }
    require(rows.size() == 6, "failed setup offset coverage is incomplete");
    offsets[topic] = rows;
  }
  if (!seal) {
    const auto receipt = files.get(receipt_path);
    require(receipt.at("failure_sha256") == failure &&
                receipt.at("owner") == owner &&
                receipt.at("original_status") == "failed" &&
                receipt.at("zero_end_offsets") == offsets,
            "sealed setup failure changed");
  }
  return {{"eligible", true},
          {"fields",
           {{"original_status", "failed"},
            {"owner", owner},
            {"failure_sha256", failure},
            {"zero_end_offsets", offsets}}}};
}
} // namespace
json workload_sources(const fs::path &root, const json &tracked) {
  require(root.is_absolute() && fs::canonical(root) == root &&
              tracked.is_array(),
          "expected owned build sources and tracked file list");
  Evidence files(root);
  const auto build = files.owned(root / ".build/enrichment", true);
  std::set<fs::path> inputs;
  for (const auto &entry : fs::recursive_directory_iterator(build)) {
    require(!entry.is_symlink() &&
                (entry.is_directory() || entry.is_regular_file()),
            "linked or special materialized source");
    if (entry.is_regular_file())
      inputs.insert(entry.path());
  }
  require(!inputs.empty(), "no materialized workload sources");
  for (const auto &value : tracked) {
    const auto name = value.get<std::string>();
    const fs::path relative(name);
    require(!relative.empty() && !relative.is_absolute() &&
                relative.generic_string() == name &&
                relative.lexically_normal() == relative &&
                name.find('\0') == name.npos &&
                std::find(relative.begin(), relative.end(), "..") ==
                    relative.end() &&
                (*relative.begin() == "processor" ||
                 *relative.begin() == "proto" ||
                 relative == "enrichment-observer/Dockerfile"),
            "unexpected tracked workload source path");
    require(inputs.insert(files.owned(root / relative)).second,
            "duplicate tracked workload source");
  }
  // Docker copies processor/*.go, including additions not yet in the index.
  const auto processor = files.owned(root / "processor", true);
  for (const auto &entry : fs::directory_iterator(processor))
    if (entry.path().filename().string().ends_with(".go"))
      inputs.insert(files.owned(entry.path()));

  std::string body;
  for (const auto &path : inputs) {
    const auto name = path.lexically_relative(root).generic_string();
    const auto data = files.bytes(path);
    require(body.size() + name.size() + 1 + data.size() <= 32 * 1024 * 1024,
            "workload sources exceed 32 MiB");
    body.append(name);
    body.push_back('\0');
    body.append(data);
  }
  json definitions = {
      {"docker-compose.yml", files.sha(root / "docker-compose.yml")}};
  for (const auto *name : {".dockerignore", "processor/Dockerfile.dockerignore",
                           "enrichment-observer/Dockerfile.dockerignore"}) {
    const auto path = root / name;
    definitions[name] =
        files.present(path) ? json(files.sha(path)) : json(nullptr);
  }
  files.finish();
  return {{"source_sha256", hash(body)},
          {"build_definitions_sha256", hash(definitions.dump())}};
}

json check(std::string_view mode, const fs::path &state_label,
           const fs::path &case_label, const json &facts) {
  const auto state = fs::canonical(state_label);
  require(fs::absolute(state_label).lexically_normal() == state,
          "linked state ancestry");
  Evidence files(state);
  if (mode == "shutdown") {
    std::istringstream log(files.bytes(case_label));
    auto result = shutdown(facts.at("previous"), facts.at("stopped"), log,
                           facts.at("docker_timestamps").get<bool>());
    files.finish();
    return result;
  }
  const auto root = files.owned(case_label, true);
  const auto relative = root.lexically_relative(state / "cases");
  require((mode == "sql" && root == state) ||
              (!relative.empty() && *relative.begin() != ".." &&
               std::distance(relative.begin(), relative.end()) == 1),
          "case is outside retained histories");
  json result;
  if (mode == "sql")
    result = sql(files, state, root, facts);
  else if (mode == "interrupted")
    result = interrupted(files, state, root);
  else if (mode == "setup" || mode == "setup-inputs")
    result = setup(files, root, facts, mode == "setup-inputs");
  else
    throw std::runtime_error("unknown retained-history mode");
  files.finish();
  return result;
}
} // namespace retained
