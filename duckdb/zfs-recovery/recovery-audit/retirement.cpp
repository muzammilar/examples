#include "history.hpp"
#include <algorithm>
#include <array>
#include <fstream>
#include <map>
#include <optional>
#include <set>
#include <stdexcept>
#include <utility>

namespace ducklab {
std::string_view retirement_source_sha256() noexcept {
  return DUCKLAB_SOURCE_DIGEST;
}

namespace {
void require(bool condition, const std::string &message) {
  if (!condition)
    throw std::runtime_error(message);
}

bool within(const fs::path &path, const fs::path &parent) {
  const auto relative = path.lexically_relative(parent);
  return !relative.empty() && relative != "." && *relative.begin() != "..";
}

fs::path beneath(const fs::path &parent, const std::string &relative) {
  const fs::path path(relative);
  require(!path.empty() && !path.is_absolute(),
          "expected a relative retirement evidence path");
  for (const auto &part : path)
    require(part != "..", "retirement evidence path escapes its owner");
  return parent / path;
}

class Evidence {
  fs::path owner;

  fs::path checked(const fs::path &path) const {
    for (const auto &part : path)
      require(part != "..", "retirement evidence path escapes its owner");
    const auto full = fs::absolute(path).lexically_normal();
    require(within(full, owner / "results"),
            "owned retirement evidence required");
    for (auto parent = full;; parent = parent.parent_path()) {
      require(!fs::is_symlink(fs::symlink_status(parent)),
              "linked retirement evidence: " + parent.string());
      if (parent == parent.root_path())
        return full;
    }
  }

public:
  explicit Evidence(const fs::path &root)
      : owner(fs::absolute(root).lexically_normal()) {}

  fs::path directory(const fs::path &path) const {
    const auto full = checked(path);
    require(fs::is_directory(full), "retirement evidence directory missing");
    return full;
  }

  fs::path file(const fs::path &path) const {
    const auto full = checked(path);
    require(fs::is_regular_file(full),
            "retirement evidence must be a regular file");
    return full;
  }

  fs::path reference(const json &field) const {
    return beneath(owner, field.get<std::string>());
  }

  std::string relative(const fs::path &path) const {
    return path.lexically_relative(owner).generic_string();
  }

  std::string digest(const fs::path &path) const {
    return sha256_file(file(path));
  }

