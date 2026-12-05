#include "history.hpp"
#include "prelaunch.hpp"
#include <algorithm>
#include <array>
#include <fstream>
#include <initializer_list>
#include <map>
#include <optional>
#include <set>
#include <sstream>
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

// Selection admits only local evidence paths. The caller must still replay
// every returned obligation before a teardown; this is not a verification
// receipt.
fs::path selection_path(const fs::path &owner, const fs::path &requested) {
  const auto path =
      fs::absolute(requested.is_absolute() ? requested : owner / requested)
          .lexically_normal();
  const auto base = owner / "results";
  require(path == base || within(path, base),
          "registered results escape owned directory");
  for (auto current = path;; current = current.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(current)),
            "linked fixture selection evidence: " + current.string());
    if (current == current.root_path())
      return path;
  }
}

json selection_document(const Evidence &evidence, const fs::path &path,
                        json &hashes) {
  require(fs::file_size(evidence.file(path)) <= 4 * 1024 * 1024,
          "oversized fixture selection metadata");
  const auto before = evidence.digest(path);
  const auto value = evidence.document(path, before);
  require(evidence.digest(path) == before,
          "fixture selection metadata changed");
  hashes[evidence.relative(path)] = before;
  return value;
}

std::set<fs::path> registration_bases(const Evidence &evidence,
                                      const fs::path &owner,
                                      const json &identity, json &hashes) {
  std::set<fs::path> bases;
  const auto results = selection_path(owner, "results");
  if (!fs::exists(results))
    return bases;
  require(fs::is_directory(results), "owned results directory required");
  for (const auto &entry : fs::directory_iterator(results)) {
    const auto name = entry.path().filename().string();
    if (!name.starts_with("fixture-registration-") || !name.ends_with(".json"))
      continue;
    const auto value = selection_document(evidence, entry.path(), hashes);
    if (value.at("volumes") != identity)
      continue;
    const auto reference = value.at("results_base").get<std::string>();
    require(!reference.empty() && reference.find('\0') == reference.npos,
            "invalid registered results reference");
    // Check lexical ancestry before normalization can erase a linked component.
    const fs::path requested(reference);
    for (const auto &part : requested)
      require(part != "..", "registered results escape owned directory");
    bases.insert(selection_path(owner, requested));
  }
  return bases;
}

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

void verify_prelaunch_fences(const json &fences) { verify_fences(fences); }

