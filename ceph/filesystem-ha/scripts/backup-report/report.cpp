#include "report.hpp"
#include <algorithm>
#include <array>
#include <fstream>
#include <iomanip>
#include <limits>
#include <map>
#include <memory>
#include <openssl/evp.h>
#include <regex>
#include <set>
#include <sstream>
#include <stdexcept>
#include <sys/stat.h>
#include <tuple>
#include <vector>
namespace backup {
std::string_view source_sha256() { return REPORT_SOURCE_SHA256; }
namespace {
using nlohmann::json;
namespace fs = std::filesystem;
void require(bool value, const char *message) {
  if (!value)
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
std::int64_t stamp(const fs::path &path) {
  auto name = path.stem().string();
  const auto start = name.rfind('-');
  require(start != std::string::npos, "missing timestamp");
  const auto text = name.substr(start + 1);
  std::size_t used = 0;
  const auto value = std::stoll(text, &used);
  require(used == text.size() && value > 0, "invalid timestamp");
  return value;
}
json devices(const json &guest) {
  json result = json::object();
  std::istringstream lines(guest.at("diskstats").get<std::string>());
  std::string line;
  const std::regex whole("(?:vd|sd)[a-z]+");
  while (std::getline(lines, line)) {
    std::istringstream row(line);
    std::vector<std::string> fields;
    for (std::string field; row >> field;)
      fields.push_back(field);
    require(fields.size() >= 3, "invalid diskstats line");
    if (!std::regex_match(fields[2], whole))
      continue;
    require(fields.size() >= 13, "short whole-device diskstats");
    json values = json::object();
    for (const auto &[key, index, scale] :
         std::array<std::tuple<const char *, std::size_t, std::uint64_t>, 5>{
             {{"read_ios", 3, 1},
              {"write_ios", 7, 1},
              {"read_bytes", 5, 512},
              {"write_bytes", 9, 512},
              {"device_io_ms", 12, 1}}}) {
      const auto &text = fields[index];
      require(!text.empty() &&
                  text.find_first_not_of("0123456789") == std::string::npos,
              "invalid disk counter");
      const auto value = std::stoull(text);
      require(value <= UINT64_MAX / scale, "disk counter overflow");
      values[key] = value * scale;
    }
    require(!result.contains(fields[2]), "duplicate whole device");
    result[fields[2]] = values;
  }
  return result;
}
struct Paths {
  fs::path root, results, manifest, create, restore;
};
Paths paths(const Inputs &in) {
  const auto root = fs::canonical(in.root);
  const auto results = owned(root / "results", root, true);
  return {root, results, owned(in.manifest, results),
          owned(in.create, results, true), owned(in.restore, results, true)};
}
json select(const Paths &p) {
  json result = json::object();
  for (const auto &[label, folder, target] :
       std::array<std::tuple<const char *, fs::path, const char *>, 2>{
           {{"backup", p.create, "backup"},
            {"restore", p.restore, "restore"}}}) {
    const auto start = stamp(folder);
    std::vector<fs::path> candidates;
    for (const auto &entry : fs::directory_iterator(p.results)) {
      const auto name = entry.path().filename().string();
      if (!name.starts_with("resources-") ||
          entry.path().extension() != ".jsonl")
        continue;
      const auto time = stamp(entry.path());
      if (time > start || start - time >= 60000000000LL)
        continue;
      std::ifstream input(owned(entry.path(), p.results));
      std::string first;
      require(static_cast<bool>(std::getline(input, first)),
              "missing resource header");
      const auto header = json::parse(first);
      const auto &command = header.at("command");
      require(command.is_array(), "invalid resource command");
      if (std::find(command.begin(), command.end(), target) != command.end())
        candidates.push_back(entry.path());
    }
    require(candidates.size() == 1,
            "Expected exactly one matching resource observation");
    result[label] = {{"path", candidates[0].string()},
                     {"sha256", digest(candidates[0], p.results)}};
  }
  return result;
}
} // namespace
json observations(const Inputs &in) { return select(paths(in)); }
json guest_io(const json &before, const json &after) {
  json result = json::object();
  for (const auto &[node, guest] : after.at("guests").items()) {
    const auto &prior = before.at("guests").at(node);
    const auto initial = devices(prior), final = devices(guest);
    const auto same = prior.at("boot_id") == guest.at("boot_id");
    json deltas = json::object();
    for (const auto &[device, values] : final.items()) {
      bool valid = same && initial.contains(device);
      if (valid)
        for (const auto &[key, value] : values.items())
          if (count(value) < count(initial.at(device).at(key)))
            valid = false;
      if (valid) {
        deltas[device] = json::object();
        for (const auto &[key, value] : values.items())
          deltas[device][key] =
              count(value) - count(initial.at(device).at(key));
      } else
        deltas[device] = nullptr;
    }
    result[node] = {{"boot_id", guest.at("boot_id")},
                    {"same_boot", same},
                    {"whole_device_deltas", deltas}};
  }
  return result;
}
json report(const Inputs &in, const json &resources) {
  const auto p = paths(in);
  const auto manifest = load(p.manifest, p.results);
  const auto &source = manifest.at("source_fixture");
  const auto id = manifest.at("backup").get<std::string>();
  require(std::regex_match(id, std::regex("[0-9a-f]{32}")) &&
              p.manifest.filename() == "manifest.json" &&
              p.manifest.parent_path().filename() == id,
          "manifest path identity differs");
  require(manifest.at("quiescent_cut") == true &&
              manifest.at("file_level_only") == true,
          "unsupported backup contract");
  const auto created = load(p.create / "status.json", p.results),
             restored = load(p.restore / "status.json", p.results);
  require(created.at("manifest") ==
              p.manifest.lexically_relative(p.root).generic_string(),
          "Backup phase belongs to another manifest");
  require(created.at("passed") == true && restored.at("passed") == true &&
              restored.at("source_fsid") == source.at("fsid") &&
              restored.at("destination_fsid") != source.at("fsid"),
          "Independent restore did not pass");
  require(restored.at("total_acks") == manifest.at("total_acks") &&
              restored.at("acknowledged_bytes") == manifest.at("total_bytes"),
          "Restore counts differ from saved cut");
  require(restored.at("acknowledged_loss") == 0 &&
              restored.at("regenerated") == false,
          "restore has loss or regenerated data");
  json destination;
  std::size_t matches = 0;
  for (const auto &entry : fs::directory_iterator(p.results)) {
    const auto name = entry.path().filename().string();
    if (!name.starts_with("retired-fixture-") ||
        entry.path().extension() != ".json")
      continue;
    const auto value = load(entry.path(), p.results);
    if (value.value("fsid", json()) == restored.at("destination_fsid")) {
      destination = value;
      ++matches;
    }
  }
  require(matches == 1, "Expected exactly one destination fixture");
  require(destination.at("restored_from") == id,
          "destination fixture belongs to another backup");
  json cleanup = json::object();
  for (const auto &[label, fixture] :
       std::array<std::pair<const char *, json>, 2>{
           {{"source", source}, {"destination", destination}}}) {
    const auto fixture_id = fixture.at("id").get<std::string>();
    require(std::regex_match(fixture_id, std::regex("[0-9a-f]{32}")),
            "invalid fixture ID");
    const auto receipt =
        load(p.results / ("destroyed-" + fixture_id + ".json"), p.results);
    require(receipt.at("fixture") == fixture_id &&
                receipt.at("containers_absent") == true &&
                receipt.at("volume_absent") == true,
            "Owned state was not removed");
    cleanup[label] = receipt;
  }
  std::set<fs::path> archive_paths;
  std::uint64_t archive_bytes = 0, allocated = 0, acks = 0, bytes = 0;
  require(manifest.at("entries").is_array() && !manifest.at("entries").empty(),
          "missing archive entries");
  for (const auto &row : manifest.at("entries")) {
    const auto relative = fs::path(row.at("path").get<std::string>());
    require(!relative.is_absolute(), "absolute archive path");
    const auto file = owned(p.results / relative, p.manifest.parent_path());
    require(archive_paths.insert(file).second, "duplicate archive path");
    require(digest(file, p.results) == row.at("sha256").get<std::string>(),
            "Archive checksum changed");
    require(fs::file_size(file) == count(row.at("archive_bytes")),
            "archive size differs");
    add(archive_bytes, count(row.at("archive_bytes")));
    add(acks, count(row.at("acks")));
    add(bytes, count(row.at("bytes")));
    struct stat info{};
    require(::stat(file.c_str(), &info) == 0 && info.st_blocks >= 0,
            "archive stat failed");
    const auto blocks = static_cast<std::uint64_t>(info.st_blocks);
    require(blocks <= UINT64_MAX / 512, "allocation overflow");
    add(allocated, blocks * 512);
  }
  require(acks == count(manifest.at("total_acks")) &&
              bytes == count(manifest.at("total_bytes")),
          "archive totals differ");
  const auto selected = select(p);
  json windows = json::object();
  require(resources.is_object() && resources.size() == 2,
          "invalid resource envelope");
  for (const auto &[label, folder] :
       std::array<std::pair<const char *, fs::path>, 2>{
           {{"backup", p.create}, {"restore", p.restore}}}) {
    const auto &resource = resources.at(label);
    require(resource.at("path") == selected.at(label).at("path") &&
                resource.at("sha256") == selected.at(label).at("sha256"),
            "resource evidence changed");
    const auto &summary = resource.at("summary");
    require(summary.at("evidence") == selected.at(label).at("path"),
            "resource summary belongs to another path");
    const auto storage = load(folder / "resources-after.json", p.results),
               before = load(folder / "resources-before.json", p.results);
    json native = json::object(), kernels = json::object();
    std::uint64_t qcow = 0;
    for (const auto *key :
         {"df", "osd_perf", "data_pool_config", "metadata_pool_config"})
      native[key] = storage.at(key);
    for (const auto &disk : storage.at("virtual_disks"))
      add(qcow, count(disk.at("allocated_bytes")));
    for (const auto &[node, value] : storage.at("guests").items())
      kernels[node] = {{"kernel", value.at("kernel")},
                       {"boot_id", value.at("boot_id")}};
    windows[label] = {
        {"evidence", folder.lexically_relative(p.root).generic_string()},
        {"controller", load(folder / "duration.json", p.results)},
        {"docker_resources", summary},
        {"guest_disk_io", guest_io(before, storage)},
        {"native_storage", native},
        {"qcow2_allocated_bytes", qcow},
        {"guest_kernels", kernels}};
  }
  return {{"classification",
           "Bounded file-level recovery; no throughput comparison or full "
           "metadata-backup qualification"},
          {"manifest", manifest},
          {"manifest_sha256", digest(p.manifest, p.results)},
          {"restore", restored},
          {"cleanup", cleanup},
          {"archive_total_bytes", archive_bytes},
          {"archive_allocated_bytes", allocated},
          {"windows", windows},
          {"limitations", json::
                              parse(R"LIMITS(["Quiescent immutable ACK cut only; no ACL/xattr/hard-link/configuration or online-snapshot backup.", "Original containers and state volume were removed before creating the different destination FSID; only the rebuildable guest image was retained between runs.", "Archive and virtual disks remain on one physical computer; no off-site failure-domain or physical power-loss qualification.", "Native PG placement and fresh API readbacks are not independent raw-copy checksums or deep scrub.", "Outer Docker CPU includes QEMU emulation; host-controller and guest-process CPU scopes cannot be added to it.", "Workflow durations include verification/resource collection and exclude fresh guest provisioning; not production hardware RTO estimates.", "Compression is disabled; pool compression counters and file/archive/replicated bytes remain separate.", "Destination metadata pg_num read back 32 with pgp_num 8 despite bootstrap requesting eight PGs; source had 17 total PGs, destination 41. Creation-time autoscaling is suspected but not isolated. No matched-PG-layout performance comparison is claimed."])LIMITS")},
          {"application_source_sha256",
           digest(p.root / "files-workload/main.cpp", p.root)}};
}
} // namespace backup
