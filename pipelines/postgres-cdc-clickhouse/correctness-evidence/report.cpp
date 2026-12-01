#include <algorithm>
#include <array>
#include <cerrno>
#include <cmath>
#include <cstdint>
#include <fcntl.h>
#include <filesystem>
#include <functional>
#include <map>
#include <memory>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <regex>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <unistd.h>
#include <utility>
#include <vector>

using Json = nlohmann::ordered_json;
Json verified_cdc_replicas(const Json &rows);
Json checked_cdc_group_fence(const Json &request);
namespace {
namespace fs = std::filesystem;
void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
fs::path owned(const fs::path &path, const fs::path &root) {
  require(path.native().find('\0') == std::string::npos && path.is_absolute() &&
              path == path.lexically_normal(),
          "Expected canonical report evidence path");
  const auto relative = path.lexically_relative(root);
  require(!relative.empty() && *relative.begin() != "..",
          "Report evidence escaped its owner");
  for (auto p = path;; p = p.parent_path()) {
    require(!fs::is_symlink(fs::symlink_status(p)),
            "Linked report evidence is not accepted");
    if (p == p.root_path())
      break;
  }
  return path;
}
Json parse(const std::string &body) {
  require(body.find('\0') == body.npos && !body.starts_with("\xef\xbb\xbf"),
          "NUL or BOM in report evidence");
  std::vector<std::set<std::string>> keys;
  return Json::parse(
      body, [&](int depth, Json::parse_event_t event, Json &value) {
        require(depth <= 64, "Report evidence nesting exceeds limit");
        if (event == Json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == Json::parse_event_t::key)
          require(keys.back().insert(value.get<std::string>()).second,
                  "Duplicate report evidence key");
        else if (event == Json::parse_event_t::object_end)
          keys.pop_back();
        return true;
      });
}
class Inputs {
  fs::path root;
  Json files = Json::object();
  std::string
  consume(const fs::path &path,
          const std::function<void(std::string_view)> &accept) const {
    owned(path, root);
    const int fd = ::open(path.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK);
    require(fd >= 0, "Cannot open report evidence");
    struct Close {
      int fd;
      ~Close() { ::close(fd); }
    } close{fd};
    struct stat before{}, after{}, current{};
    require(::fstat(fd, &before) == 0 && S_ISREG(before.st_mode),
            "Expected regular report evidence");
    using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
    Context context(EVP_MD_CTX_new(), EVP_MD_CTX_free);
    require(context &&
                EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) == 1,
            "Report SHA initialization failed");
    std::array<char, 65536> block{};
    while (true) {
      auto length = ::read(fd, block.data(), block.size());
      if (length < 0 && errno == EINTR)
        continue;
      require(length >= 0, "Report evidence read failed");
      if (!length)
        break;
      require(EVP_DigestUpdate(context.get(), block.data(), length) == 1,
              "Report SHA update failed");
      accept(std::string_view(block.data(), static_cast<std::size_t>(length)));
    }
    require(
        ::fstat(fd, &after) == 0 && ::lstat(path.c_str(), &current) == 0 &&
            S_ISREG(current.st_mode) && before.st_dev == after.st_dev &&
            before.st_ino == after.st_ino && before.st_size == after.st_size &&
            after.st_dev == current.st_dev && after.st_ino == current.st_ino &&
            after.st_size == current.st_size,
        "Report evidence identity changed while reading");
    std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
    unsigned length = 0;
    require(EVP_DigestFinal_ex(context.get(), bytes.data(), &length) == 1,
            "Report SHA finalization failed");
    std::string result;
    for (unsigned i = 0; i < length; ++i) {
      result += "0123456789abcdef"[bytes[i] >> 4];
      result += "0123456789abcdef"[bytes[i] & 15];
    }
    return result;
  }
  void remember(const fs::path &path, const std::string &sha) {
    const auto name = path.lexically_relative(root).generic_string();
    require(!files.contains(name) || files.at(name) == sha,
            "Report evidence changed between uses");
    files[name] = sha;
  }

public:
  explicit Inputs(fs::path owner) : root(std::move(owner)) {}
  std::string text(const fs::path &path) {
    std::string body;
    remember(path, consume(path, [&](auto block) {
               require(body.size() + block.size() <= 4 * 1024 * 1024,
                       "Report JSON exceeds 4 MiB");
               body += block;
             }));
    return body;
  }
  Json json(const fs::path &path) { return parse(text(path)); }
  void lines(const fs::path &path,
             const std::function<void(const std::string &)> &accept) {
    std::string line;
    remember(path, consume(path, [&](auto block) {
               for (char c : block) {
                 if (c == '\n') {
                   accept(line);
                   line.clear();
                 } else {
                   require(line.size() < 4 * 1024 * 1024,
                           "Report log record exceeds 4 MiB");
                   line += c;
                 }
               }
             }));
    if (!line.empty())
      accept(line);
  }
  void check(const Json &expected) const {
    require(expected.is_object(), "Expected report evidence bindings");
    for (const auto &[name, sha] : expected.items()) {
      require(name.find('\0') == name.npos, "NUL in report evidence reference");
      fs::path relative(name);
      require(!relative.empty() && !relative.is_absolute() &&
                  std::find(relative.begin(), relative.end(), "..") ==
                      relative.end(),
              "Invalid report evidence reference");
      require(consume(root / relative, [](auto) {}) == sha.get<std::string>(),
              "Report evidence changed after admission");
    }
  }
  const Json &bindings() const { return files; }
};
Json roster(const fs::path &root) {
  Json result = {{"cases", Json::array()},
                 {"observations", Json::array()},
                 {"streams", Json::array()},
                 {"infrastructure", Json::array()},
                 {"reconciliations", Json::array()}};
  const auto results = owned(root / "results", root);
  for (const auto &entry : fs::directory_iterator(results)) {
    const auto path = owned(entry.path(), root);
    const auto name = path.filename().string();
    if (name.starts_with("resources-") && name.ends_with(".jsonl")) {
      owned(path, root);
      result["streams"].push_back(
          path.lexically_relative(root).generic_string());
    }
    if (!entry.is_directory())
      continue;
    for (const auto &[label, file] : std::map<std::string, std::string>{
             {"cases", "status.json"},
             {"observations", "native-cgroup.json"},
             {"infrastructure", "status.json"},
             {"reconciliations", "reconciled.json"}}) {
      if ((label == "cases" && !name.starts_with("test-")) ||
          (label == "infrastructure" && !name.starts_with("docker-down-")))
        continue;
      if (fs::exists(path / file)) {
        owned(path / file, root);
        result[label].push_back(
            (path / file).lexically_relative(root).generic_string());
      }
    }
  }
  for (auto &[label, rows] : result.items())
    std::sort(rows.begin(), rows.end());
  return result;
}
void durability(const Json &source, const Json &target) {
  for (const auto name : {"synchronous_commit", "fsync", "full_page_writes"})
    require(source.at(name) == "on",
            "Source durability differs from the contract");
  require(target.is_object() && target.size() == 3 && target.contains("ch1") &&
              target.contains("ch2") && target.contains("ch3"),
          "Expected exact three target durability hosts");
  for (const auto &[host, settings] : target.items()) {
    static_cast<void>(host);
    std::set<std::string> names;
    require(settings.at("durability").is_array(),
            "Invalid target durability settings");
    bool quorum = false;
    for (const auto &row : settings.at("durability")) {
      const auto name = row.at("name").get<std::string>();
      require(names.insert(name).second && row.at("value").is_string(),
              "Repeated or invalid target durability setting");
      if (name == "insert_quorum")
        quorum = row.at("value") == "2";
    }
    require(quorum, "Target quorum differs from the contract");
    names.clear();
    const auto &tables = settings.at("table_durability");
    require(tables.is_array() && tables.size() == 3,
            "Expected exact three target durability tables");
    for (const auto &row : tables) {
      require(names.insert(row.at("name").get<std::string>()).second &&
                  row.at("fsync_after_insert") == "1" &&
                  row.at("fsync_part_directory") == "1",
              "Target table fsync settings differ from the contract");
    }
    require(names == std::set<std::string>{"cdc_history", "customers_state",
                                           "orders_state"},
            "Target durability table roster differs");
  }
}
std::string body_hash(const Json &reconciled) {
  const auto rows = verified_cdc_replicas(reconciled.at("replicas"));
  require(reconciled.at("wrong_or_missing").is_number_unsigned() &&
              reconciled.at("wrong_or_missing").get<std::uint64_t>() == 0,
          "Failed exact reconciliation cannot admit a report");
  return rows.at(0).at("body_sha256").get<std::string>();
}
void fence(Inputs &inputs, const fs::path &path) {
  Json ends = Json::object(), groups = Json::object();
  for (const auto name : {"cdc.public.customers", "cdc.public.orders"})
    ends[name] = inputs.text(path / (std::string(name) + "-ends.txt"));
  for (const auto name :
       {"postgres-handoff-customers", "postgres-handoff-orders"})
    groups[name] = inputs.text(path / (std::string(name) + ".txt"));
  const auto expected =
      checked_cdc_group_fence({{"ends", ends}, {"groups", groups}});
  require(nlohmann::json(inputs.json(path / "input-fence.json")).dump() ==
              nlohmann::json(expected).dump(),
          "Saved report offset fence differs from native observations");
}
Json actor_groups(Inputs &inputs, const fs::path &case_path) {
  Json result = Json::object();
  for (const auto &[role, event] : std::map<std::string, std::string>{
           {"reader", "read"}, {"writer", "ack"}}) {
    std::map<std::string, Json> phases;
    inputs.lines(case_path / (role + ".jsonl"), [&](const std::string &line) {
      if (!line.starts_with("{"))
        return;
      const auto row = parse(line);
      if (row.value("event", Json()) != event)
        return;
      const auto phase = row.at("phase").get<std::string>();
      const auto outcome = row.value("result", Json("ack")).get<std::string>();
      const auto &duration = row.at("duration_ms");
      require(duration.is_number() && std::isfinite(duration.get<double>()) &&
                  duration.get<double>() >= 0,
              "Invalid actor operation duration");
      if (!phases.contains(phase))
        phases[phase] = {{"durations_ms", Json::array()},
                         {"results", Json::object()}};
      phases[phase]["durations_ms"].push_back(duration);
      auto &counts = phases[phase]["results"];
      counts[outcome] = counts.value(outcome, std::uint64_t{0}) + 1;
    });
    result[role] = Json::object();
    for (auto &[phase, rows] : phases) {
      std::map<std::string, Json> sorted;
      for (const auto &[name, count] : rows["results"].items())
        sorted[name] = count;
      rows["results"] = sorted;
      result[role][phase] = std::move(rows);
    }
  }
  return result;
}
} // namespace

