#include "evidence.hpp"
#include "report.hpp"
#include <map>
#include <set>

namespace recovery_report {
namespace {
using detail::count;
using detail::require;
using nlohmann::json;
namespace fs = std::filesystem;
const std::set<std::string> guests{"ceph0", "ceph1", "ceph2"};

json audited_placement(const json &input) {
  const auto &status = input.at("status");
  const auto &osdmap = status.at("osdmap");
  require(count(osdmap.at("num_osds")) == 9 &&
              count(osdmap.at("num_up_osds")) == 9 &&
              count(osdmap.at("num_in_osds")) == 9,
          "Native RADOS redundancy is not fully restored");
  const auto &pools = input.at("pools");
  for (const auto *pool : {"labfs_meta", "labfs_data"}) {
    const auto &settings = pools.at(pool);
    require(count(settings.at("size")) == 3 &&
                count(settings.at("min_size")) == 2,
            "Pool durability differs from contract");
  }
  const auto &metadata = input.at("osd_metadata");
  require(metadata.is_array() && metadata.size() == 9,
          "Expected nine native OSDs");
  std::map<std::uint64_t, std::string> hosts;
  std::map<std::string, std::size_t> host_counts;
  json serialized_hosts = json::object();
  for (const auto &row : metadata) {
    const auto id = count(row.at("id"));
    const auto host = row.at("hostname").get<std::string>();
    require(guests.contains(host) && hosts.emplace(id, host).second,
            "Duplicate or foreign native OSD identity");
    ++host_counts[host];
    serialized_hosts[std::to_string(id)] = host;
  }
  for (const auto &guest : guests)
    require(host_counts[guest] == 3, "Expected three OSDs on each guest");

  const auto &pgmap = status.at("pgmap");
  const auto &pgs = input.at("pgs");
  const auto &distribution = pgmap.at("pgs_by_state");
  require(pgs.is_array() && !pgs.empty() &&
              pgs.size() == count(pgmap.at("num_pgs")) &&
              distribution.is_array() && distribution.size() == 1 &&
              distribution[0].at("state_name") == "active+clean" &&
              count(distribution[0].at("count")) == pgs.size(),
          "PG inventory does not match the complete clean native state");
  std::set<std::string> pg_ids;
  for (const auto &pg : pgs) {
    const auto id = pg.at("pgid").get<std::string>();
    const auto &replicas = pg.at("acting");
    require(!id.empty() && pg_ids.insert(id).second &&
                pg.at("state") == "active+clean" && replicas.is_array() &&
                replicas.size() == 3,
            "Invalid or duplicate native PG");
    std::set<std::string> placement;
    for (const auto &replica : replicas) {
      const auto osd = hosts.find(count(replica));
      require(osd != hosts.end(), "PG references an unobserved OSD");
      placement.insert(osd->second);
    }
    require(placement == guests,
            "PG placement does not span three native guest hosts");
  }
  const auto &quorum = input.at("quorum_names");
  require(quorum.is_array() && quorum.size() == guests.size() &&
              quorum.get<std::set<std::string>>() == guests,
          "Monitor quorum not restored");
  return {{"pgs", pgs}, {"hosts", serialized_hosts}, {"quorum_names", quorum}};
}
} // namespace

std::string_view placement_source_sha256() { return REPORT_SOURCE_SHA256; }

json placement(const fs::path &root, const fs::path &path) {
  std::ifstream stream(detail::owned(path, root), std::ios::binary);
  require(bool(stream), "Cannot open placement evidence");
  std::array<char, 65536> block{};
  std::string document;
  constexpr auto max_document_bytes = 32 * 1024 * 1024;
  while (stream.read(block.data(), block.size()) || stream.gcount()) {
    const std::string_view bytes(block.data(), stream.gcount());
    require(bytes.find('\0') == bytes.npos, "NUL in placement evidence");
    require(bytes.size() <= max_document_bytes - document.size(),
            "Oversized placement evidence");
    document.append(bytes);
  }
  require(stream.eof() && !stream.bad(), "Cannot read placement evidence");
  return audited_placement(json::parse(document));
}

json blocked_before_publication(const fs::path &root, const fs::path &path,
                                std::string_view run) {
  require(run.size() == 32 &&
              run.find_first_not_of("0123456789abcdef") == run.npos,
          "Invalid failed actor run identifier");
  std::ifstream stream(detail::owned(path, root), std::ios::binary);
  require(bool(stream), "Cannot open failed actor evidence");
  bool mount_failure = false;
  for (std::string line; detail::read_line(stream, line);) {
    require(line.find('\0') == line.npos, "NUL in failed actor evidence");
    if (!line.starts_with('{'))
      continue;
    const auto row = json::parse(line);
    const auto event = row.value("event", "");
    require(event != "connected" && event != "attempt" && event != "ack" &&
                event != "ambiguous",
            "No-publication claim differs from original actor log");
    if (event == "fatal" && row.at("error").get<std::string>().starts_with(
                                "mount native CephFS client:"))
      mount_failure = true;
  }
  require(stream.eof() && !stream.bad() && mount_failure,
          "No-publication claim lacks the original native mount failure");
  return true;
}
} // namespace recovery_report
