#include "report.hpp"
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <fstream>
#include <functional>
#include <iomanip>
#include <map>
#include <memory>
#include <openssl/evp.h>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#include <vector>
namespace qualification {
std::string_view source_sha256() { return REPORT_SOURCE_SHA256; }
namespace {
using nlohmann::json;
namespace fs = std::filesystem;
void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
fs::path owned(const fs::path &path, const fs::path &root,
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
json load(const fs::path &path, const fs::path &root) {
  std::ifstream input(owned(path, root), std::ios::binary);
  require(static_cast<bool>(input), "cannot read evidence");
  json value = json::parse(input);
  require(!input.bad(), "evidence read failed");
  return value;
}
std::string digest(const fs::path &path, const fs::path &root) {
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
std::uint64_t count(const json &v) {
  require(v.is_number_integer(), "expected nonnegative integer");
  if (v.is_number_integer() && !v.is_number_unsigned())
    require(v.get<std::int64_t>() >= 0, "negative counter");
  return v.get<std::uint64_t>();
}
void add(std::uint64_t &total, std::uint64_t n) {
  require(n <= UINT64_MAX - total, "counter overflow");
  total += n;
}

json receipt(std::string_view line) {
  require(line.find('\0') == line.npos, "NUL in fault evidence");
  std::vector<std::set<std::string>> objects;
  return json::parse(line, [&](int, json::parse_event_t event, json &value) {
    using Event = json::parse_event_t;
    if (event == Event::object_start)
      objects.emplace_back();
    else if (event == Event::object_end)
      objects.pop_back();
    else if (event == Event::key)
      require(objects.back().insert(value.get<std::string>()).second,
              "Duplicate key in fault evidence");
    return true;
  });
}

enum class RowFormat { legacy, actor_log, journal };
void rows(const fs::path &path,
          const std::function<void(const json &)> &consume,
          RowFormat format = RowFormat::legacy) {
  require(fs::is_regular_file(fs::symlink_status(path)),
          "missing or linked journal");
  std::ifstream input(path, std::ios::binary);
  require(static_cast<bool>(input), "cannot read journal");
  std::string line;
  char c;
  while (input.get(c)) {
    if (c == '\n' || c == '\r') {
      // bytes.splitlines retains CRLF as one complete line, but CR-only
      // records are excluded by the original endswith(LF) predicate.
      const bool complete = c == '\n' || input.peek() == '\n';
      if (c == '\r' && complete)
        input.get(c);
      if (complete) {
        if (format == RowFormat::journal)
          require(line.starts_with('{'), "Non-JSON record in live journal");
        if (line.starts_with('{'))
          consume(format == RowFormat::legacy ? json::parse(line)
                                              : receipt(line));
      }
      line.clear();
    } else {
      require(line.size() < 1024 * 1024, "journal record exceeds 1 MiB");
      line += c;
    }
  }
  require(input.eof() && !input.bad(), "journal read failed");
  // Original rows() deliberately ignores non-JSON lines and an incomplete tail.
}

void fault_rows(const fs::path &root, const json &label, bool optional,
                const std::function<void(const json &)> &visit,
                RowFormat format = RowFormat::actor_log) {
  const fs::path path = label.get<std::string>();
  const auto results = fs::canonical(root) / "results";
  auto resolved = owned(path.parent_path(), results, true) / path.filename();
  if (optional &&
      fs::symlink_status(resolved).type() == fs::file_type::not_found)
    return;
  rows(owned(resolved, results), visit, format);
}

json owned_container(const fs::path &root, const json &request) {
  const auto &roster = request.at("containers");
  const auto &role = request.at("role");
  require(roster.is_array() && roster.size() == 1,
          "Expected one owned container");
  const auto &row = roster[0];
  const auto &labels = row.at("Config").at("Labels");
  require(labels.at("com.docker.compose.project") ==
                  "seaweedfs-filesystem-cluster" &&
              labels.at("com.docker.compose.service") == role &&
              labels.at("com.docker.compose.project.working_dir") ==
                  fs::canonical(root).string(),
          "Container belongs to another Compose project, role or checkout");
  const auto &id = row.at("Id").get_ref<const std::string &>();
  const auto &image = row.at("Image").get_ref<const std::string &>();
  const auto hexadecimal = [](std::string_view value) {
    return value.size() == 64 &&
           value.find_first_not_of("0123456789abcdef") == value.npos;
  };
  require(hexadecimal(id) && image.starts_with("sha256:") &&
              hexadecimal(std::string_view(image).substr(7)),
          "Invalid container/image identity");
  const auto &state = row.at("State");
  require(state.at("StartedAt").is_string() && state.at("Status").is_string() &&
              state.at("OOMKilled").is_boolean(),
          "Invalid container process state");
  return {{"id", id},
          {"image", image},
          {"started_at", state.at("StartedAt")},
          {"pid", count(state.at("Pid"))},
          {"status", state.at("Status")},
          {"oom_killed", state.at("OOMKilled")},
          {"exit_code", count(state.at("ExitCode"))},
          {"restarts", count(row.at("RestartCount"))}};
}

void qualify_filers(const json &request, std::string_view mode) {
  const auto &before = request.at("before");
  constexpr std::array storage{"master0", "master1", "master2", "etcd0",
                               "etcd1",   "etcd2",   "volume0", "volume1",
                               "volume2", "filer0",  "filer1"};
  const bool http = before.contains("http-workload");
  require(before.is_object() &&
              before.size() == storage.size() + (http ? 1 : 2) &&
              std::ranges::all_of(
                  storage, [&](auto role) { return before.contains(role); }) &&
              (http || (before.contains("files-writer") &&
                        before.contains("files-reader"))),
          "Incomplete original filer roster");
  for (const auto &[role, state] : before.items()) {
    require(state.at("status") == "running" && count(state.at("pid")) > 0 &&
                state.at("oom_killed") == false,
            "Original infrastructure process is not running");
  }
  if (mode == "baseline")
    return;
  const bool recovered = mode == "recovered";
  const auto &now = request.at("observed");
  require(now.is_object() && now.size() == (recovered ? before.size() : 2),
          "Incomplete filer transition roster");
  if (recovered)
    for (const auto &[role, state] : before.items())
      if (role != "filer0" && role != "filer1")
        require(state.dump() == now.at(role).dump(),
                "Unrelated roles changed identity during filer loss");
  for (const auto *role : {"filer0", "filer1"}) {
    const auto &original = before.at(role), &current = now.at(role);
    const auto &before_start =
        original.at("started_at").get_ref<const std::string &>();
    const auto &after_start =
        current.at("started_at").get_ref<const std::string &>();
    require(!before_start.empty() && !after_start.empty() &&
                original.at("id").is_string() &&
                original.at("image").is_string() &&
                current.at("id") == original.at("id") &&
                current.at("image") == original.at("image"),
            "Filer identity did not survive the fault");
    if (recovered)
      require(
          current.at("status") == "running" && count(current.at("pid")) > 0 &&
              current.at("oom_killed") == false && after_start != before_start,
          "Filer did not restart as a new running process");
    else
      require(
          current.at("status") == "exited" && count(current.at("pid")) == 0 &&
              count(current.at("exit_code")) == 137 &&
              current.at("oom_killed") == false && after_start == before_start,
          "Both original filer processes were not killed");
  }
}
struct Operations {
  std::uint64_t successes = 0, ambiguous = 0, errors = 0;
  json maximum = nullptr, gap = nullptr, resources = nullptr;
  std::int64_t last = 0;
  bool observed = false;
  void add(const json &row, std::string_view success) {
    const auto event = row.value("event", std::string());
    if (event == success) {
      const auto &fallback = row.at("utc_ms");
      const auto stamp_value = count(row.value("utc_end_ms", fallback));
      require(stamp_value <= INT64_MAX, "operation timestamp overflow");
      const auto stamp = static_cast<std::int64_t>(stamp_value);
      const auto &duration = row.at("duration_ms");
      require(duration.is_number() && std::isfinite(duration.get<double>()),
              "invalid operation duration");
      if (maximum.is_null() || duration.get<double>() > maximum.get<double>())
        maximum = duration;
      if (observed) {
        const auto delta = stamp - last;
        if (gap.is_null() || delta > gap.get<std::int64_t>())
          gap = delta;
      }
      last = stamp;
      observed = true;
      ++successes;
    }
    if (event == "ambiguous")
      ++ambiguous;
    if (event == "read_cycle_fail")
      ++errors;
    if (event == "resources" && resources.is_null())
      resources = row;
  }
  json result() const {
    return {{"successes", successes},
            {"ambiguous", ambiguous},
            {"read_rpc_errors", errors},
            {"max_success_operation_ms", maximum},
            {"max_success_completion_gap_ms", gap},
            {"application_resources", resources}};
  }
};
std::string relative_name(const fs::path &path, const fs::path &root) {
  return path.lexically_relative(root).generic_string();
}
std::string hash(const void *data, std::size_t size) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
  unsigned length = 0;
  require(
      EVP_Digest(data, size, bytes.data(), &length, EVP_sha256(), nullptr) == 1,
      "Witness SHA256 failed");
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < length; ++i)
    out << std::setw(2) << static_cast<unsigned>(bytes[i]);
  return out.str();
}

std::string proof_input(const fs::path &root, const fs::path &relative,
                        json &hashes) {
  const auto path = owned(root / relative, root);
  const auto length = fs::file_size(path);
  require(length <= 16 * 1024 * 1024, "Journal proof input exceeds 16 MiB");
  std::string data(length, '\0');
  std::ifstream input(path, std::ios::binary);
  input.read(data.data(), static_cast<std::streamsize>(data.size()));
  require(input && input.peek() == std::char_traits<char>::eof() &&
              !input.bad(),
          "Journal proof input changed or could not be read");
  const auto name = relative.generic_string();
  require(!hashes.contains(name), "Duplicate witness input");
  hashes[name] = hash(data.data(), data.size());
  return data;
}

std::string proof_payload(std::string_view run, std::uint64_t sequence,
                          std::vector<unsigned char> &body) {
  const auto seed =
      "95513:" + std::string(run) + ":" + std::to_string(sequence);
  using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
  Context context(EVP_MD_CTX_new(), EVP_MD_CTX_free);
  require(context &&
              EVP_DigestInit_ex(context.get(), EVP_shake256(), nullptr) == 1 &&
              EVP_DigestUpdate(context.get(), seed.data(), seed.size()) == 1 &&
              EVP_DigestFinalXOF(context.get(), body.data(), body.size()) == 1,
          "Independent SHAKE256 payload generation failed");
  return hash(body.data(), body.size());
}

json verify_witness(std::string_view raw, const std::string &run) {
  require(!raw.empty() && raw.ends_with('\n'), "Incomplete external journal");
  json attempts = json::array();
  std::map<std::uint64_t, std::size_t> indices;
  std::vector<unsigned char> body;
  std::uint64_t acknowledgements = 0;
  while (!raw.empty()) {
    const auto end = raw.find_first_of("\r\n");
    const auto row = json::parse(raw.begin(), raw.begin() + end);
    raw.remove_prefix(end + (raw.substr(end, 2) == "\r\n" ? 2 : 1));
    const auto &seq = row.at("sequence"), &length = row.at("bytes");
    require(seq.is_number_integer() &&
                (seq.is_number_unsigned() || seq.get<int64_t>() >= 0) &&
                length.is_number_integer() && row.at("run") == run,
            "Invalid witness identity/size");
    const auto sequence = count(seq), bytes = count(length);
    require(bytes > 0 && bytes <= 1048576, "Invalid witness identity/size");
    body.resize(static_cast<std::size_t>(bytes));
    const auto sha = proof_payload(run, sequence, body);
    require(row.at("sha256") == sha,
            "Witness differs from independent payload oracle");
    const auto event = row.at("event").get<std::string>();
    const auto existing = indices.find(sequence);
    if (event == "attempt" && existing == indices.end()) {
      indices.emplace(sequence, attempts.size());
      attempts.push_back({{"run", run},
                          {"sequence", sequence},
                          {"bytes", bytes},
                          {"sha256", sha},
                          {"outcome", nullptr}});
    } else if ((event == "ack" || event == "ambiguous") &&
               existing != indices.end() &&
               attempts.at(existing->second).at("outcome").is_null()) {
      auto &attempt = attempts.at(existing->second);
      require(attempt.at("sha256") == sha && attempt.at("bytes") == bytes,
              "ACK differs from intent");
      attempt["outcome"] = event;
      if (event == "ack")
        ++acknowledgements;
    } else {
      throw std::runtime_error(
          "Duplicate or misordered outcome; preserve and reconcile manually");
    }
  }
  require(acknowledgements > 0, "No acknowledged progress in this run");
  return {{"run", run}, {"acks", acknowledgements}, {"attempts", attempts}};
}
} // namespace

json fault_admission(const fs::path &root, const json &request) {
  const auto mode = request.at("mode").get<std::string>();
  if (mode == "inspect")
    return owned_container(root, request);
  if (mode == "baseline" || mode == "killed" || mode == "recovered") {
    qualify_filers(request, mode);
    return nullptr;
  }
  if (mode == "lock-held" || mode == "lock-denied") {
    json proof = nullptr;
    const std::string event = mode == "lock-held" ? "lock_held" : "lock_denied";
    fault_rows(root, request.at("path"), mode == "lock-held",
               [&](const json &row) {
                 if (row.at("event") != event)
                   return;
                 require(proof.is_null(), "Duplicate lock operation receipt");
                 proof = row;
               });
    if (mode == "lock-held")
      return !proof.is_null();
    require(!proof.is_null(), "No cross-mount exclusion proof");
    const auto &duration = proof.at("flock_ms");
    require(duration.is_number() && std::isfinite(duration.get<double>()) &&
                duration.get<double>() >= 0 && duration.get<double>() <= 5000,
            "No bounded lock refusal");
    return proof;
  }
  if (mode == "progress") {
    const auto &run = request.at("run");
    const auto &protocol = request.at("protocol");
    require(protocol == "fuse" || protocol == "http",
            "Unknown workload transport");
    std::map<std::uint64_t, json> attempts;
    std::set<std::uint64_t> completed;
    std::uint64_t acks = 0, verified = 0;
    fault_rows(
        root, request.at("journal"), true,
        [&](const json &row) {
          const auto event = row.at("event").get<std::string>();
          const auto sequence = count(row.at("sequence"));
          const auto bytes = count(row.at("bytes"));
          const auto &sha = row.at("sha256").get_ref<const std::string &>();
          require(row.at("run") == run, "Foreign live writer journal");
          require(bytes > 0 && bytes <= 1048576 && sha.size() == 64 &&
                      sha.find_first_not_of("0123456789abcdef") == sha.npos,
                  "Invalid live writer payload metadata");
          if (event == "attempt") {
            require(attempts.emplace(sequence, row).second,
                    "Duplicate live attempt");
            return;
          }
          require(event == "ack" || event == "ambiguous",
                  "Unknown writer outcome");
          const auto prior = attempts.find(sequence);
          require(prior != attempts.end() &&
                      completed.insert(sequence).second &&
                      count(prior->second.at("bytes")) == bytes &&
                      prior->second.at("sha256") == row.at("sha256"),
                  "Missing, duplicate or changed outcome in live journal");
          acks += event == "ack";
        },
        RowFormat::journal);
    std::set<std::uint64_t> cycles;
    bool read_verified = false;
    fault_rows(root, request.at("reader"), true, [&](const json &row) {
      if (row.at("event") == "verified") {
        require((protocol == "http" || row.at("run") == request.at("seed")) &&
                    count(row.at("acks")) > 0 &&
                    count(row.at("missing_ack")) == 0 &&
                    count(row.at("wrong")) == 0,
                "Independent reader reported foreign or incorrect data");
        ++verified;
        read_verified = true;
      } else if (row.at("event") == "read_cycle") {
        require((protocol == "fuse" || row.at("run") == request.at("seed")) &&
                    read_verified &&
                    cycles.insert(count(row.at("utc_ms"))).second,
                "Duplicate or unverified independent read completion");
        read_verified = false;
      }
    });
    return {{"acks", acks}, {"verified", verified}, {"cycles", cycles.size()}};
  }
  throw std::runtime_error("Unknown fault admission mode");
}

json journal_proof(const fs::path &lab) {
  const auto results = fs::absolute(lab) / "results";
  const auto root = owned(results, results, true);
  json hashes = json::object(), corpora = json::array();
  const auto fixture = json::parse(proof_input(root, "fixture.json", hashes));
  require(!fixture.at("runs").empty(), "Fixture lacks a seed journal");
  const auto add = [&](const json &runs, const std::string &prefix) {
    require(runs.is_array(), "Invalid witness run inventory");
    for (const auto &run_id : runs) {
      const auto run = run_id.get<std::string>();
      require(run.size() == 32 &&
                  run.find_first_not_of("0123456789abcdef") == run.npos,
              "Invalid witness run identity");
      auto proof = verify_witness(
          proof_input(root, prefix + "journals/" + run + ".jsonl", hashes),
          run);
      proof["prefix"] = prefix;
      corpora.push_back(std::move(proof));
    }
  };
  add(fixture.at("runs"), "");
  const fs::path http_fixture = "native-http/fixture.json";
  require(
      !fs::is_symlink(fs::symlink_status(root / http_fixture.parent_path())),
      "symlinked HTTP fixture directory");
  if (fs::symlink_status(root / http_fixture).type() !=
      fs::file_type::not_found) {
    const auto http = json::parse(proof_input(root, http_fixture, hashes));
    require(http.at("parent_fixture") == fixture.at("id"),
            "HTTP corpus belongs to another lab fixture");
    add(http.at("runs"), "native-http/");
  }
  return {{"inputs_sha256", hashes}, {"corpora", corpora}};
}

json operation_summary(const fs::path &path, std::string_view success) {
  Operations summary;
  rows(path, [&](const json &row) { summary.add(row, success); });
  return summary.result();
}
json report(const Inputs &in, const json &envelope) {
  const auto root = fs::canonical(in.root),
             results = owned(root / "results", root, true);
  const auto case_path = owned(in.case_path, results, true),
             resources = owned(in.resources, results),
             native = owned(in.native, results),
             locks = owned(in.locks, results, true);
  const std::array<fs::path, 8> raw_paths{case_path / "result.json",
                                          case_path / "writer.log",
                                          case_path / "reader.log",
                                          case_path / "killed.json",
                                          resources,
                                          native,
                                          locks / "holder.log",
                                          locks / "contender.log"};
  json hashes = json::object();
  for (const auto &path : raw_paths)
    hashes[relative_name(path, root)] = digest(path, root);
  require(hashes.size() == 8, "raw evidence paths must be distinct");
  require(envelope.at("resources").at("sha256") == digest(resources, root) &&
              envelope.at("native").at("sha256") == digest(native, root),
          "measurement evidence changed");
  const auto &metrics = envelope.at("resources").at("summary");
  require(metrics.at("evidence") == relative_name(resources, root),
          "resource summary belongs to another observation");
  const auto storage = load(native, root);
  const auto &cgroups = envelope.at("native").at("cgroups");
  require(cgroups.is_object() &&
              cgroups.size() == storage.at("native_cgroups").size(),
          "native cgroup role set differs");
  for (const auto &[role, value] : storage.at("native_cgroups").items()) {
    (void)value;
    require(cgroups.contains(role), "native cgroup role set differs");
  }
  std::set<std::string> sources;
  std::string seed;
  Operations writer, reader;
  rows(case_path / "writer.log", [&](const json &row) {
    writer.add(row, "ack");
    if (row.value("event", std::string()) == "source")
      sources.insert(row.at("sha256").get<std::string>());
  });
  rows(case_path / "reader.log", [&](const json &row) {
    reader.add(row, "read_cycle");
    const auto event = row.value("event", std::string());
    if (event == "source")
      sources.insert(row.at("sha256").get<std::string>());
    if (event == "verified" && seed.empty())
      seed = row.at("run").get<std::string>();
  });
  require(sources.size() == 1 &&
              std::regex_match(*sources.begin(), std::regex("[0-9a-f]{64}")),
          "No unique application source in the original executed evidence");
  require(!seed.empty(), "No verified reader seed");
  std::vector<fs::path> candidates;
  if (fs::symlink_status(results / "fixture.json").type() !=
      fs::file_type::not_found)
    candidates.push_back(results / "fixture.json");
  std::vector<fs::path> failed;
  for (const auto &entry : fs::directory_iterator(results)) {
    const auto name = entry.path().filename().string();
    if (name.starts_with("retired-fixture-") &&
        entry.path().extension() == ".json")
      candidates.push_back(entry.path());
    if (entry.is_directory() &&
        fs::symlink_status(entry.path() / "status.json").type() !=
            fs::file_type::not_found)
      failed.push_back(entry.path() / "status.json");
  }
  json fixture;
  std::size_t matches = 0;
  for (const auto &path : candidates) {
    const auto value = load(path, root);
    require(value.at("runs").is_array() && !value.at("runs").empty(),
            "fixture has no seed");
    if (value.at("runs").at(0) == seed) {
      fixture = value;
      ++matches;
    }
  }
  require(matches == 1, "No unique original fixture for the reported reader");
  const auto fixture_id = fixture.at("id").get<std::string>();
  require(std::regex_match(fixture_id, std::regex("[0-9a-f]{32}")),
          "invalid fixture ID");
  const auto final = load(case_path / "result.json", root),
             lock_result = load(locks / "result.json", root);

  json teardown{{"completed", false}};
  const auto teardown_path = results / ("destroyed-" + fixture_id + ".json");
  if (fs::symlink_status(teardown_path).type() != fs::file_type::not_found) {
    teardown = load(teardown_path, root);
    require(teardown.at("fixture") == fixture_id,
            "teardown belongs to another fixture");
  }
  json roles = json::object();
  for (const auto &actor : metrics.at("actors")) {
    auto name = actor.at("name").get<std::string>();
    const std::string prefix = "/seaweedfs-filesystem-cluster-";
    if (name.starts_with(prefix))
      name.erase(0, prefix.size());
    require(!roles.contains(name), "duplicate measured role");
    json fields = json::object();
    for (const auto *key :
         {"configuration", "counter_deltas", "peak_memory_bytes",
          "sampled_mean_memory_bytes", "observed_s",
          "cpu_utilization_pct_one_core_average",
          "cpu_utilization_pct_one_core_min",
          "cpu_utilization_pct_one_core_max"})
      if (actor.contains(key))
        fields[key] = actor[key];
    roles[name] = fields;
  }
  std::uint64_t allocated = 0;
  for (const auto &volume : storage.at("volumes"))
    add(allocated, count(volume.at("allocated_bytes")));
  json historical = json::array();
  std::sort(failed.begin(), failed.end());
  for (const auto &path : failed) {
    const auto status = load(path, root);
    require(status.at("passed").is_boolean(), "invalid historical verdict");
    if (!status.at("passed").get<bool>())
      historical.push_back({{"case", relative_name(path.parent_path(), root)},
                            {"status_sha256", digest(path, root)}});
  }
  const auto versions_path = owned(results / "native-versions.log", root);
  std::ifstream version_file(versions_path);
  require(static_cast<bool>(version_file), "cannot read native versions");
  std::string versions{std::istreambuf_iterator<char>(version_file), {}};
  require(!version_file.bad(), "native versions read failed");
  const auto begin = versions.find_first_not_of(" \t\r\n"),
             end = versions.find_last_not_of(" \t\r\n");
  versions =
      begin == versions.npos ? "" : versions.substr(begin, end - begin + 1);

  auto limits = metrics.at("limits");
  require(limits.is_array(), "invalid measurement limits");
  for (
      const auto &limit : json::parse(
          R"LIMITS(["Final resource window includes verification, locks and outage, not just server steady state.", "Historical reads use the seed; newly acknowledged files are checked after recovery through both mounts and all native replicas.", "Both filer gateways were killed; etcd quorum and all three volume servers remained healthy. No disk/quorum/host failure qualification.", "Native cgroup I/O counters are container-lifetime totals. Disk sizes are a later non-atomic snapshot; before-load/peak disk sizing and device latency remain gaps.", "All zones/containers share one Docker VM and host; neither backups nor independent failure domains are established.", "Application resource records cover that C++ process; mount-daemon cost is included separately in its container role."])LIMITS"))
    limits.push_back(limit);
  for (const auto &path : raw_paths)
    require(hashes.at(relative_name(path, root)).get<std::string>() ==
                digest(path, root),
            "raw evidence changed during reduction");
  return {
      {"classification", "Level-3 batch, initial correctness/recovery "
                         "diagnostics; no comparative performance winner"},
      {"native_versions", versions},
      {"final_result", final},
      {"lock_probe", lock_result},
      {"writer", writer.result()},
      {"reader_cycles", reader.result()},
      {"reader_files_per_successful_cycle", fixture.at("files")},
      {"environment", metrics.at("environment").at("environment")},
      {"sampled_stack_memory_peak_bytes",
       metrics.at("sampled_aggregate_memory_peak_bytes")},
      {"roles", roles},
      {"owned_volumes", storage.at("volumes")},
      {"total_owned_volume_allocated_bytes", allocated},
      {"native_lifetime_cgroups", cgroups},
      {"compression",
       json::parse(
           R"COMP({"measured_codec_ratio": null, "reason": "Deterministic SHAKE256 body corpus; no paired compressed/uncompressed trial or isolated compression CPU measurement. Volume allocation includes replication and metadata; it is not a compression ratio."})COMP")},
      {"historical_failed_trials", historical},
      {"teardown", teardown},
      {"limits", limits},
      {"raw_evidence_sha256", hashes},
      {"application_source_sha256", *sources.begin()}};
}
} // namespace qualification
