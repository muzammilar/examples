#include <cctype>
#include <charconv>
#include <cstdint>
#include <map>
#include <optional>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>

#include <nlohmann/json.hpp>

namespace {
using Json = nlohmann::json;
using Number = std::uint64_t;
using Names = std::set<std::string>;

void require(bool valid, std::string_view error) {
  if (!valid)
    throw std::runtime_error(std::string(error));
}

const Json &rows(const Json &request, const char *field) {
  const auto &value = request.at(field);
  require(value.is_array(), "Expected a topology row array");
  return value;
}

std::string text(const Json &row, const char *field) {
  auto value = row.at(field).get<std::string>();
  require(!value.empty(), "Empty topology field");
  return value;
}

bool flag(const Json &row, const char *field) {
  auto value = text(row, field);
  for (auto &ch : value)
    ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
  require(value == "true" || value == "false",
          "Invalid native membership flag");
  return value == "true";
}

template <typename Integer> Integer number(const Json &row, const char *field) {
  const auto value = text(row, field);
  Integer result{};
  const auto [end, error] =
      std::from_chars(value.data(), value.data() + value.size(), result);
  require(error == std::errc{} && end == value.data() + value.size(),
          "Invalid tablet or member integer");
  return result;
}

void check_frontends(const Json &frontends) {
  require(frontends.size() == 3, "Expected three live voting FE members");
  Names names, hosts;
  int leaders = 0;
  for (const auto &row : frontends) {
    require(flag(row, "Alive") && text(row, "Role") == "FOLLOWER" &&
                names.insert(text(row, "Name")).second &&
                hosts.insert(text(row, "Host")).second,
            "Expected three distinct live voting FE members");
    leaders += flag(row, "IsMaster");
  }
  require(leaders == 1, "Expected exactly one FE leader");
}

std::set<Number> backend_ids(const Json &backends) {
  require(backends.size() == 3, "Expected three live backends");
  std::set<Number> ids;
  Names hosts;
  for (const auto &row : backends) {
    const auto id = number<Number>(row, "BackendId");
    require(id > 0 && flag(row, "Alive") && ids.insert(id).second &&
                hosts.insert(text(row, "Host")).second,
            "Expected three distinct live backends");
  }
  return ids;
}

void check_tablets(const Json &replicas, const std::set<Number> &backends) {
  struct Tablet {
    std::set<Number> owners;
    std::optional<Number> version;
  };
  std::map<Number, Tablet> tablets;
  std::set<Number> replica_ids;
  for (const auto &row : replicas) {
    const auto id = number<Number>(row, "TabletId");
    const auto replica = number<Number>(row, "ReplicaId");
    const auto version = number<Number>(row, "Version");
    require(id > 0 && replica > 0 && replica_ids.insert(replica).second,
            "Invalid or duplicate tablet replica identity");
    auto &tablet = tablets[id];
    require(tablet.owners.insert(number<Number>(row, "BackendId")).second,
            "Duplicate replica backend for tablet");
    require(!tablet.version || *tablet.version == version,
            "Replica version disagreement for tablet");
    tablet.version = version;
    require(text(row, "State") == "NORMAL" &&
                number<std::int64_t>(row, "LstFailedVersion") <= 0,
            "Unhealthy replica for tablet");
  }
  require(tablets.size() == 8, "Expected eight tablets");
  for (const auto &[id, tablet] : tablets) {
    require(tablet.owners == backends,
            "Wrong owners for tablet " + std::to_string(id));
  }
}

void check_pods(const Json &pods) {
  const Names workers{"doris-kubernetes-operator-worker",
                      "doris-kubernetes-operator-worker2",
                      "doris-kubernetes-operator-worker3"};
  const std::map<std::string, Names> expected{
      {"frontend", {"orders-fe-0", "orders-fe-1", "orders-fe-2"}},
      {"backend", {"orders-be-0", "orders-be-1", "orders-be-2"}},
  };
  std::map<std::string, Names> names, nodes;
  Names claims;
  for (const auto &pod : pods) {
    const auto role = text(pod, "role"), name = text(pod, "name");
    require(expected.contains(role) && expected.at(role).contains(name) &&
                names[role].insert(name).second &&
                nodes[role].insert(text(pod, "worker")).second,
            "Unexpected or repeated database pod placement");
    const auto &volumes = rows(pod, "claims");
    require(!volumes.empty(),
            "Every database member requires a persistent volume");
    for (const auto &volume : volumes) {
      const auto claim = volume.get<std::string>();
      require(!claim.empty() && claims.insert(claim).second,
              "Database members must use distinct persistent volume claims");
    }
  }
  for (const auto &[role, members] : expected) {
    require(names[role] == members && nodes[role] == workers,
            "Each role must occupy all three owned workers");
  }
}
} // namespace

nlohmann::json verify_topology(const nlohmann::json &request) {
  check_frontends(rows(request, "frontends"));
  const auto backends = backend_ids(rows(request, "backends"));
  const auto &replicas = rows(request, "replicas");
  check_tablets(replicas, backends);
  check_pods(rows(request, "pods"));
  return {{"voting_frontends", 3},
          {"leaders", 1},
          {"backends", 3},
          {"tablets", 8},
          {"replica_records", replicas.size()},
          {"copies_per_tablet", 3},
          {"versions_agree", true}};
}