json fixture_selection(const fs::path &requested_owner, const json &request) {
  const auto owner = fs::absolute(requested_owner);
  require(owner == owner.lexically_normal() && fs::canonical(owner) == owner,
          "fixture selection requires physical owner");
  const Evidence evidence(owner);
  json hashes = json::object();
  auto bases =
      registration_bases(evidence, owner, request.at("volumes"), hashes);
  json registered = json::array();
  for (const auto &base : bases)
    registered.push_back(base.string());
  const auto mode = request.at("mode").get<std::string>();
  if (mode == "registered-bases")
    return {{"bases", registered}, {"evidence_sha256", hashes}};
  require(mode == "teardown", "unknown fixture selection mode");
  const auto reference = request.at("active_base").get<std::string>();
  require(!reference.empty() && reference.find('\0') == reference.npos,
          "owned results directory required");
  for (const auto &part : fs::path(reference))
    require(part != "..", "owned results directory required");
  const auto active = selection_path(owner, reference);
  json histories = json::array();
  if (fs::exists(active)) {
    require(fs::is_directory(active), "owned results directory required");
    const std::set<std::string> prefixes{"disk",  "seed",     "live",
                                         "fault", "promoted", "benchmark"};
    for (const auto &entry : fs::directory_iterator(active)) {
      const auto name = entry.path().filename().string();
      if (name.ends_with(".jsonl") &&
          prefixes.contains(name.substr(0, name.find('-')))) {
        evidence.file(entry.path());
        bases.insert(active);
        histories.push_back(evidence.relative(entry.path()));
      }
    }
  }
  std::sort(histories.begin(), histories.end());
  json obligations = json::array();
  const auto archive = [&](const fs::path &base) {
    const auto selected = latest_archive(evidence, base);
    selection_document(evidence, selected / "result.json", hashes);
    obligations.push_back({{"kind", "archive"}, {"path", selected.string()}});
  };
  for (const auto &base : bases) {
    require(fs::is_directory(base),
            "legacy ACK histories require a complete all-history export");
    archive(base);
  }
  std::vector<fs::path> suites, live;
  const auto results = selection_path(owner, "results");
  if (fs::exists(results)) {
    for (const auto &entry : fs::recursive_directory_iterator(results)) {
      require(!entry.is_symlink(), "linked teardown selection evidence");
      if (entry.path().filename() != "config.json")
        continue;
      if (entry.path().parent_path().filename().string().starts_with(
              "full-suite-"))
        suites.push_back(entry.path());
      else if (entry.path().parent_path().parent_path().filename() == "live")
        live.push_back(entry.path());
    }
  }
  std::sort(suites.begin(), suites.end());
  std::sort(live.begin(), live.end());
  std::set<fs::path> prelaunch_receipts;
  const auto prelaunch = [&](const fs::path &directory) {
    const auto receipt = prelaunch_final_obligation(owner, directory);
    if (!receipt)
      return false;
    hashes.update(prelaunch_selection_evidence(owner, *receipt));
    if (prelaunch_receipts.insert(*receipt).second)
      obligations.push_back({{"kind", "prelaunch"}, {"path", receipt->string()}});
    return true;
  };
  for (const auto &config : suites) {
    selection_document(evidence, config, hashes);
    const auto suite = config.parent_path();
    const auto present = [&](const char *name) {
      const auto path = suite / name;
      if (!fs::exists(fs::symlink_status(path)))
        return false;
      selection_document(evidence, path, hashes);
      return true;
    };
    const bool complete = present("result.json");
    const bool failed = present("failure.json");
    const bool finalization_failed = present("finalization-failure.json");
    if (!complete || failed || finalization_failed) {
      if (prelaunch(suite))
        continue;
      require(present("retirement.json"),
              "incomplete full suite must preserve native state");
      obligations.push_back({{"kind", "retirement"}, {"path", suite.string()}});
    } else {
      archive(suite.parent_path());
    }
  }
  for (const auto &config : live) {
    selection_document(evidence, config, hashes);
    if (prelaunch(config.parent_path()))
      continue;
    obligations.push_back(
        {{"kind", "live"}, {"path", config.parent_path().string()}});
  }
  return {{"bases", registered},
          {"obligations", obligations},
          {"active_histories", histories},
          {"evidence_sha256", hashes}};
}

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

namespace {
json fields(const json &value, std::initializer_list<const char *> names) {
  auto result = json::object();
  for (const auto name : names)
    result[name] = value.at(name);
  return result;
}

json dataset_storage(const json &value) {
  json properties = json::object();
  std::istringstream rows(value.at("storage").get<std::string>());
  constexpr std::string_view dataset = "ducklab/data\t";
  for (std::string line; std::getline(rows, line);) {
    std::string_view values = line;
    if (!values.starts_with(dataset))
      continue;
    values.remove_prefix(dataset.size());
    if (values.ends_with('\r'))
      values.remove_suffix(1);
    const auto split = values.find('\t');
    if (split != values.npos && values.find('\t', split + 1) == values.npos)
      properties[std::string(values.substr(0, split))] =
          values.substr(split + 1);
  }
  return properties;
}
} // namespace

