#include "report.hpp"
#include <cstdint>
#include <limits>
#include <stdexcept>

namespace orders {
std::string_view job_source_sha256() noexcept {
  return ORDER_REPORT_SOURCE_SHA256;
}
namespace {
using nlohmann::json;
void need(bool ok, const char *message) {
  if (!ok)
    throw std::runtime_error(message);
}
bool hex(const std::string &s, std::size_t length) {
  return s.size() == length &&
         s.find_first_not_of("0123456789abcdef") == s.npos;
}
std::uint64_t integer(const json &v) {
  need(v.is_number_unsigned() ||
           (v.is_number_integer() && v.get<std::int64_t>() >= 0),
       "invalid workload Job integer");
  return v.get<std::uint64_t>();
}
json manifest(const json &r, bool mirror) {
  const auto role = r.at("role").get<std::string>();
  const auto run = r.at("run_id").get<std::string>();
  const auto name = r.at("job_name").get<std::string>();
  const auto owner = r.at("owner").get<std::string>();
  const auto mode = r.at("verification_mode").get<std::string>();
  need(role == "producer" || role == "reader" || role == "verify",
       "invalid workload role");
  need(hex(run, 32) && !owner.empty() &&
           (mode == "verify" || mode == "diagnose"),
       "invalid workload identity or mode");
  const auto side = mirror ? r.at("side").get<std::string>() : std::string();
  need(!mirror || side == "east" || side == "west", "invalid MirrorMaker side");
  const auto prefix = mirror ? role + "-" + side + "-" + run.substr(0, 12)
                             : role + "-" + run.substr(0, 16);
  need((mirror || role == "verify") ? name.starts_with(prefix + "-") &&
                                          hex(name.substr(prefix.size() + 1), 8)
                                    : name == prefix,
       "workload Job name differs from role and run");
  const auto &plan = r.at("plan");
  need(plan.at("run_id") == run, "witness identity changed");
  need(!mirror || (plan.at("mirrored").is_boolean() &&
                   plan.at("mirrored") == (side == "west")),
       "MirrorMaker side/offset policy changed");
  if (mirror) {
    need(r.at("experiment").at("id") == run &&
             r.at("experiment").at("topic") == plan.at("topic"),
         "workload plan differs from its owning case");
    need(plan.at("bootstrap_servers") == side + "-kafka-bootstrap:9092" &&
             plan.at("group_id") == "live-" + side + "-" + run &&
             integer(plan.at("partitions")) == 6,
         "workload endpoint/group is not example-owned");
  }
  const auto duration = integer(plan.at("duration_seconds"));
  const auto minimum = integer(plan.at("minimum_messages"));
  need(duration <= static_cast<std::uint64_t>(
                       std::numeric_limits<std::int64_t>::max()) -
                       300 &&
           minimum >= 1 && minimum <= 2000000,
       "invalid workload Job plan bounds");
  const auto uid = integer(r.at("uid")), gid = integer(r.at("gid"));
  need(uid > 0 && uid <= 4294967294ULL && gid <= 4294967294ULL,
       "workload must run as a non-root host user");
  const auto case_prefix = "cases/" + run + "/" + (mirror ? side + "/" : "");
  const auto witness = mirror ? "/var/lab/mirroring/cases/" + run + "/" + side
                              : "/var/lab/witness/" + run;
  json volumes =
      json::array({{{"name", "witness"},
                    {"hostPath", {{"path", witness}, {"type", "Directory"}}}}});
  json mounts = json::array({{{"name", "witness"}, {"mountPath", "/witness"}}});
  if (mirror)
    mounts[0]["readOnly"] = role == "verify";
  json env = json::array();
  if (mirror)
    env.push_back({{"name", "WITNESS_DIR"}, {"value", "/witness"}});
  std::string gate = "/witness/start-" + role;
  if (role == "verify") {
    const auto output = r.at("output_relative").get<std::string>();
    need(output.starts_with(case_prefix) && output.back() != '/' &&
             output.find('\0') == output.npos,
         "verifier output must belong to this case");
    std::size_t start = 0;
    do {
      const auto end = output.find('/', start);
      const auto part =
          output.substr(start, end == output.npos ? end : end - start);
      need(!part.empty() && part != "." && part != "..",
           "invalid verifier output component");
      if (end == output.npos)
        break;
      start = end + 1;
    } while (true);
    volumes.push_back(
        {{"name", "output"},
         {"hostPath",
          {{"path",
            (mirror ? "/var/lab/mirroring/" : "/var/lab/control/") + output},
           {"type", "Directory"}}}});
    mounts[0]["readOnly"] = true;
    mounts.push_back({{"name", "output"}, {"mountPath", "/output"}});
    env.push_back({{"name", "MODE"}, {"value", mode}});
    env.push_back({{"name", "OUTPUT_DIR"}, {"value", "/output"}});
    gate = "/output/start";
  }
  if (!mirror)
    env.push_back({{"name", "WITNESS_DIR"}, {"value", "/witness"}});
  const auto binary = role == "producer" ? "/usr/local/bin/order-producer"
                                         : "/usr/local/bin/order-consumer";
  const auto image =
      mirror ? (role == "producer" ? "kafka-mirror-witness-producer:dev"
                                   : "kafka-mirror-replication-observer:dev")
             : (role == "producer" ? "kafka-strimzi-producer:dev"
                                   : "kafka-strimzi-consumer:dev");
  const std::string script =
      "for i in $(seq 1 300); do if [ -f \"$1\" ]; then exec \"$2\"; fi; sleep "
      "1; done; " +
      std::string(mirror ? "" : "echo startup-gate-timeout >&2; ") + "exit 1";
  const json labels = {{"lab.example/owner", owner},
                       {"lab.example/case", run},
                       {"lab.example/role", role}};
  const json container = {
      {"name", role},
      {"image", image},
      {"imagePullPolicy", "IfNotPresent"},
      {"command", json::array({"sh", "-ec", script, "gate", gate, binary})},
      {"env", env},
      {"volumeMounts", mounts},
      {"resources",
       {{"requests", {{"cpu", "100m"}, {"memory", "128Mi"}}},
        {"limits",
         {{"cpu", role == "verify" ? "2" : "1"},
          {"memory", role == "producer" ? "512Mi"
                     : role == "verify" && (mirror || minimum > 1000000)
                         ? "2Gi"
                         : "1Gi"}}}}},
      {"securityContext",
       {{"allowPrivilegeEscalation", false},
        {"readOnlyRootFilesystem", true},
        {"capabilities", {{"drop", json::array({"ALL"})}}}}}};
  json pod = {{"nodeName", mirror
                               ? "kafka-cross-cluster-mirroring-control-plane"
                               : "kafka-strimzi-jbod-control-plane"},
              {"tolerations",
               json::array({{{"key", "node-role.kubernetes.io/control-plane"},
                             {"operator", "Exists"},
                             {"effect", "NoSchedule"}}})},
              {"restartPolicy", "Never"},
              {"automountServiceAccountToken", false},
              {"terminationGracePeriodSeconds", 30},
              {"securityContext",
               {{"runAsNonRoot", true},
                {"runAsUser", uid},
                {"runAsGroup", gid},
                {"seccompProfile", {{"type", "RuntimeDefault"}}}}},
              {"volumes", volumes},
              {"containers", json::array({container})}};
  if (mirror)
    pod.erase("terminationGracePeriodSeconds");
  json result = {
      {"apiVersion", "batch/v1"},
      {"kind", "Job"},
      {"metadata",
       {{"name", name}, {"namespace", "kafka"}, {"labels", labels}}},
      {"spec",
       {{"backoffLimit", 0},
        {"activeDeadlineSeconds", duration + 300},
        {"template", {{"metadata", {{"labels", labels}}}, {"spec", pod}}}}}};
  if (mirror)
    result["metadata"].erase("namespace");
  return result;
}
json retained_manifest(const json &r) {
  const auto side = r.at("side").get<std::string>();
  const auto name = r.at("job_name").get<std::string>();
  const auto run = r.at("run_id").get<std::string>();
  const auto topic = r.at("topic").get<std::string>();
  const auto count = integer(r.at("count"));
  const auto prefix = "retained-" + side + "-";
  need((side == "east" || side == "west") && name.starts_with(prefix) &&
           hex(name.substr(prefix.size()), 16),
       "invalid retained-readback Job name");
  need(!run.empty() && run.find('\0') == run.npos && !topic.empty() &&
           topic.find('\0') == topic.npos && count >= 1 && count <= 2000000,
       "invalid retained-readback fixture");
  json environment = json::array(
      {{{"name", "BOOTSTRAP_SERVERS"},
        {"value", side + "-kafka-bootstrap:9092"}},
       {{"name", "TOPIC"}, {"value", topic}},
       {{"name", "GROUP_ID"}, {"value", name}},
       {{"name", "RUN_ID"}, {"value", run}},
       {{"name", "EXPECTED_COUNT"}, {"value", std::to_string(count)}},
       {{"name", "TIMEOUT_SECONDS"}, {"value", "1800"}}});
  if (side == "west" && r.contains("second_run") &&
      !r.at("second_run").is_null()) {
    const auto second = r.at("second_run").get<std::string>();
    need(second.find('\0') == second.npos, "invalid second retained run");
    environment.push_back({{"name", "SECOND_RUN_ID"}, {"value", second}});
  }
  const json labels = {{"app", "kafka-retained-consumer"}};
  const json container = {
      {"name", "consumer"},
      {"image", "kafka-mirror-consumer:dev"},
      {"imagePullPolicy", "IfNotPresent"},
      {"env", environment},
      {"resources",
       {{"requests", {{"cpu", "100m"}, {"memory", "64Mi"}}},
        {"limits", {{"cpu", "1"}, {"memory", "256Mi"}}}}},
      {"securityContext",
       {{"allowPrivilegeEscalation", false},
        {"readOnlyRootFilesystem", true},
        {"capabilities", {{"drop", json::array({"ALL"})}}}}}};
  const json pod = {{"restartPolicy", "Never"},
                    {"securityContext",
                     {{"runAsNonRoot", true},
                      {"runAsUser", 10001},
                      {"runAsGroup", 10001},
                      {"seccompProfile", {{"type", "RuntimeDefault"}}}}},
                    {"containers", json::array({container})}};
  return {
      {"apiVersion", "batch/v1"},
      {"kind", "Job"},
      {"metadata",
       {{"name", name}, {"namespace", "kafka"}, {"labels", labels}}},
      {"spec",
       {{"backoffLimit", 0},
        {"activeDeadlineSeconds", 1800},
        {"template", {{"metadata", {{"labels", labels}}}, {"spec", pod}}}}}};
}

// Kubernetes adds defaults and metadata; every explicitly requested field must
// survive.
void contains(const json &actual, const json &expected) {
  if (expected.is_object()) {
    need(actual.is_object(), "workload object changed");
    for (const auto &[key, value] : expected.items())
      contains(actual.at(key), value);
  } else if (expected.is_array()) {
    need(actual.is_array() && actual.size() == expected.size(),
         "workload list changed");
    for (std::size_t i = 0; i < expected.size(); ++i)
      contains(actual[i], expected[i]);
  } else
    need(actual.dump() == expected.dump(), "workload requested field changed");
}
std::string identity(const json &object, const std::string &key) {
  const auto &metadata = object.at("metadata");
  need(!metadata.contains("deletionTimestamp") ||
           metadata.at("deletionTimestamp").is_null(),
       "workload is being deleted");
  const auto value = metadata.at(key).get<std::string>();
  need(!value.empty() && value.find('\0') == value.npos,
       "missing workload identity");
  if (key == "name")
    need(value.size() <= 253 &&
             value.find_first_not_of(
                 "abcdefghijklmnopqrstuvwxyz0123456789-.") == value.npos &&
             value.front() != '-' && value.back() != '-',
         "invalid workload resource name");
  return value;
}
bool token_volume(const json &volume) {
  if (!volume.is_object() || volume.size() != 2 ||
      !volume.contains("projected"))
    return false;
  const auto name = volume.at("name").get<std::string>();
  if (!name.starts_with("kube-api-access-") || name.size() != 21 ||
      name.substr(16).find_first_not_of(
          "abcdefghijklmnopqrstuvwxyz0123456789") != name.npos)
    return false;
  const auto &projection = volume.at("projected");
  if (projection.value("defaultMode", json(420)) != 420 ||
      !projection.contains("sources"))
    return false;
  const auto &sources = projection.at("sources");
  if (!sources.is_array() || sources.size() != 3)
    return false;
  bool token = false, ca = false, ns = false;
  for (const auto &source : sources) {
    if (!source.is_object() || source.size() != 1)
      return false;
    if (source.contains("serviceAccountToken")) {
      const auto &v = source.at("serviceAccountToken");
      if (token || v.at("path") != "token" ||
          integer(v.at("expirationSeconds")) < 600 ||
          (v.contains("audience") && v.at("audience") != ""))
        return false;
      token = true;
    } else if (source.contains("configMap")) {
      const auto &v = source.at("configMap");
      if (ca || v.at("name") != "kube-root-ca.crt" ||
          v.at("items") !=
              json::array({{{"key", "ca.crt"}, {"path", "ca.crt"}}}))
        return false;
      ca = true;
    } else if (source.contains("downwardAPI")) {
      const auto &v = source.at("downwardAPI");
      if (ns || v.at("items") !=
                    json::array({{{"path", "namespace"},
                                  {"fieldRef",
                                   {{"apiVersion", "v1"},
                                    {"fieldPath", "metadata.namespace"}}}}}))
        return false;
      ns = true;
    } else
      return false;
  }
  return token && ca && ns;
}
void executable_spec(json actual, json expected, bool admitted_pod,
                     bool default_token = false) {
  for (const auto *field :
       {"initContainers", "ephemeralContainers", "hostAliases"})
    need(!actual.contains(field) || actual.at(field) == json::array(),
         "unexpected workload auxiliary input");
  for (const auto *field :
       {"hostPID", "hostIPC", "hostNetwork", "shareProcessNamespace"})
    need(!actual.contains(field) || actual.at(field) == false,
         "unexpected workload host namespace");
  need(!actual.contains("dnsConfig"), "unexpected workload DNS override");
  for (const auto *field :
       {"dnsPolicy", "schedulerName", "serviceAccountName"}) {
    const auto value = std::string_view(field) == "dnsPolicy" ? "ClusterFirst"
                       : std::string_view(field) == "schedulerName"
                           ? "default-scheduler"
                           : "default";
    need(actual.value(field, json(value)) == expected.value(field, json(value)),
         "workload effective Pod default changed");
  }
  need(!actual.contains("serviceAccount") ||
           actual.at("serviceAccount") == "default",
       "unexpected workload service account");
  need(integer(actual.value("terminationGracePeriodSeconds", json(30))) ==
           integer(expected.value("terminationGracePeriodSeconds", json(30))),
       "workload termination grace changed");
  need(actual.at("containers").is_array() &&
           actual.at("containers").size() == 1,
       "workload must have one container");
  auto &container = actual["containers"][0];
  auto &wanted = expected["containers"][0];
  for (const auto *field : {"args", "envFrom", "volumeDevices"})
    need(!container.contains(field) || container.at(field) == json::array(),
         "unexpected workload executable input");
  if (!wanted.contains("command"))
    need(!container.contains("command") ||
             container.at("command") == json::array(),
         "unexpected workload entrypoint override");
  for (const auto *field : {"workingDir", "lifecycle", "startupProbe",
                            "livenessProbe", "readinessProbe"})
    need(!container.contains(field), "unexpected workload execution override");
  for (const auto *field : {"stdin", "stdinOnce", "tty"})
    need(!container.contains(field) || container.at(field) == false,
         "unexpected workload interactive input");
  need(
      container.value("terminationMessagePath", json("/dev/termination-log")) ==
              "/dev/termination-log" &&
          container.value("terminationMessagePolicy", json("File")) == "File",
      "unexpected workload termination output");
  need(actual.at("securityContext") == expected.at("securityContext"),
       "unexpected workload Pod security settings");
  auto &security = container.at("securityContext");
  need(!security.contains("privileged") || security.at("privileged") == false,
       "unexpected privileged workload");
  auto &capabilities = security.at("capabilities");
  need(!capabilities.contains("add") || capabilities.at("add") == json::array(),
       "unexpected workload capability");
  security.erase("privileged");
  capabilities.erase("add");
  need(security == wanted.at("securityContext"),
       "unexpected workload container security override");
  actual["volumes"] = actual.value("volumes", json::array());
  expected["volumes"] = expected.value("volumes", json::array());
  container["volumeMounts"] = container.value("volumeMounts", json::array());
  wanted["volumeMounts"] = wanted.value("volumeMounts", json::array());
  // The API injects this local credential projection only into default-SA Pods.
  // It is absent from the saved Job template and is not application data.
  if (admitted_pod && default_token && actual["volumes"].size() == 1 &&
      container["volumeMounts"].size() == 1 &&
      token_volume(actual["volumes"][0])) {
    const auto name = actual["volumes"][0].at("name");
    need(
        container["volumeMounts"][0] ==
            json{{"name", name},
                 {"mountPath", "/var/run/secrets/kubernetes.io/serviceaccount"},
                 {"readOnly", true}},
        "unexpected service-account mount");
    actual["volumes"] = json::array();
    container["volumeMounts"] = json::array();
  }
  auto &mounts = container["volumeMounts"];
  auto &expected_mounts = wanted["volumeMounts"];
  need(mounts.is_array() && mounts.size() == expected_mounts.size(),
       "workload mount list changed");
  for (std::size_t i = 0; i < mounts.size(); ++i) {
    auto &mount = mounts[i];
    mount["readOnly"] = mount.value("readOnly", json(false));
    expected_mounts[i]["readOnly"] =
        expected_mounts[i].value("readOnly", json(false));
    need(mount.at("readOnly").is_boolean() &&
             mount.at("readOnly") == expected_mounts[i].at("readOnly"),
         "workload mount access changed");
    for (const auto *field : {"subPath", "subPathExpr"})
      need(!mount.contains(field) || mount.at(field) == "",
           "unexpected workload mount subpath");
    need(!mount.contains("mountPropagation") ||
             mount.at("mountPropagation") == "None",
         "unexpected workload mount propagation");
  }
  if (admitted_pod) {
    json tolerations = json::array();
    for (const auto &t : actual.value("tolerations", json::array())) {
      bool standard = false;
      for (const auto *key :
           {"node.kubernetes.io/not-ready", "node.kubernetes.io/unreachable"})
        standard |= t == json{{"key", key},
                              {"operator", "Exists"},
                              {"effect", "NoExecute"},
                              {"tolerationSeconds", 300}};
      if (!standard)
        tolerations.push_back(t);
    }
    actual["tolerations"] = std::move(tolerations);
    expected["tolerations"] = expected.value("tolerations", json::array());
  }
  contains(actual, expected);
}

json evaluate_job(const json &r, bool mirror) {
  const auto mode = r.at("mode").get<std::string>();
  const std::string prefix = mirror ? "mirror-job-" : "jbod-job-";
  const auto profile = mirror ? r.at("profile").get<std::string>() : "actor";
  need(profile == "actor" || (mirror && profile == "retained"),
       "invalid workload Job profile");
  const bool retained = profile == "retained";
  const auto expected = retained ? retained_manifest(r) : manifest(r, mirror);
  if (mode == prefix + "manifest")
    return expected;
  const bool completion = mirror && mode == prefix + "completion";
  need(completion || mode == prefix + "identity", "unknown workload Job mode");
  need(completion || r.at("require_ready").is_boolean(),
       "invalid startup readiness mode");
  const bool ready = !completion && r.at("require_ready") == true;
  const auto &job = r.at("job"), &pod = r.at("pod");
  const auto &job_spec = job.at("spec");
  need(integer(job_spec.value("parallelism", json(1))) == 1 &&
           integer(job_spec.value("completions", json(1))) == 1 &&
           job_spec.value("suspend", json(false)) == false &&
           job_spec.value("completionMode", json("NonIndexed")) == "NonIndexed",
       "workload Job must have one unsuspended nonindexed worker");
  auto outer = expected;
  outer["spec"]["template"].erase("spec");
  contains(job, outer);
  need(job.at("metadata").at("namespace") == "kafka",
       "unexpected workload Job namespace");
  executable_spec(job.at("spec").at("template").at("spec"),
                  expected.at("spec").at("template").at("spec"), false,
                  retained);
  const auto job_uid = identity(job, "uid"), pod_uid = identity(pod, "uid");
  contains(pod.at("metadata"),
           {{"namespace", "kafka"},
            {"labels", expected.at("metadata").at("labels")}});
  need(pod.at("apiVersion") == "v1" && pod.at("kind") == "Pod",
       "unexpected workload Pod type");
  const auto pod_name = identity(pod, "name");
  executable_spec(pod.at("spec"), expected.at("spec").at("template").at("spec"),
                  true, retained);
  if (mirror) {
    const auto &nodes = r.at("nodes");
    need(nodes.is_object() && !nodes.empty(),
         "missing owned workload node roster");
    need(pod_name.starts_with(r.at("job_name").get<std::string>() + "-"),
         "Pod name differs from its created Job");
    const auto node = pod.at("spec").value("nodeName", std::string());
    need((!ready && !completion && node.empty()) || nodes.contains(node),
         "workload Pod is not on a receipted kind node");
  }
  const auto &owners = pod.at("metadata").at("ownerReferences");
  need(owners.is_array() && owners.size() == 1, "ambiguous workload Pod owner");
  contains(owners[0], {{"apiVersion", "batch/v1"},
                       {"kind", "Job"},
                       {"name", r.at("job_name")},
                       {"uid", job_uid},
                       {"controller", true}});
  json receipt = {
      {"job_uid", job_uid}, {"pod_uid", pod_uid}, {"pod", pod_name}};
  const auto &pod_status = pod.value("status", json::object());
  const auto statuses = pod_status.value("containerStatuses", json::array());
  if (mirror) {
    need(statuses.is_array() && statuses.size() <= 1,
         "ambiguous workload container status");
    if (!statuses.empty() && statuses[0].contains("containerID") &&
        statuses[0].at("containerID") != "") {
      const auto container = statuses[0].at("containerID").get<std::string>();
      need(container.starts_with("containerd://") &&
               hex(container.substr(13), 64),
           "invalid workload native container identity");
      receipt["container_id"] = container;
    }
  }
  if (r.contains("expected_identity")) {
    const auto &original = r.at("expected_identity");
    for (const auto *key : {"job_uid", "pod_uid", "pod"})
      need(original.contains(key) && original.at(key).is_string() &&
               !original.at(key).get<std::string>().empty(),
           "incomplete original workload identity");
    contains(receipt, original);
  } else
    need(!completion, "completion requires an original workload identity");
  const auto status = job.value("status", json::object());
  const auto succeeded = integer(status.value("succeeded", json(0)));
  const auto failed = integer(status.value("failed", json(0)));
  bool completed_condition = false, failed_condition = false;
  const auto conditions = status.value("conditions", json::array());
  need(conditions.is_array(), "invalid workload Job conditions");
  for (const auto &condition : conditions) {
    const auto type = condition.at("type").get<std::string>();
    const auto truth = condition.at("status").get<std::string>();
    need(truth == "True" || truth == "False" || truth == "Unknown",
         "invalid workload Job condition status");
    completed_condition |= truth == "True" && type == "Complete";
    failed_condition |= truth == "True" && type == "Failed";
  }
  if (completion) {
    if (failed || failed_condition)
      return {{"state", "failed"}, {"identity", receipt}};
    need(succeeded <= 1, "workload completion count exceeds one Pod");
    if (!succeeded && !completed_condition)
      return {{"state", "pending"}, {"identity", receipt}};
    need(succeeded == 1 && completed_condition &&
             integer(status.value("active", json(0))) == 0,
         "workload completion observations disagree");
    need(pod_status.at("phase") == "Succeeded" && statuses.size() == 1 &&
             receipt.contains("container_id"),
         "owned workload Pod did not complete");
    const auto &container = statuses[0];
    const auto &state = container.at("state");
    need(container.at("name") == expected.at("spec")
                                     .at("template")
                                     .at("spec")
                                     .at("containers")[0]
                                     .at("name") &&
             integer(container.at("restartCount")) == 0 && state.is_object() &&
             state.contains("terminated") &&
             state.at("terminated").is_object() &&
             integer(state.at("terminated").at("exitCode")) == 0,
         "owned workload container did not exit successfully");
    for (const auto *alternative : {"waiting", "running"})
      need(!state.contains(alternative) || state.at(alternative).is_null(),
           "conflicting workload terminal state");
    return {{"state", "succeeded"}, {"identity", receipt}};
  }
  if (ready) {
    need(pod_status.at("phase") == "Running" && statuses.is_array() &&
             statuses.size() == 1,
         "workload Pod is not running");
    const auto &container = statuses[0];
    const auto &state = container.at("state");
    need(container.at("name") == r.at("role") &&
             container.at("ready") == true &&
             integer(container.at("restartCount")) == 0 && state.is_object() &&
             state.contains("running") && state.at("running").is_object(),
         "workload container is not ready at its startup gate");
    if (mirror)
      need(receipt.contains("container_id"),
           "ready workload lacks native container identity");
    for (const auto *alternative : {"waiting", "terminated"})
      need(!state.contains(alternative) || state.at(alternative).is_null(),
           "workload container has conflicting startup states");
    need(!succeeded && !failed && !completed_condition && !failed_condition,
         "workload Job already terminated");
  }
  return receipt;
}
} // namespace
nlohmann::json jbod_job(const nlohmann::json &r) {
  return evaluate_job(r, false);
}
nlohmann::json mirror_job(const nlohmann::json &r) {
  return evaluate_job(r, true);
}
} // namespace orders
