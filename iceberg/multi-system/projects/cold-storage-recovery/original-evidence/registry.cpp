#include "evidence.hpp"
#include "files.hpp"
#include <map>
#include <vector>

namespace compound {
std::string_view registry_source_sha256() { return EVIDENCE_SOURCE_SHA256; }

namespace {
using namespace evidence_files;
using Volume = std::array<std::string, 3>;

struct Scope {
  fs::path root;
  fs::path results;
  std::string project;
  bool historical;
};

Scope scope(const fs::path &path, const json &request) {
  const auto root = owned(path, path);
  const auto profile = string(request.at("profile"));
  const auto variant = string(request.at("variant"));
  require((profile == "historical" && variant.empty()) ||
              (profile == "current" && (variant.empty() || variant == "http")),
          "invalid fixture registry profile");
  const auto historical = profile == "historical";
  const auto lane =
      historical ? "" : (variant.empty() ? "-current" : "-current-http");
  const auto results =
      owned(historical ? root / "results"
                       : root / "results" / (std::string_view(lane).substr(1)),
            root);
  return {root, results, std::string("iceberg-multi-system") + lane,
          historical};
}

bool sibling(const fs::path &path, const Scope &scope) {
  if (!scope.historical)
    return false;
  const auto relative = path.lexically_relative(scope.results);
  return !relative.empty() && (*relative.begin() == "current" ||
                               *relative.begin() == "current-http");
}

bool uuid_v4(std::string_view value) {
  if (value.size() != 36 || value[14] != '4' ||
      std::string_view("89ab").find(value[19]) == value.npos)
    return false;
  for (std::size_t i = 0; i < value.size(); ++i) {
    if (i == 8 || i == 13 || i == 18 || i == 23) {
      if (value[i] != '-')
        return false;
    } else if (std::string_view("0123456789abcdef").find(value[i]) ==
               value.npos) {
      return false;
    }
  }
  return true;
}

Volume volume(const json &value) {
  Volume result{string(value.at("Name")), string(value.at("CreatedAt")),
                string(value.at("Mountpoint"))};
  require(std::ranges::all_of(result,
                              [](const auto &field) { return !field.empty(); }),
          "incomplete volume identity");
  return result;
}

json registry_json(std::string_view body) {
  require(body.find('\0') == body.npos, "NUL in fixture registry data");
  using Event = json::parse_event_t;
  std::vector<std::set<std::string>> keys;
  return json::parse(body, [&](int depth, Event event, json &value) {
    require(depth <= 32, "nested fixture registry data exceeds the limit");
    if (event == Event::object_start)
      keys.emplace_back();
    else if (event == Event::key)
      require(keys.back().insert(string(value)).second,
              "duplicate key in fixture registry data");
    else if (event == Event::object_end)
      keys.pop_back();
    return true;
  });
}

fs::path case_path(const json &record, const Scope &scope) {
  const auto identifier = string(record.at("run_id"));
  require(uuid_v4(identifier), "explicit lowercase version-4 UUID required");
  const auto value = string(record.at("case"));
  const fs::path relative(value);
  require(value.find('\0') == value.npos && !relative.is_absolute() &&
              std::ranges::none_of(
                  relative, [](const auto &part) { return part == ".."; }) &&
              relative.filename() == identifier &&
              relative.parent_path().filename() == "production",
          "invalid indexed case path");
  auto path = owned(scope.root / relative, scope.results);
  require(!sibling(path, scope),
          "indexed case is outside the selected lab's namespace");
  return path;
}

json index(const Scope &scope) {
  const auto path = owned(scope.results / "fixture-index.jsonl", scope.results);
  auto records = json::array();
  if (!fs::exists(path))
    return records;
  const auto body = bytes(path, scope.results);
  require(body.empty() || body.back() == '\n',
          "torn fixture index; preserve it");
  std::set<std::string> seen;
  for (std::size_t from = 0; from != body.size();) {
    const auto end = body.find('\n', from);
    auto record =
        registry_json(std::string_view(body).substr(from, end - from));
    case_path(record, scope);
    require(integer(record.at("version")) == 1 &&
                record.at("kind") == "register" &&
                seen.insert(string(record.at("run_id"))).second,
            "invalid/duplicate fixture index entry");
    require(integer(record.at("registered_ns")) > 0,
            "invalid fixture registration time");
    const auto checksum = string(record.at("case_sha256"));
    require(checksum.size() == 64 &&
                checksum.find_first_not_of("0123456789abcdef") == checksum.npos,
            "invalid indexed case metadata digest");
    volume(record.at("volume"));
    records.push_back(std::move(record));
    from = end + 1;
  }
  return records;
}

std::set<fs::path> existing_cases(const Scope &scope) {
  std::set<fs::path> result;
  if (!fs::exists(scope.results))
    return result;
  for (auto item = fs::recursive_directory_iterator(scope.results);
       item != fs::recursive_directory_iterator(); ++item) {
    const auto &path = item->path();
    if (sibling(path, scope)) {
      item.disable_recursion_pending();
      continue;
    }
    if (path.parent_path().filename() == "production" && item->is_directory())
      result.insert(owned(path, scope.results));
  }
  return result;
}

json case_metadata(const fs::path &path, const json &record,
                   const Scope &scope) {
  const auto input = owned(path / "case.json", path);
  if (!fs::exists(input))
    throw fs::filesystem_error(
        "missing indexed case evidence", input,
        std::make_error_code(std::errc::no_such_file_or_directory));
  const auto encoded = bytes(input, path);
  auto metadata = registry_json(encoded);
  const auto &kind = metadata.at("kind");
  require(
      (kind == "iceberg-storage-crash" || kind == "iceberg-compactor-crash") &&
          metadata.at("project") == scope.project &&
          metadata.at("run_id") == path.filename().string() &&
          hash(encoded) == string(record.at("case_sha256")) &&
          volume(metadata.at("volume")) == volume(record.at("volume")),
      "indexed case identity/metadata changed");
  return metadata;
}

json groups(const Scope &scope, const json &records) {
  auto result = json::array();
  std::map<Volume, std::size_t> positions;
  std::set<fs::path> indexed;
  for (const auto &record : records) {
    const auto path = case_path(record, scope);
    auto metadata = case_metadata(path, record, scope);
    const auto key = volume(metadata.at("volume"));
    indexed.insert(path);
    const auto [position, added] = positions.try_emplace(key, result.size());
    if (added)
      result.push_back({{"volume", key}, {"cases", json::array()}});
    result[position->second]["cases"].push_back(
        {path.string(), std::move(metadata)});
  }
  require(existing_cases(scope) == indexed,
          "missing or unregistered recovery case; retain storage");
  return result;
}

json case_files(const fs::path &path, const std::string &id,
                const json &metadata) {
  auto files = json::object();
  const auto add = [&](const fs::path &file) {
    const auto canonical = owned(file, path);
    if (!fs::is_regular_file(fs::symlink_status(canonical)))
      throw std::runtime_error("missing/non-regular evidence file: " +
                               canonical.string());
    files[canonical.lexically_relative(path).generic_string()] =
        digest(canonical, path);
  };
  add(path / "case.json");
  const auto workload = owned(path / ("recovery-" + id), path);
  if (fs::exists(workload)) {
    for (const auto &entry : fs::directory_iterator(workload)) {
      const auto name = entry.path().filename().string();
      if (name.ends_with(".json") || name.ends_with(".jsonl"))
        add(entry.path());
    }
  }
  for (const auto *name : {"before-kill.json", "after-kill.json",
                           "reopened.json", "phases.jsonl"}) {
    const auto file = owned(path / name, path);
    if (fs::exists(file))
      add(file);
  }
  if (metadata.at("kind") == "iceberg-compactor-crash") {
    if (id != "f1b2af24-f6c2-4bd2-8e44-a35392666f23")
      add(path / "compactor-evidence.json");
    for (const auto &directory :
         {path / "maintenance", workload / "observations"}) {
      const auto source = owned(directory, path);
      if (fs::exists(source))
        for (const auto &entry : fs::recursive_directory_iterator(source)) {
          owned(entry.path(), path);
          if (entry.is_regular_file())
            add(entry.path());
        }
    }
  }
  return files;
}

json fixture_stamp(const Scope &scope, const json &records, const json &cases) {
  require(cases.is_array() && !cases.empty(),
          "expected cases for fixture stamp");
  std::map<std::string, const json *> by_id;
  for (const auto &record : records)
    by_id.emplace(string(record.at("run_id")), &record);
  std::set<std::string> included;
  auto hashes = json::object();
  std::int64_t latest = 0;
  std::string last;
  for (const auto &item : cases) {
    const auto stated = fs::path(string(item));
    last = stated.filename().string();
    const auto found = by_id.find(last);
    require(found != by_id.end() && included.insert(last).second,
            "fixture stamp references an unregistered or repeated case");
    const auto &record = *found->second;
    const auto path = case_path(record, scope);
    require(path == stated,
            "fixture stamp case path differs from its registration");
    const auto metadata = case_metadata(path, record, scope);
    latest = std::max(latest, integer(metadata.at("created_ns")));
    hashes["@registration:" + last] = hash(record.dump(-1, ' ', true));
    auto files = json::object();
    if (last == "2b463a19-1a8c-43bf-b84d-5a0fa03f5836") {
      const auto failed = original_evidence(path, scope.project);
      files = failed.at("artifacts");
      latest = std::max(latest, integer(failed.at("latest_operation_ns")));
    } else {
      files = case_files(path, last, metadata);
      latest = latest_operation(path, files, latest, true);
    }
    require(files.at("case.json") == record.at("case_sha256"),
            "indexed case metadata changed during stamp");
    const auto prefix = path.lexically_relative(scope.root);
    for (auto &[name, digest] : files.items())
      hashes[(prefix / name).generic_string()] = std::move(digest);
  }
  return {{"fingerprint", hash(hashes.dump(-1, ' ', true))},
          {"latest_operation_ns", latest},
          {"last_case", last}};
}
} // namespace

nlohmann::json check_fixture_registry(const std::filesystem::path &root,
                                      const nlohmann::json &request) {
  const auto selected = scope(root, request);
  const auto records = index(selected);
  if (request.at("operation") == "index")
    return records;
  if (request.at("operation") == "stamp")
    return fixture_stamp(selected, records, request.at("cases"));
  require(request.at("operation") == "groups",
          "invalid fixture registry operation");
  return groups(selected, records);
}
} // namespace compound
