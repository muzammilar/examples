#include "report.hpp"
#include <cstdint>
#include <limits>
#include <map>
#include <set>
#include <sstream>
#include <stdexcept>

namespace orders {
std::string_view mirror_process_source_sha256() noexcept {
  return ORDER_REPORT_SOURCE_SHA256;
}
namespace {
using nlohmann::json;
void need(bool ok, const char *message) {
  if (!ok)
    throw std::runtime_error(message);
}
std::string text(const json &v) {
  auto s = v.get<std::string>();
  need(!s.empty() && s.find('\0') == s.npos,
       "invalid MirrorMaker evidence string");
  return s;
}
bool component(const std::string &s) {
  return !s.empty() && s != "." && s != ".." &&
         s.find_first_not_of("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVW"
                             "XYZ0123456789-_.") == s.npos;
}
std::uint64_t count(const json &v) {
  need(v.is_number_unsigned() ||
           (v.is_number_integer() && v.get<std::int64_t>() >= 0),
       "invalid MirrorMaker evidence counter");
  return v.get<std::uint64_t>();
}
std::string cid(const json &v) {
  auto s = text(v);
  need(s.size() == 64 && s.find_first_not_of("0123456789abcdef") == s.npos,
       "invalid immutable CRI identity");
  return s;
}
void roster(const json &rows, bool complete) {
  need(rows.is_object(), "expected native process identity map");
  std::set<std::string> containers;
  std::map<std::string, std::pair<std::string, std::string>> pods;
  std::map<std::string, std::string> uids;
  for (const auto &[key, member] : rows.items()) {
    const auto pod = text(member.at("pod")), name = text(member.at("name"));
    const auto uid = text(member.at("uid")), node = text(member.at("node"));
    need(component(pod) && component(name) && component(uid) &&
             component(node) && key == pod + "/" + name &&
             member.at("ready").is_boolean(),
         "invalid native process role");
    need(containers.insert(cid(member.at("container"))).second,
         "aliased native container identity");
    count(member.at("restarts"));
    const auto [entry, added] = pods.emplace(pod, std::pair{uid, node});
    need(added || entry->second == std::pair{uid, node},
         "inconsistent Pod identity across its containers");
    const auto [owner, first] = uids.emplace(uid, pod);
    need(first || owner->second == pod,
         "Pod UID shared by distinct native Pods");
  }
  if (complete) {
    for (const auto *side : {"east", "west"}) {
      for (int i = 0; i < 6; ++i) {
        const auto pod = std::string(side) + "-" + side +
                         (i < 3 ? "-controllers-" : "-brokers-") +
                         std::to_string(i);
        need(rows.contains(pod + "/kafka"),
             "missing native Kafka role before process fault");
      }
    }
    for (int i = 0; i < 2; ++i)
      need(rows.contains("replication-mirrormaker2-" + std::to_string(i) +
                         "/replication-mirrormaker2"),
           "missing native MirrorMaker worker before process fault");
  }
}
std::string volume(const json &inspection, const std::string &uid) {
  need(component(uid), "invalid Pod UID for data path");
  const auto &mounts = inspection.at("info").at("runtimeSpec").at("mounts");
  need(mounts.is_array(), "expected CRI runtime mounts");
  const json *match = nullptr;
  for (const auto &m : mounts) {
    if (m.at("destination") != "/var/lib/kafka/data")
      continue;
    need(match == nullptr, "ambiguous broker data mount");
    match = &m;
  }
  need(match != nullptr && match->at("type") == "bind",
       "broker data is not a native bind mount");
  const auto source = text(match->at("source"));
  const auto prefix =
      "/var/lib/kubelet/pods/" + uid + "/volumes/kubernetes.io~empty-dir/";
  need(source.starts_with(prefix),
       "broker data is not owned by the exact Pod UID");
  const auto suffix = source.substr(prefix.size());
  need(!suffix.empty() && suffix.size() <= 63 && suffix.front() != '-' &&
           suffix.back() != '-' &&
           suffix.find_first_not_of("abcdefghijklmnopqrstuvwxyz0123456789-") ==
               suffix.npos,
       "broker EmptyDir path is not one declared volume");
  const auto &options = match->at("options");
  need(options.is_array(), "invalid CRI mount options");
  bool writable = false;
  for (const auto &option : options) {
    const auto value = text(option);
    need(value != "ro", "broker EmptyDir is read-only");
    writable |= value == "rw";
  }
  need(writable, "broker EmptyDir is not writable");
  return source;
}
void inspection(const json &observed, const json &old) {
  const auto &s = observed.at("status"), &labels = s.at("labels");
  need(s.at("id") == cid(old.at("container")) &&
           s.at("state") == "CONTAINER_RUNNING" &&
           labels.at("io.kubernetes.pod.uid") == old.at("uid") &&
           labels.at("io.kubernetes.pod.name") == old.at("pod") &&
           labels.at("io.kubernetes.container.name") == old.at("name") &&
           labels.at("io.kubernetes.pod.namespace") == "kafka",
       "native crash target identity mismatch");
}
void cgroup(const std::string &raw, const std::string &id) {
  std::istringstream stream(raw);
  bool found = false;
  for (std::string line; std::getline(stream, line);) {
    const auto a = line.find(':'),
               b = a == line.npos ? a : line.find(':', a + 1);
    need(a != line.npos && a > 0 &&
             line.substr(0, a).find_first_not_of("0123456789") == line.npos &&
             b != line.npos && b + 1 < line.size() && line[b + 1] == '/' &&
             line.find('\0') == line.npos,
         "invalid proc cgroup evidence");
    const auto leaf = line.substr(line.rfind('/') + 1);
    found |= leaf == id || leaf == "cri-containerd-" + id + ".scope";
  }
  need(found, "CRI PID does not belong to the exact old container");
}
const json &records(const json &request) {
  const auto &rows = request.at("records").at("containers");
  need(rows.is_array(), "invalid CRI fencing list");
  std::set<std::string> seen;
  for (const auto &row : rows) {
    need(seen.insert(cid(row.at("id"))).second,
         "duplicate CRI fencing identity");
    const auto state = text(row.at("state"));
    need(state == "CONTAINER_CREATED" || state == "CONTAINER_RUNNING" ||
             state == "CONTAINER_EXITED" || state == "CONTAINER_UNKNOWN",
         "invalid CRI fencing state");
  }
  return rows;
}
void survivors(const json &before, const json &after,
               const std::set<std::string> &allowed) {
  roster(after, false);
  for (const auto &[key, old] : before.items()) {
    if (allowed.contains(key))
      continue;
    need(after.contains(key), "unrelated native survivor disappeared");
    const auto &now = after.at(key);
    for (const auto *field :
         {"pod", "name", "uid", "node", "container", "restarts"})
      need(now.at(field).dump() == old.at(field).dump(),
           "unrelated native survivor changed identity");
  }
}
} // namespace
nlohmann::json mirror_process(const nlohmann::json &r) {
  const auto mode = text(r.at("mode"));
  if (mode == "mirror-process-volume")
    return volume(r.at("inspection"), text(r.at("uid")));
  const auto &before = r.at("before");
  roster(before, true);
  if (mode == "mirror-process-survivors") {
    const auto &values = r.at("allowed");
    need(values.is_array(), "invalid admitted replacement roster");
    std::set<std::string> allowed;
    for (const auto &v : values) {
      auto key = text(v);
      need(before.contains(key) && allowed.insert(key).second,
           "invalid or repeated admitted replacement");
    }
    survivors(before, r.at("after"), allowed);
    return true;
  }
  const auto target = text(r.at("target"));
  const auto &old = before.at(target);
  const auto id = cid(old.at("container"));
  if (mode == "mirror-process-target") {
    need(old.at("ready") == true, "selected native process is not ready");
    const auto op = text(r.at("operation"));
    if (op == "mm2-worker-crash") {
      need(old.at("name") == "replication-mirrormaker2" &&
               (old.at("pod") == "replication-mirrormaker2-0" ||
                old.at("pod") == "replication-mirrormaker2-1"),
           "selected process is not a MirrorMaker worker");
      const auto &tasks = r.at("connect")
                              .at("east->west.MirrorSourceConnector")
                              .at("status")
                              .at("tasks");
      need(tasks.is_array(), "invalid source task owner list");
      bool owned = false;
      for (const auto &task : tasks) {
        auto worker = text(task.at("worker_id"));
        owned |= task.at("state") == "RUNNING" &&
                 worker.substr(0, worker.find('.')) == text(old.at("pod"));
      }
      need(owned, "selected worker no longer owns a running source task");
    } else {
      need(op == "west-broker-crash" || op == "west-empty-disk",
           "invalid native fault operation");
      need(old.at("name") == "kafka", "selected process is not a Kafka broker");
      const auto &partitions = r.at("partitions");
      need(partitions.is_array(), "invalid native leader observations");
      const json *leader = nullptr;
      for (const auto &p : partitions)
        if (p.at("topic") == r.at("topic") && count(p.at("partition")) == 0) {
          need(leader == nullptr, "ambiguous partition-zero leader");
          leader = &p;
        }
      need(leader != nullptr, "missing partition-zero leader");
      const auto broker = count(leader->at("leader"));
      need(broker >= 3 && broker <= 5 &&
               old.at("pod") == "west-west-brokers-" + std::to_string(broker),
           "selected broker no longer leads partition zero");
    }
    inspection(r.at("inspection"), old);
    const auto pid = count(r.at("inspection").at("info").at("pid"));
    need(pid > 1 &&
             pid <= static_cast<std::uint64_t>(std::numeric_limits<int>::max()),
         "unsafe native target PID");
    return {{"pid", pid},
            {"old_volume",
             old.at("name") == "kafka"
                 ? json(volume(r.at("inspection"), text(old.at("uid"))))
                 : json(nullptr)}};
  }
  if (mode == "mirror-process-cgroup") {
    cgroup(text(r.at("cgroup")), id);
    return true;
  }
  if (mode == "mirror-process-exited") {
    for (const auto &row : records(r))
      if (row.at("id") == id)
        return row.at("state") == "CONTAINER_EXITED";
    return true;
  }
  if (mode == "mirror-process-pod-fenced") {
    for (const auto &row : records(r))
      need(!((row.at("id") == id ||
              (row.contains("labels") &&
               row.at("labels").value("io.kubernetes.pod.uid", json(nullptr)) ==
                   old.at("uid"))) &&
             (row.at("state") == "CONTAINER_RUNNING" ||
              row.at("state") == "CONTAINER_UNKNOWN")),
           "an old Pod process remains alive before storage removal");
    return true;
  }
  if (mode == "mirror-process-pod") {
    inspection(r.at("inspection"), old);
    const auto &pod = r.at("pod");
    need(pod.at("apiVersion") == "v1" && pod.at("kind") == "Pod" &&
             pod.at("metadata").at("uid") == old.at("uid") &&
             pod.at("metadata").at("name") == old.at("pod") &&
             pod.at("metadata").at("namespace") == "kafka" &&
             pod.at("spec").at("nodeName") == old.at("node") &&
             (!pod.at("metadata").contains("deletionTimestamp") ||
              pod.at("metadata").at("deletionTimestamp").is_null()),
         "empty-disk Pod owner changed");
    const auto source = text(r.at("old_volume"));
    need(source == volume(r.at("inspection"), text(old.at("uid"))),
         "admitted EmptyDir identity changed");
    const auto name = source.substr(source.rfind('/') + 1);
    const auto &volumes = pod.at("spec").at("volumes");
    need(volumes.is_array(), "invalid Pod volume declarations");
    const json *match = nullptr;
    for (const auto &v : volumes)
      if (v.at("name") == name) {
        need(match == nullptr, "ambiguous Pod volume declaration");
        match = &v;
      }
    need(match && match->size() == 2 && match->contains("emptyDir") &&
             match->at("emptyDir").is_object() &&
             match->at("emptyDir").value("medium", json("")) == "",
         "empty-disk fault requires a disk-backed EmptyDir");
    return {{"path", "/api/v1/namespaces/kafka/pods/" + text(old.at("pod"))},
            {"options",
             {{"apiVersion", "v1"},
              {"kind", "DeleteOptions"},
              {"preconditions", {{"uid", old.at("uid")}}},
              {"propagationPolicy", "Background"}}}};
  }
  if (mode == "mirror-process-deleting") {
    const auto &pods = r.at("pods");
    const auto &items = pods.at("items");
    need(items.is_array() &&
             (!pods.contains("metadata") ||
              pods.at("metadata").value("continue", json("")) == ""),
         "incomplete Pod cleanup observation");
    bool seen = false;
    for (const auto &pod : items)
      if (pod.at("metadata").at("uid") == old.at("uid")) {
        need(!seen && pod.at("metadata").at("name") == old.at("pod") &&
                 !text(pod.at("metadata").at("deletionTimestamp")).empty(),
             "old Pod was not marked for native cleanup");
        seen = true;
      }
    return true;
  }
  if (mode == "mirror-process-restarted") {
    const auto &after = r.at("after");
    roster(after, false);
    if (!after.contains(target) || after.at(target).at("ready") != true ||
        after.at(target).at("container") == id)
      return false;
    const auto &now = after.at(target);
    need(r.at("empty_disk").is_boolean(), "invalid replacement storage mode");
    if (r.at("empty_disk") == true) {
      if (now.at("uid") == old.at("uid"))
        return false;
    } else
      need(now.at("uid") == old.at("uid") && now.at("node") == old.at("node"),
           "retained-volume crash replaced Pod storage");
    survivors(before, after, {target});
    return true;
  }
  if (mode == "mirror-process-volume-after") {
    need(volume(r.at("old_inspection"), text(old.at("uid"))) ==
             text(r.at("old_volume")),
         "original data-volume identity changed");
    const auto &now = r.at("after").at(target);
    inspection(r.at("inspection"), now);
    const auto source = volume(r.at("inspection"), text(now.at("uid")));
    need(r.at("empty_disk").is_boolean() &&
             ((source != text(r.at("old_volume"))) ==
              r.at("empty_disk").get<bool>()),
         "retained versus replaced data-volume identity is incorrect");
    return source;
  }
  if (mode == "mirror-process-directory-removed") {
    const auto &entries = r.at("entries");
    need(entries.is_array(), "invalid Pod directory observation");
    for (const auto &entry : entries)
      if (text(entry) == text(old.at("uid")))
        return false;
    return true;
  }
  throw std::runtime_error("unknown MirrorMaker process evidence mode");
}
} // namespace orders
