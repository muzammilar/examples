#include <algorithm>
#include <array>
#include <cstdint>
#include <limits>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>

#include <nlohmann/json.hpp>

namespace {
using Json = nlohmann::json;
constexpr std::string_view NS = "doris-lab";
constexpr std::string_view victim = "orders-be-0";

void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}

std::uint32_t count(const Json &value) {
  require(value.is_number_integer() &&
              (value.is_number_unsigned() || value.get<std::int64_t>() >= 0) &&
              value.get<std::uint64_t>() <
                  std::numeric_limits<std::uint32_t>::max(),
          "invalid Pod restart count");
  return value.get<std::uint32_t>();
}

std::string runtime_id(const Json &value) {
  const auto text = value.get<std::string>();
  constexpr std::string_view prefix = "containerd://";
  require(text.starts_with(prefix) && text.size() == prefix.size() + 64 &&
              text.find_first_not_of("0123456789abcdef", prefix.size()) ==
                  text.npos,
          "expected a full containerd ID");
  return text.substr(prefix.size());
}

const Json &status(const Json &pod, std::string_view component) {
  const auto &all = pod.at("status").at("containerStatuses");
  require(all.is_array() && all.size() == 1 &&
              all.front().at("name") == component,
          "unexpected Doris container status roster");
  return all.front();
}

Json member(const Json &pod, std::string_view name) {
  const auto &meta = pod.at("metadata");
  const auto &spec = pod.at("spec");
  const auto component = name.starts_with("orders-be-") ? "be" : "fe";
  const auto role = name.starts_with("orders-be-") ? "backend" : "frontend";
  const auto node = spec.at("nodeName").get<std::string>();
  const auto uid = meta.at("uid").get<std::string>();
  require(meta.at("name") == name && meta.at("namespace") == NS &&
              !uid.empty() && !meta.contains("deletionTimestamp") &&
              meta.at("labels").at("lab.example/role") == role &&
              (node == "doris-kubernetes-operator-worker" ||
               node == "doris-kubernetes-operator-worker2" ||
               node == "doris-kubernetes-operator-worker3"),
          "unexpected Doris Pod or worker identity");
  const auto &container = status(pod, component);
  const auto started = container.at("state").at("running").at("startedAt");
  require(container.at("ready") == true && started.is_string() &&
              !started.get_ref<const std::string &>().empty(),
          "Doris member is not ready and running");
  return {{"uid", uid},
          {"worker", node},
          {"container", container.at("containerID")},
          {"id", runtime_id(container.at("containerID"))},
          {"restarts", count(container.at("restartCount"))},
          {"start", started}};
}

Json members(const Json &pods) {
  constexpr std::array names{"orders-be-0", "orders-be-1", "orders-be-2",
                             "orders-fe-0", "orders-fe-1", "orders-fe-2"};
  require(pods.is_array() && pods.size() == names.size(),
          "expected all six Doris database members");
  Json result = Json::object();
  std::set<std::string> uids, tasks;
  for (const auto &pod : pods) {
    const auto name = pod.at("metadata").at("name").get<std::string>();
    require(std::ranges::find(names, name) != names.end(),
            "unexpected Doris member name");
    auto item = member(pod, name);
    require(uids.insert(item.at("uid").get<std::string>()).second &&
                tasks.insert(item.at("id").get<std::string>()).second &&
                result.emplace(name, std::move(item)).second,
            "duplicate Doris Pod or runtime task");
  }
  return result;
}

Json claims(const Json &rows) {
  require(rows.is_array(), "expected a PVC list");
  Json result = Json::object();
  std::set<std::string> uids;
  for (const auto &row : rows) {
    const auto &meta = row.at("metadata");
    const auto name = meta.at("name").get<std::string>();
    const auto uid = meta.at("uid").get<std::string>();
    require(meta.at("namespace") == NS && !meta.contains("deletionTimestamp") &&
                !name.empty() && !uid.empty() && uids.insert(uid).second &&
                result.emplace(name, uid).second,
            "invalid or duplicate retained PVC identity");
  }
  require(result.size() == 6, "expected six owned Doris PVCs");
  return result;
}

void confirm_cri(const Json &selected, const Json &status) {
  const auto &labels = status.at("labels");
  require(status.at("id") == selected.at("id") &&
              status.at("state") == "CONTAINER_RUNNING" &&
              status.at("metadata").at("name") == "be" &&
              count(status.at("metadata").at("attempt")) ==
                  selected.at("restarts") &&
              labels.at("io.kubernetes.pod.uid") == selected.at("uid") &&
              labels.at("io.kubernetes.pod.name") == victim &&
              labels.at("io.kubernetes.pod.namespace") == NS &&
              labels.at("io.kubernetes.container.name") == "be",
          "runtime task does not match the selected running backend");
}

Json restarted(const Json &selected, const Json &pod) {
  const auto &meta = pod.at("metadata");
  require(meta.at("name") == victim && meta.at("uid") == selected.at("uid") &&
              pod.at("spec").at("nodeName") == selected.at("worker"),
          "backend Pod was replaced or moved");
  const auto &observed = status(pod, "be");
  const auto baseline = count(selected.at("restarts"));
  const auto current = count(observed.at("restartCount"));
  require(current >= baseline && current <= baseline + 1,
          "backend restart counter changed unexpectedly");
  if (current == baseline || observed.at("ready") == false)
    return nullptr;
  auto admitted = member(pod, victim);
  const auto &end = observed.at("lastState").at("terminated");
  require(admitted.at("id") != selected.at("id") &&
              end.at("containerID") == selected.at("container") &&
              end.at("exitCode").is_number_integer() &&
              end.at("exitCode") == 137 && end.at("reason") == "Error" &&
              end.at("startedAt") == selected.at("start"),
          "no SIGKILL evidence for the selected backend process");
  return {{"status", observed}, {"member", std::move(admitted)}};
}
} // namespace

Json verify_recovery(const Json &request) {
  const auto mode = request.at("mode");
  if (mode == "plan") {
    auto before = members(request.at("pods"));
    auto selected = before.at(victim);
    selected["name"] = victim;
    return {{"before", std::move(before)},
            {"selected", std::move(selected)},
            {"claims", claims(request.at("claims"))}};
  }
  if (mode == "cri") {
    confirm_cri(request.at("selected"), request.at("status"));
    return true;
  }
  if (mode == "restarted")
    return restarted(request.at("selected"), request.at("pod"));
  if (mode == "retained") {
    auto expected = request.at("before");
    if (!request.at("restarted").is_null())
      expected[victim] = request.at("restarted");
    require(members(request.at("pods")) == expected &&
                claims(request.at("claims")) == request.at("before_claims"),
            "retained Doris Pod, process or storage identity changed");
    return true;
  }
  throw std::runtime_error("unknown Doris recovery check");
}