  json document(const fs::path &path,
                const std::optional<std::string> &expected = {}) const {
    const auto full = file(path);
    std::ifstream input(full, std::ios::binary);
    require(bool(input), "cannot read retirement JSON");
    std::array<char, 65536> block{};
    std::string body;
    while (input.read(block.data(), block.size()) || input.gcount()) {
      require(body.size() + static_cast<std::size_t>(input.gcount()) <=
                  4 * 1024 * 1024,
              "oversized retirement JSON");
      body.append(block.data(), input.gcount());
    }
    require(input.eof() && !input.bad() && body.find('\0') == body.npos,
            "invalid retirement JSON bytes");
    require(!expected || sha256(body) == *expected,
            "controller result changed");
    return json::parse(body);
  }
};

bool live_id(std::string_view id) {
  return id.size() == 32 && id.find_first_not_of("0123456789abcdef") == id.npos;
}

void verify_live_export(const Evidence &evidence, const fs::path &directory,
                        const fs::path &csv, const json &config,
                        json expected) {
  evidence.file(directory / "reader.jsonl");
  for (const auto &entry : fs::directory_iterator(directory)) {
    const auto name = entry.path().filename().string();
    if (name.starts_with("writer-") && name.ends_with(".jsonl"))
      evidence.file(entry.path());
  }
  require(expected.is_object(), "invalid stored live body proof");
  expected.erase("gzip1");
  require(reconcile(evidence.file(csv), directory, config) == expected,
          "independent live body replay differs");
}

void verify_failed_suite(const Evidence &evidence, const fs::path &suite) {
  require(suite.filename().string().starts_with("full-suite-") &&
              !fs::exists(fs::symlink_status(suite / "result.json")),
          "only a failed full-suite attempt can be retired");
  const auto failure = evidence.document(suite / "failure.json");
  const auto &steps = failure.at("steps");
  constexpr std::array targets{"disk-test", "crash-test", "replica-test",
                               "verify-archives"};
  const auto *message =
      "retirement is limited to the diagnosed final export failure";
  require(steps.is_array() && steps.size() == targets.size(), message);
  for (std::size_t i = 0; i < targets.size(); ++i) {
    const auto &step = steps.at(i);
    const auto &code = step.at("exit_code");
    require(step.at("target") == targets[i] && code.is_number_integer() &&
                ((i + 1 == targets.size()) == (code != 0)),
            message);
  }
  require(failure.at("passed") == false,
          "retirement requires a failed original verdict");
}

fs::path latest_archive(const Evidence &evidence, const fs::path &base) {
  std::optional<std::pair<fs::file_time_type, fs::path>> newest;
  for (const auto &entry : fs::directory_iterator(base)) {
    if (!entry.path().filename().string().starts_with("archive-verification-"))
      continue;
    const auto result = evidence.directory(entry.path()) / "result.json";
    if (!fs::exists(fs::symlink_status(result)))
      continue;
    const auto candidate = std::pair{fs::last_write_time(evidence.file(result)),
                                     result.parent_path()};
    if (!newest || candidate > *newest)
      newest = candidate;
  }
  require(newest.has_value(),
          "failed fixture has no complete replacement archive");
  return newest->second;
}

void compare_prefix(const fs::path &partial, const fs::path &complete,
                    const std::string &case_name) {
  std::ifstream left(partial, std::ios::binary),
      right(complete, std::ios::binary);
  require(left.is_open() && right.is_open(),
          "failed copy or complete archive CSV unavailable");
  std::array<char, 65536> observed{}, expected{};
  while (left.read(observed.data(), observed.size()) || left.gcount()) {
    const auto bytes = left.gcount();
    right.read(expected.data(), bytes);
    require(right.gcount() == bytes &&
                std::equal(observed.data(), observed.data() + bytes,
                           expected.data()),
            "failed export differs from verified native body prefix: " +
                case_name);
  }
  require(left.eof() && !left.bad() && !right.bad(),
          "failed native CSV read error");
}

json failed_prefixes(const Evidence &evidence, const fs::path &base,
                     const fs::path &archive, const json &hashes) {
  const auto data = evidence.document(archive / "result.json");
  const auto fenced = evidence.document(base / "old-export-fenced.json");
  const auto preserved =
      evidence.document(base / "old-export-partials-preserved.json");
  require(fenced.at("passed") == true &&
              fenced.at("proc_listing_succeeded") == true &&
              preserved.at("passed") == true,
          "failed native helper/partial evidence incomplete");
  const auto &listed = fenced.at("partial_files");
  const auto &copied = preserved.at("partial_files");
  require(listed.is_array() && copied.is_array() && !copied.empty() &&
              listed.size() == copied.size(),
          "failed export prefixes missing");
  std::map<std::string, json> known;
  for (const auto &item : listed)
    require(known.emplace(item.at("path").get<std::string>(), item.at("bytes"))
                .second,
            "duplicate fenced export path");
  json checked = json::array();
  std::set<std::string> cases;
  for (const auto &item : copied) {
    const auto path = item.at("path").get<std::string>();
    auto native = known.find(path);
    const auto partial =
        evidence.file(evidence.reference(item.at("external_path")));
    const auto bytes = fs::file_size(partial);
    require(native != known.end() && native->second == bytes &&
                item.at("bytes") == bytes && bytes > 0 &&
                partial.filename() == fs::path(path).filename() &&
                partial.parent_path() ==
                    base / "failed-native-export-partials" &&
                partial.extension() == ".csv" &&
                partial.stem().string().starts_with("live_"),
            "failed native CSV bytes changed or differ from fenced inventory");
    known.erase(native);
    const auto case_name = partial.stem().string().substr(5);
    require(cases.insert(case_name).second, "duplicate failed export prefix");
    const auto complete = evidence.file(beneath(
        archive, data.at("csv_files").at(case_name).get<std::string>()));
    compare_prefix(partial, complete, case_name);
    require(hashes.at(evidence.relative(partial)) == item.at("sha256"),
            "failed native CSV bytes changed");
    checked.push_back({{"case", case_name},
                       {"bytes", bytes},
                       {"complete_csv", evidence.relative(complete)}});
  }
  return checked;
}

void add_tree(std::set<fs::path> &paths, const Evidence &evidence,
              const fs::path &directory, const fs::path &excluded = {}) {
  for (const auto &file :
       fs::recursive_directory_iterator(evidence.directory(directory))) {
    const auto kind = file.symlink_status();
    if (fs::is_directory(kind))
      continue;
    if (file.path() != excluded)
      paths.insert(evidence.file(file.path()));
  }
}

bool later_archive(const Evidence &evidence, const fs::path &directory,
                   const json &receipt) {
  const auto name = directory.filename().string();
  if (!name.starts_with("archive-verification-") &&
      !name.starts_with("archive-controller-"))
    return false;
  evidence.file(directory / "failure.json");
  const auto prefix = evidence.relative(directory) + "/";
  for (const auto &[name, digest] : receipt.at("evidence_sha256").items()) {
    if (name.starts_with(prefix))
      return false;
  }
  const auto started = directory / "started.json";
  if (!fs::exists(fs::symlink_status(started)))
    return false;
  const auto start = evidence.document(started).at("utc_ns");
  const auto &cutoff = receipt.at("utc_ns");
  require(start.is_number_integer() && start.get<std::int64_t>() > 0 &&
              cutoff.is_number_integer() && cutoff.get<std::int64_t>() > 0,
          "invalid retirement archive timestamp");
  return start.get<std::int64_t>() > cutoff.get<std::int64_t>();
}

std::set<fs::path> evidence_paths(const Evidence &evidence,
                                  const fs::path &suite,
                                  const json *receipt = nullptr) {
  const auto base = suite.parent_path();
  std::set<fs::path> paths;
  add_tree(paths, evidence, suite, suite / "retirement.json");
  for (const auto &entry : fs::directory_iterator(base)) {
    const auto name = entry.path().filename().string();
    if (name.starts_with("archive-") && entry.is_directory() &&
        fs::exists(fs::symlink_status(entry.path() / "failure.json")) &&
        (!receipt || !later_archive(evidence, entry.path(), *receipt)))
      add_tree(paths, evidence, entry.path());
    if (name.starts_with("old-export-") && name.ends_with(".json"))
      paths.insert(evidence.file(entry.path()));
  }
  const auto source =
      evidence.document(base / "failed-source/complete-source-provenance.json");
  const auto freeze = base / "final-freeze.json";
  require(source.at("passed") == true &&
              evidence.digest(freeze) ==
                  source.at("original_freeze_sha256").get<std::string>(),
          "original failed-run source archive incomplete");
  const auto &files = source.at("files");
  require(files.is_object() && !files.empty(),
          "original failed-run source inventory missing");
  for (const auto &[name, digest] : files.items())
    require(evidence.digest(beneath(base / "failed-source", name)) ==
                digest.get<std::string>(),
            "original source bytes changed: " + name);
  paths.insert(evidence.file(freeze));
  add_tree(paths, evidence, base / "failed-native-export-partials");
  add_tree(paths, evidence, base / "failed-source");
  return paths;
}

void verify_fences(const json &fences) {
  require(fences.at("passed") == true,
          "retirement has no successful native fencing proof");
  const auto &nodes = fences.at("nodes");
  for (const auto *role : {"primary", "standby"}) {
    const auto &node = nodes.at(role);
    const auto &processes = node.at("processes");
    require(node.at("main_pid") == "0" && node.at("service") == "inactive" &&
                processes.at("healthy_proc_listing") == true &&
                processes.at("helpers") == json::array() &&
                processes.at("servers") == json::array(),
            "retirement has no successful native fencing proof");
  }
}
} // namespace

json prepare_retirement(const fs::path &owner, const fs::path &requested) {
  const Evidence evidence(owner);
  const auto suite = evidence.directory(requested);
  verify_failed_suite(evidence, suite);
  require(!fs::exists(fs::symlink_status(suite / "retirement.json")),
          "failed suite already has a retirement receipt");
  const auto archive = latest_archive(evidence, suite.parent_path());
  json hashes = json::object();
  for (const auto &path : evidence_paths(evidence, suite))
    hashes[evidence.relative(path)] = evidence.digest(path);
  return {{"archive", evidence.relative(archive)},
          {"archive_result_sha256", evidence.digest(archive / "result.json")},
          {"evidence_sha256", hashes},
          {"failed_prefixes_verified",
           failed_prefixes(evidence, suite.parent_path(), archive, hashes)}};
}

json validate_retirement(const fs::path &owner, const fs::path &requested) {
  const Evidence evidence(owner);
  const auto suite = evidence.directory(requested);
  const auto receipt = evidence.document(suite / "retirement.json");
  require(receipt.at("status") == "failed-but-archived" &&
              receipt.at("passed") == false &&
              receipt.at("suite").get<std::string>() ==
                  evidence.relative(suite),
          "invalid failed-suite retirement");
  const auto &hashes = receipt.at("evidence_sha256");
  require(hashes.is_object() && !hashes.empty(),
          "retired failure evidence missing");
  for (const auto &[name, digest] : hashes.items())
    require(evidence.digest(beneath(fs::absolute(owner), name)) ==
                digest.get<std::string>(),
            "retired failure evidence changed: " + name);
  verify_failed_suite(evidence, suite);
  const auto archive =
      evidence.directory(evidence.reference(receipt.at("archive")));
  require(
      archive.parent_path() == suite.parent_path() &&
          archive.filename().string().starts_with("archive-verification-") &&
          evidence.digest(archive / "result.json") ==
              receipt.at("archive_result_sha256").get<std::string>(),
      "retirement archive changed or escaped fixture");
  auto expected = evidence_paths(evidence, suite, &receipt);
  const auto &registrations = receipt.at("registrations");
  require(registrations.is_array() && !registrations.empty(),
          "retirement fixture registration missing");
  for (const auto &relative : registrations) {
    const auto path = evidence.file(evidence.reference(relative));
    const auto value = evidence.document(path);
    require(
        path.parent_path() ==
                fs::absolute(owner).lexically_normal() / "results" &&
            path.filename().string().starts_with("fixture-registration-") &&
            path.extension() == ".json" &&
            value.at("volumes") == receipt.at("volumes") &&
            evidence.directory(evidence.reference(value.at("results_base"))) ==
                suite.parent_path(),
        "retirement fixture identity differs from pre-mutation registration");
    require(expected.insert(path).second, "repeated retirement registration");
  }
  require(expected.size() == hashes.size() &&
              std::ranges::all_of(expected,
                                  [&](const auto &path) {
                                    return hashes.contains(
                                        evidence.relative(path));
                                  }),
          "retired failure evidence inventory differs");
  require(failed_prefixes(evidence, suite.parent_path(), archive, hashes) ==
              receipt.at("failed_prefixes_verified"),
          "retired failure prefix receipt differs");
  verify_fences(receipt.at("native_fences"));
  return receipt;
}

json verify_live_case(const fs::path &owner, const fs::path &requested) {
  const Evidence evidence(owner);
  const auto directory = evidence.directory(requested);
  const auto id = directory.filename().string();
  require(directory.parent_path().filename() == "live" && live_id(id),
          "expected an owned live recovery case");
  for (const auto name :
       {"failure.json", "host-failure.json", "cleanup-failure.json"})
    require(!fs::exists(fs::symlink_status(directory / name)),
            "incomplete/failed live case retains native storage");
  const auto host = evidence.document(directory / "host-result.json");
  require(host.at("passed") == true,
          "incomplete/failed live case retains native storage");
  const auto result_sha = host.at("result_sha256").get<std::string>();
  const auto result = evidence.document(directory / "result.json", result_sha);
  require(result.at("passed") == true,
          "incomplete/failed live case retains native storage");
  const auto config_path = directory / "config.json";
  const auto config_sha = evidence.digest(config_path);
  const auto config = evidence.document(config_path, config_sha);
  const auto &sources = config.at("source_sha256");
  require(sources.is_object() && !sources.empty() &&
              host.at("source_sha256") == sources,
          "recorded live sources differ");
  if (host.contains("config_sha256"))
    require(host.at("config_sha256").get<std::string>() == config_sha,
            "recorded live configuration changed");
  verify_live_export(evidence, directory, directory / "rows.csv", config,
                     result.at("proof"));

  const auto prior = result.value("prior_cases", json::array());
  require(prior.is_array(), "invalid prior live case references");
  std::set<std::string> seen;
  for (const auto &item : prior) {
    const auto previous = item.at("case").get<std::string>();
    require(live_id(previous) && previous != id && seen.insert(previous).second,
            "invalid or duplicate prior live case");
    const auto original =
        evidence.directory(directory.parent_path() / previous);
    verify_live_export(
        evidence, original, directory / ("prior-" + previous + ".csv"),
        evidence.document(original / "config.json"), item.at("proof"));
  }
  return {
      {"config_sha256", config_sha},
      {"result_sha256", result_sha},
      {"rows_verified", result.at("proof").at("rows_verified")},
      {"prior_cases_verified", seen.size()},
      {"configuration_drift",
       fs::exists(fs::symlink_status(directory / "configuration-drift.json"))}};
}
} // namespace ducklab