Json report_admission(const Json &request, bool recheck) {
  const fs::path root(request.at("root").get<std::string>());
  owned(root, root);
  Inputs inputs(root);
  const auto inventory = roster(root);
  if (recheck) {
    require(inventory.dump() == request.at("roster").dump(),
            "Report selection changed after admission");
    inputs.check(request.at("bindings"));
    return true;
  }
  fs::path case_path;
  Json status, failed = Json::array();
  for (const auto &name : inventory.at("cases")) {
    const auto path = root / name.get<std::string>();
    const auto record = inputs.json(path);
    require(record.at("passed").is_boolean(), "Invalid recovery case status");
    if (record.at("passed").get<bool>()) {
      static const std::regex identity("[0-9a-f]{32}");
      require(
          std::regex_match(record.at("fixture").get<std::string>(), identity) &&
              std::regex_match(record.at("run").get<std::string>(), identity),
          "Invalid passing fixture or run identity");
      case_path = path.parent_path();
      status = record;
    } else {
      Json row = {
          {"evidence",
           path.parent_path().lexically_relative(root).generic_string()}};
      row.update(record);
      failed.push_back(row);
    }
  }
  require(!case_path.empty(),
          "No passing recovery case; preserve the failed evidence");
  const auto reconciled = inputs.json(case_path / "reconciled.json");
  const auto expected_body = body_hash(reconciled);
  fs::path observed;
  for (const auto &name : inventory.at("observations")) {
    const auto directory = (root / name.get<std::string>()).parent_path();
    if (!fs::exists(directory / "reconciled.json"))
      continue;
    const auto candidate = inputs.json(directory / "reconciled.json");
    require(candidate.at("replicas").is_array() &&
                !candidate.at("replicas").empty(),
            "Invalid accounting reconciliation");
    if (candidate.at("replicas").at(0).at("body_sha256") == expected_body) {
      require(body_hash(candidate) == expected_body,
              "Accounting replicas disagree with the selected case");
      observed = directory;
    }
  }
  require(!observed.empty(),
          "No complete post-recovery resource/accounting observation");
  fs::path stream;
  Json header;
  for (const auto &name : inventory.at("streams")) {
    const auto path = root / name.get<std::string>();
    Json first;
    bool seen = false;
    inputs.lines(path, [&](const auto &line) {
      if (!seen) {
        first = parse(line);
        seen = true;
      }
    });
    require(seen, "Missing resource stream environment");
    const auto fixture = first.value("fixture", Json());
    if (fixture != status.at("fixture"))
      continue;
    const auto command = first.value("command", Json::array());
    require(command.is_array(), "Invalid resource command envelope");
    bool matches = false;
    for (const auto &part : command) {
      require(part.is_string(), "Invalid resource command");
      matches |= part == "snapshot-recovery";
    }
    if (matches) {
      stream = path;
      header = first;
    }
  }
  require(!stream.empty(), "No resource samples for this fixture");
  const auto source = inputs.json(observed / "source-settings.json");
  const auto target = inputs.json(observed / "clickhouse-settings.json");
  durability(source, target);
  fence(inputs, case_path);
  fence(inputs, observed);
  Json accounting = Json::object();
  for (const auto name : {"native-cgroup", "compression", "disk-space",
                          "source-settings", "clickhouse-settings", "replicas"})
    accounting[name] = inputs.json(observed / (std::string(name) + ".json"));
  Json overlap = Json::object(), recovery = Json::object();
  for (const auto name : {"snapshot-overlap-start", "snapshot-live-progress"})
    overlap[name] = inputs.json(case_path / (std::string(name) + ".json"));
  for (const auto name : {"held", "recovery-timing", "snapshot-counts-after",
                          "source-offsets-before", "source-offsets-after"})
    recovery[name] = inputs.json(case_path / (std::string(name) + ".json"));
  const auto teardown = inputs.json(
      root / "results" /
      ("down-" + status.at("fixture").get<std::string>() + ".json"));
  require(teardown.at("verified") == true,
          "Application teardown is not verified");
  Json infrastructure = Json::array();
  for (const auto &name : inventory.at("infrastructure")) {
    auto value = inputs.json(root / name.get<std::string>());
    if (value.value("fixture", Json()) == status.at("fixture"))
      infrastructure.push_back(std::move(value));
  }
  Json result = {
      {"status", status},
      {"application_teardown", teardown},
      {"infrastructure_teardown", infrastructure},
      {"evidence", case_path.lexically_relative(root).generic_string()},
      {"failed_cases", failed},
      {"snapshot_overlap", overlap},
      {"recovery", recovery},
      {"exact_reconciliation", reconciled},
      {"native_accounting", accounting}};
  auto actors = actor_groups(inputs, case_path);
  inputs.check(inputs.bindings());
  require(roster(root).dump() == inventory.dump(),
          "Report selection changed during admission");
  return {{"evidence", result},
          {"actor_groups", actors},
          {"resource_stream", stream.string()},
          {"resource_header", header},
          {"bindings", inputs.bindings()},
          {"roster", inventory}};
}
