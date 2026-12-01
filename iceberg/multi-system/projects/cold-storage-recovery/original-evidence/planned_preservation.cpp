#include "evidence.hpp"
#include "files.hpp"
#include <cerrno>
#include <fcntl.h>
#include <map>
#include <optional>
#include <regex>
#include <sys/stat.h>
#include <unistd.h>

namespace compound {
std::string_view planned_preservation_source_sha256() {
  return EVIDENCE_SOURCE_SHA256;
}
namespace {
using namespace evidence_files;
constexpr std::size_t receipt_limit = 4 * 1024 * 1024;

bool exact(const json &left, const json &right) {
  return left.dump() == right.dump();
}
fs::path canonical(const json &value) {
  const auto text = string(value);
  require(text.find('\0') == text.npos, "NUL in preservation path");
  const fs::path path(text);
  require(path.is_absolute() && path == path.lexically_normal(),
          "planned preservation requires canonical absolute paths");
  return owned(path, path);
}
fs::path relative(const std::string &name) {
  require(name.find('\0') == name.npos, "NUL in preservation reference");
  const fs::path path(name);
  require(!path.empty() && !path.is_absolute() &&
              std::find(path.begin(), path.end(), "..") == path.end(),
          "preservation reference escaped its owner");
  return path;
}
void uuid(const std::string &value) {
  static const std::regex pattern(
      "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}");
  require(std::regex_match(value, pattern),
          "explicit lowercase version-4 UUID required");
}

// Archive receipts can be replaced with a FIFO or link between inspection and
// opening. Open without following links or blocking, then inspect the actual
// fd.
class Records {
  fs::path root;
  std::map<fs::path, std::string> checked;
  std::pair<std::string, std::string>
  consume(const fs::path &path, std::optional<std::size_t> limit) const {
    const auto actual = owned(path, root);
    const int fd = ::open(actual.c_str(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK);
    require(fd >= 0, "cannot open planned preservation evidence");
    struct Close {
      int fd;
      ~Close() { ::close(fd); }
    } close{fd};
    struct stat before{}, after{}, current{};
    require(::fstat(fd, &before) == 0 && S_ISREG(before.st_mode),
            "preservation receipt must be a regular file");
    using Context = std::unique_ptr<EVP_MD_CTX, decltype(&EVP_MD_CTX_free)>;
    Context context(EVP_MD_CTX_new(), EVP_MD_CTX_free);
    require(context &&
                EVP_DigestInit_ex(context.get(), EVP_sha256(), nullptr) == 1,
            "preservation SHA initialization failed");
    std::string body;
    std::array<char, 65536> block{};
    while (true) {
      const auto length = ::read(fd, block.data(), block.size());
      if (length < 0 && errno == EINTR)
        continue;
      require(length >= 0, "preservation evidence read failed");
      if (length == 0)
        break;
      if (limit) {
        require(body.size() + static_cast<std::size_t>(length) <= *limit,
                "preservation receipt exceeds 4 MiB");
        body.append(block.data(), static_cast<std::size_t>(length));
      }
      require(EVP_DigestUpdate(context.get(), block.data(), length) == 1,
              "preservation SHA update failed");
    }
    require(
        ::fstat(fd, &after) == 0 && ::lstat(actual.c_str(), &current) == 0 &&
            S_ISREG(current.st_mode) && before.st_dev == after.st_dev &&
            before.st_ino == after.st_ino && before.st_size == after.st_size &&
            after.st_dev == current.st_dev && after.st_ino == current.st_ino &&
            after.st_size == current.st_size,
        "preservation evidence identity changed while reading");
    std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
    unsigned length = 0;
    require(EVP_DigestFinal_ex(context.get(), bytes.data(), &length) == 1,
            "preservation SHA finalization failed");
    return {body, hex(bytes.data(), length)};
  }
  void remember(const fs::path &path, const std::string &sha) {
    const auto [position, inserted] = checked.emplace(path, sha);
    require(inserted || position->second == sha,
            "preservation evidence changed between uses");
  }

public:
  explicit Records(fs::path owner) : root(std::move(owner)) {}
  json read(const fs::path &path) {
    const auto [body, sha] = consume(path, receipt_limit);
    remember(path, sha);
    require(body.find('\0') == body.npos && !body.starts_with("\xef\xbb\xbf"),
            "invalid preservation JSON framing");
    return json::parse(body);
  }
  std::string digest(const fs::path &path) {
    const auto sha = consume(path, std::nullopt).second;
    remember(path, sha);
    return sha;
  }
  void finish() const {
    for (const auto &[path, sha] : checked)
      require(consume(path, std::nullopt).second == sha,
              "preservation evidence changed during validation");
  }
};

json select_attempt(Records &records, const fs::path &case_path,
                    const fs::path &plans_path) {
  const auto directory = owned(case_path / "preservation-receipts", case_path);
  std::set<std::int64_t> starts;
  json selected;
  if (fs::exists(directory)) {
    for (const auto &entry : fs::directory_iterator(directory)) {
      const auto path = owned(entry.path(), case_path);
      uuid(path.filename().string());
      require(fs::is_directory(path),
              "preservation attempt must be a directory");
      const auto invocation = records.read(path / "invocation.json");
      require(invocation.at("run_id") == case_path.filename().string() &&
                  invocation.at("archive_id") == path.filename().string(),
              "preservation invocation identity differs");
      const auto started = integer(invocation.at("started_ns"));
      require(started > 0 && starts.insert(started).second,
              "preservation attempt timestamps are invalid or tied");
      if (selected.is_null() ||
          started > integer(selected.at("invocation").at("started_ns")))
        selected = {{"directory", path.string()}, {"invocation", invocation}};
    }
  }
  require(!selected.is_null(),
          "failed case has no completed preservation receipt");
  const fs::path path(string(selected.at("directory")));
  const auto receipt = records.read(path / "receipt.json");
  require(
      receipt.value("passed", json()) == false &&
          receipt.value("original_status", json()) == "failed" &&
          receipt.value("data_preservation_passed", json()) == true &&
          receipt.value("teardown_authorized", json()) == false &&
          receipt.value("run_id", json()) == case_path.filename().string() &&
          exact(receipt.value("invocation", json()), selected.at("invocation")),
      "preservation receipt is incomplete or changed its verdict");
  const auto plans = records.read(plans_path);
  require(selected.at("invocation").at("plan_sha256") ==
              records.digest(plans_path),
          "preservation receipt plan changed");
  const auto plan = plans.value(case_path.filename().string(), json::object());
  selected["receipt"] = receipt;
  selected["plan"] = plan;
  return selected;
}

void fences(const json &clients, const json &saved, const json &invocation,
            const json &receipt) {
  require(clients.is_array() && !clients.empty(),
          "missing preservation actor roster");
  std::map<std::string, const json *> expected;
  std::set<std::string> actor_ids, identifiers;
  for (const auto &client : clients) {
    const auto &record = client.at("record");
    require_stopped_process(record);
    require(expected.emplace(string(client.at("directory")), &record).second &&
                actor_ids.insert(string(record.at("id"))).second,
            "duplicate preservation actor identity");
  }
  require(saved.at("all_container_ids").is_array(),
          "invalid saved runtime listing");
  for (const auto &value : saved.at("all_container_ids"))
    require(identifiers.insert(string(value)).second,
            "saved runtime listing or fence set differs");
  const auto &rows = saved.at("fences");
  require(rows.is_array() && rows.size() == expected.size(),
          "saved runtime listing or fence set differs");
  for (const auto &row : rows) {
    const auto position = expected.find(string(row.at("directory")));
    require(position != expected.end(),
            "saved runtime listing or fence set differs");
    const auto &record = *position->second;
    const auto native =
        identifiers.contains(string(record.at("id"))) ? record : json();
    require(exact(row.at("record"), record) && exact(row.at("native"), native),
            "saved native proof does not fence the original actor");
    expected.erase(position);
  }
  const auto started = integer(invocation.at("started_ns"));
  const auto observed = integer(saved.at("observed_ns"));
  const auto completed = integer(receipt.at("completed_ns"));
  require(started <= observed && observed <= completed,
          "native fences do not belong to this preservation attempt");
}
json projection(Records &records, const fs::path &checkout,
                const fs::path &case_path, const json &request) {
  const auto plans =
      records.read(owned(canonical(request.at("plans")), checkout));
  const auto &plan = request.at("plan");
  require(exact(plans.at(case_path.filename().string()), plan) &&
              plan.at("case") ==
                  case_path.lexically_relative(checkout).generic_string(),
          "failed run has no matching reviewed preservation plan");
  const auto parent = owned(canonical(request.at("checkpoint")), checkout);
  const auto root = owned(canonical(request.at("readback")), parent);
  const auto run = case_path.filename().string();
  uuid(run);
  uuid(string(plan.at("checkpoint").at("id")));
  uuid(string(plan.at("readback").at("id")));
  require(parent.filename() == string(plan.at("checkpoint").at("id")) &&
              root == parent / "native-readback" /
                          string(plan.at("readback").at("id")),
          "reviewed restore path differs");
  require(records.digest(parent / "storage.tar.gz") ==
              string(plan.at("checkpoint").at("archive_sha256")),
          "reviewed checkpoint is not the original failed fixture");
  const auto invocation = records.read(root / "invocation.json");
  const auto proof = records.read(root / "result.json").at("verification");
  const auto verification = string(proof.at("verification_id"));
  uuid(verification);
  const auto directory =
      root / ("recovery-" + run) / "verifications" / verification;
  const auto verified = records.read(directory / "verified.json");
  const auto built = records.read(root / "built-source.json");
  require(records.digest(directory / "verified.json") ==
                  string(plan.at("readback").at("proof_sha256")) &&
              exact(verified, proof) &&
              invocation.at("case") ==
                  case_path.lexically_relative(checkout).generic_string() &&
              invocation.at("baseline_verification") ==
                  plan.at("baseline").at("verification_id") &&
              invocation.at("baseline_sha256") ==
                  plan.at("baseline").at("sha256") &&
              exact(invocation.at("source_witnesses"), request.at("witnesses")),
          "restored proof does not replay the reviewed source witness");
  check_cold_readback(checkout, {{"mode", "restored-proof"},
                                 {"proof", proof},
                                 {"baseline", request.at("baseline")},
                                 {"run_id", run},
                                 {"verification", verification},
                                 {"binary_sha", built.at("binary_sha256")}});
  const auto &baseline = request.at("baseline");
  require(baseline.at("qualified") == false &&
              baseline.at("diagnostic") == true,
          "baseline must retain its reviewed failed qualification");
  const auto metrics_path = directory / "storage-metrics.json";
  const auto metrics = records.read(metrics_path);
  require(proof.at("storage_metrics").at("sha256") ==
              records.digest(metrics_path),
          "native readback storage measurement changed");
  const auto native = check_native_versions(
      root, {{"directory", directory.lexically_relative(root).generic_string()},
             {"proof", proof},
             {"storage", metrics},
             {"require_versions", true}});
  json external = json::object();
  auto add = [&](const fs::path &path) {
    const auto sha = records.digest(path);
    external[path.lexically_relative(checkout).generic_string()] = sha;
    return sha;
  };
  require(request.at("selected_artifacts").is_object() &&
              request.at("witnesses").is_object(),
          "expected preservation artifact maps");
  for (const auto &[name, sha] : request.at("selected_artifacts").items())
    require(add(root / relative(name)) == string(sha),
            "selected preservation artifact changed");
  for (const auto &[name, sha] : request.at("witnesses").items())
    require(records.digest(root / ("recovery-" + run) / relative(name)) ==
                string(sha),
            "restored witness bytes changed");
  for (const auto &scope : {parent, root}) {
    for (const auto &entry : fs::directory_iterator(scope)) {
      const auto path = owned(entry.path(), scope);
      if (fs::is_regular_file(path))
        add(path);
      else
        require(fs::is_directory(path),
                "unexpected special preservation artifact");
    }
  }
  for (const auto &[name, sha] : native.at("artifacts").items())
    require(add(root / relative(name)) == string(sha),
            "native version evidence changed");
  add(metrics_path);
  records.finish();
  return {{"snapshot", proof.at("snapshot")},
          {"body_proof", proof.at("exports").at("duckdb").at("proof")},
          {"verification_id", verification},
          {"verification_sha256", plan.at("readback").at("proof_sha256")},
          {"checkpoint_id", parent.filename().string()},
          {"restore_volume", request.at("restored")},
          {"external_artifacts", external}};
}
} // namespace

nlohmann::json check_planned_preservation(const fs::path &input,
                                          const json &request) {
  const auto checkout = canonical(request.at("checkout"));
  require(input.is_absolute() && input == input.lexically_normal(),
          "planned preservation requires a canonical case path");
  const auto case_path = owned(input, checkout);
  Records records(checkout);
  const auto operation = request.at("operation");
  if (operation == "read") {
    const auto path = owned(canonical(request.at("file")), case_path);
    const auto result = records.read(path);
    records.finish();
    return result;
  }
  if (operation == "projection")
    return projection(records, checkout, case_path, request);
  const auto plans = canonical(request.at("plans"));
  const auto selected = select_attempt(records, case_path, plans);
  if (operation == "select") {
    records.finish();
    return selected;
  }
  require(operation == "replay", "unknown planned preservation operation");
  require(exact(selected, request.at("selected")),
          "preservation attempt changed during proof validation");
  const auto &receipt = selected.at("receipt");
  const auto &proof = request.at("preservation");
  require(
      exact(receipt.at("artifacts"), request.at("files")) &&
          exact(receipt.at("preservation"), proof) &&
          exact(receipt.at("native_heads").at(case_path.filename().string()),
                proof.at("snapshot")),
      "preserved source, witness, restore proof or native snapshot changed");
  const auto &invocation = selected.at("invocation");
  const fs::path directory(string(selected.at("directory")));
  require(invocation.at("source_sha256").is_object(),
          "invalid preserved source manifest");
  for (const auto &[name, sha] : invocation.at("source_sha256").items())
    require(records.digest(directory / "controller-source" / relative(name)) ==
                string(sha),
            "preserved controller source changed");
  require(request.at("files").is_object() &&
              proof.at("external_artifacts").is_object(),
          "expected preservation artifact maps");
  for (const auto &[name, sha] : request.at("files").items())
    require(records.digest(case_path / relative(name)) == string(sha),
            "original preservation artifact changed after admission");
  for (const auto &[name, sha] : proof.at("external_artifacts").items())
    require(records.digest(checkout / relative(name)) == string(sha),
            "external preservation artifact changed after admission");
  fences(request.at("clients"), receipt.at("native_fences"), invocation,
         receipt);
  require(exact(select_attempt(records, case_path, plans), selected),
          "preservation attempt changed during replay");
  records.finish();
  return (directory / "receipt.json").string();
}
} // namespace compound