json live_publication(const fs::path &owner, const fs::path &requested,
                      const json &request) {
  const auto proof = verify_live_case(owner, requested);
  require(proof.at("configuration_drift") == false,
          "configuration drift blocks publication");
  const Evidence evidence(owner);
  const auto directory = evidence.directory(requested);
  const auto config = evidence.document(
      directory / "config.json", proof.at("config_sha256").get<std::string>());
  const auto result = evidence.document(
      directory / "result.json", proof.at("result_sha256").get<std::string>());
  const auto &count = config.at("rows");
  require(config.at("source_sha256") == request.at("source_sha256") &&
              count.is_number_integer() && count >= 1000000,
          "require tested sources and at least one million seed rows");
  const auto resources = evidence.document(directory / "resource-summary.json");
  for (const auto role : {"primary", "controller"}) {
    const auto &record = resources.at(role);
    require(!record.at("observed_cpu_core_seconds").is_null() &&
                !record.at("memory_sampled_max_bytes").is_null(),
            "missing active-role CPU/memory observations");
  }
  const auto before = evidence.document(directory / "before.json");
  const auto recovered = evidence.document(directory / "recovered.json");
  const auto settled = evidence.document(directory / "settled.json");
  require(before.at("boot_id") != recovered.at("boot_id") &&
              before.at("pool").at("health") == "ONLINE" &&
              settled.at("pool").at("health") == "ONLINE",
          "native crash/recovery proof differs");

  const auto native = evidence.document(directory / "environment.json");
  auto environment = fields(native, {"cpu_model", "host_architecture",
                                     "host_kernel", "vms", "co_tenancy"});
  environment["docker"] = fields(
      native.at("docker"), {"ServerVersion", "KernelVersion", "Architecture",
                            "NCPU", "MemTotal", "Driver", "CgroupVersion"});
  for (auto &vm : environment.at("vms"))
    vm["state"] = fields(vm.at("state"),
                         {"Running", "ExitCode", "StartedAt", "FinishedAt"});

  std::set<fs::path> writer_journals;
  auto actor_resources = json::object();
  for (const auto &entry : fs::directory_iterator(directory)) {
    const auto path = entry.path();
    const auto name = path.filename().string();
    if (name.starts_with("writer-") && name.ends_with(".jsonl"))
      writer_journals.insert(evidence.file(path));
    if (name.ends_with("-resources.json"))
      actor_resources[path.stem().string()] = evidence.document(path);
  }
  auto writer = json::array();
  for (const auto &path : writer_journals)
    for (auto &row : events(path))
      writer.push_back(std::move(row));
  const auto seen = availability(
      {{"phases", events(evidence.file(directory / "phases.jsonl"))},
       {"writer", std::move(writer)},
       {"reader", events(evidence.file(directory / "reader.jsonl"))}});
  const auto rows = count.get<std::uint64_t>();
  const std::string run_size =
      rows == 2000000 ? "One functional2m-row"
                      : "One functional " + std::to_string(rows) + "-row";
  return {
      {"passed", true},
      {"case", directory.filename().string()},
      {"raw_directory", evidence.relative(directory)},
      {"config", config},
      {"proof", result.at("proof")},
      {"prior_case_native_rechecks",
       result.value("prior_cases", json::array())},
      {"availability", seen},
      {"phases", result.at("phases")},
      {"resources", resources},
      {"actors", result.at("actors")},
      {"controller_process_resources", result.at("controller")},
      {"actor_resources", actor_resources},
      {"native_artifacts",
       evidence.document(directory / "native-artifacts.json")},
      {"settings", evidence.document(directory / "settings.json")},
      {"workload_settings",
       evidence.document(directory / "workload-settings.json")},
      {"environment", environment},
      {"native_storage",
       {{"after_seed", dataset_storage(before)},
        {"after_reopen_actors_live", dataset_storage(recovered)},
        {"after_actors_stopped", dataset_storage(settled)}}},
      {"scope",
       run_size +
           " retained-disk QEMU/TCG crash observation; not "
           "native capacity, independent-host durability or HA. Standby "
           "inactive. "
           "Failed setup and all raw histories remain preserved. "
           "Successful/error "
           "latencies separate; p99 from small phase counts is near a maximum, "
           "not "
           "an established production tail. Cold-cache, physical disk loss, "
           "partitions, pressure, repeated recovery-performance comparisons "
           "and "
           "remaining deployment matrices are unrun."}};
}
} // namespace ducklab
