#include "evidence.hpp"
#include "replay.hpp"

#include <array>
#include <iomanip>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <set>
#include <sstream>
#include <string_view>
#include <vector>

namespace manifest {
namespace {
using namespace evidence;
constexpr std::string_view hex = "0123456789abcdef";

std::string version_four_key(std::string_view id) {
  const auto key = uuid_key(id);
  require(key.at(12) == '4' && std::string_view("89ab").find(key.at(16)) !=
                                   std::string_view::npos,
          "explicit lowercase version-4 UUID required");
  return key;
}

std::string sha256(std::string_view bytes) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> digest{};
  std::size_t size{};
  require(EVP_Q_digest(nullptr, "SHA256", nullptr, bytes.data(), bytes.size(),
                       digest.data(), &size) == 1 &&
              size == 32,
          "Could not calculate SHA-256");
  std::ostringstream hash;
  hash << std::setfill('0') << std::hex;
  for (std::size_t i = 0; i < size; ++i)
    hash << std::setw(2) << static_cast<unsigned>(digest[i]);
  return hash.str();
}

json parse_fixture_json(std::string_view bytes) {
  require(bytes.find('\0') == bytes.npos, "NUL byte in source fixture JSON");
  std::vector<std::set<std::string>> keys;
  return json::parse(
      bytes, [&keys](int depth, json::parse_event_t event, json &token) {
        require(depth <= 64, "Source fixture JSON is too deeply nested");
        if (event == json::parse_event_t::object_start)
          keys.emplace_back();
        else if (event == json::parse_event_t::object_end)
          keys.pop_back();
        else if (event == json::parse_event_t::key)
          require(keys.back().insert(token.get<std::string>()).second,
                  "Duplicate key in source fixture JSON");
        return true;
      });
}

void verify_inspection(const json &proof, const json &raw, const json &config,
                       const json &snapshot, std::string_view id,
                       std::string_view config_hash) {
  const auto &pin = proof.at("pin");
  const auto &bodies = pin.at("proof");
  const auto &body_hash = string(bodies, "body_sha256");
  const auto error = proof.value("error", json{});
  require(flag(proof, "passed") && (error.is_null() || error == "") &&
              proof.at("phase") == "before" &&
              proof.at("observation_id") == id &&
              pin.at("observation_id") == id &&
              snapshot.dump() == proof.at("catalog").dump() &&
              integer(bodies, "seed_rows") == integer(config, "seed_rows") &&
              body_hash.size() == 64 && digits(body_hash, hex),
          "source before inspection lacks a complete pinned-body proof");
  const auto &native = raw.at("load_table");
  const auto &metadata = native.at("metadata");
  const auto &snapshots = metadata.at("snapshots");
  require(snapshots.is_array(),
          "inspection native catalog snapshots must be an array");
  bool found = false;
  const auto snapshot_number = snapshot_id(snapshot);
  for (const auto &entry : snapshots)
    found |= integer(entry, "snapshot-id") == snapshot_number;
  require(
      flag(raw, "available") && raw.at("run_id") == config.at("run_id") &&
          raw.at("config_sha256") == config_hash &&
          native.at("metadata-location") == snapshot.at("metadata_location") &&
          metadata.at("table-uuid") == snapshot.at("table_uuid") &&
          integer(metadata, "current-snapshot-id") == snapshot_number && found,
      "inspection native catalog identity differs");
}

} // namespace

nlohmann::json select_fixture(std::string_view request) {
  using namespace evidence;
  const auto selection = parse_fixture_json(request);
  const fs::path root = string(selection, "case");
  require(root.is_absolute() && fs::canonical(root) == root,
          "source case must be an owned canonical directory");
  real_directory(root);
  const auto run = root.filename().string();
  const auto table = "recovery_" + version_four_key(run);
  const auto workload = root / ("recovery-" + run);
  auto artifacts = json::object();
  const auto read = [&](const fs::path &path) {
    require(fs::canonical(path) == path,
            "linked source fixture artifact: " + path.string());
    const auto bytes = read_file(path, 8 * 1024 * 1024);
    artifacts[path.lexically_relative(root).generic_string()] = sha256(bytes);
    return parse_fixture_json(bytes);
  };

  const auto indexed = read(root / "case.json");
  const auto config_path = workload / "config.json";
  const auto config = read(config_path);
  const auto config_hash =
      string(artifacts, config_path.lexically_relative(root).generic_string());
  require(integer(config, "version") == 1 && config.at("run_id") == run &&
              config.at("table") == table,
          "source configuration identity differs");

  const auto &inspection = selection.at("inspection");
  const auto &verification = selection.at("verification");
  require(inspection.is_null() || verification.is_null(),
          "select one verification or before inspection");
  json proof, snapshot, reference;
  std::int64_t rows{};
  if (!inspection.is_null()) {
    const auto &id = inspection.get_ref<const std::string &>();
    version_four_key(id);
    const auto directory = workload / "observations" / id;
    proof = read(directory / "inspection.json");
    const auto &pin = proof.at("pin");
    snapshot = pin.at("snapshot");
    rows = integer(pin.at("proof"), "rows");
    verify_inspection(proof, read(directory / "catalog.json"), config, snapshot,
                      id, config_hash);
  } else {
    json result;
    if (verification.is_null()) {
      result = read(root / "result.json");
      require(flag(result, "passed"),
              "default source result must be successful");
    }
    const auto &id = verification.is_null()
                         ? string(result, "verification_id")
                         : verification.get_ref<const std::string &>();
    version_four_key(id);
    const auto path = workload / "verifications" / id / "verified.json";
    proof = read(path);
    const auto &checksum =
        artifacts.at(path.lexically_relative(root).generic_string());
    require(!verification.is_null() ||
                result.at("verification_sha256") == checksum,
            "default source verification bytes changed");
    // Full witness and export qualification still uses the shared recovery
    // checker.
    require(
        flag(proof, "passed") && !flag(proof, "diagnostic"),
        "failed or diagnostic verification cannot authorize a manifest source");
    reference = {{"verification_id", id}, {"verification_sha256", checksum}};
    snapshot = proof.at("snapshot");
    rows =
        integer(proof.at("exports").at("duckdb").at("proof"), "rows_verified");
  }
  require(proof.at("run_id") == run && proof.at("config_sha256") == config_hash,
          "source proof/configuration mismatch");
  version_four_key(string(snapshot, "table_uuid"));
  snapshot_id(snapshot);
  metadata_prefix(snapshot, table);
  const auto seed = integer(config, "seed_rows");
  const auto batch = integer(config, "batch_rows");
  require(rows >= seed && seed > 0 && seed % 10000 == 0 && rows % 10000 == 0 &&
              batch > 0 && batch % 10000 == 0,
          "checksum requires complete aligned 10000-row cycles");
  return {{"metadata", indexed},    {"config", config},
          {"snapshot", snapshot},   {"known_rows", rows},
          {"artifacts", artifacts}, {"verification", reference}};
}
} // namespace manifest
