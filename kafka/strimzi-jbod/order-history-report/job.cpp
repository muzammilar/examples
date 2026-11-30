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
json manifest(const json &r) {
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
  const auto prefix = role + "-" + run.substr(0, 16);
  need(role == "verify" ? name.starts_with(prefix + "-") &&
                              hex(name.substr(prefix.size() + 1), 8)
                        : name == prefix,
       "workload Job name differs from role and run");
  const auto &plan = r.at("plan");
  need(plan.at("run_id") == run, "witness identity changed");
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
  json volumes = json::array(
      {{{"name", "witness"},
        {"hostPath",
         {{"path", "/var/lab/witness/" + run}, {"type", "Directory"}}}}});
  json mounts = json::array({{{"name", "witness"}, {"mountPath", "/witness"}}});
  json env = json::array();
  std::string gate = "/witness/start-" + role;
  if (role == "verify") {
    const auto output = r.at("output_relative").get<std::string>();
    need(output.starts_with("cases/" + run + "/") && output.back() != '/' &&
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
          {{"path", "/var/lab/control/" + output}, {"type", "Directory"}}}});
    mounts[0]["readOnly"] = true;
    mounts.push_back({{"name", "output"}, {"mountPath", "/output"}});
    env.push_back({{"name", "MODE"}, {"value", mode}});
    env.push_back({{"name", "OUTPUT_DIR"}, {"value", "/output"}});
    gate = "/output/start";
  }
  env.push_back({{"name", "WITNESS_DIR"}, {"value", "/witness"}});
  const auto binary = role == "producer" ? "/usr/local/bin/order-producer"
                                         : "/usr/local/bin/order-consumer";
  const auto image = role == "producer" ? "kafka-strimzi-producer:dev"
                                        : "kafka-strimzi-consumer:dev";
  const std::string script =
      "for i in $(seq 1 300); do if [ -f \"$1\" ]; then exec \"$2\"; fi; sleep "
      "1; done; echo startup-gate-timeout >&2; exit 1";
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
          {"memory", role == "producer"                      ? "512Mi"
                     : role == "verify" && minimum > 1000000 ? "2Gi"
                                                             : "1Gi"}}}}},
      {"securityContext",
       {{"allowPrivilegeEscalation", false},
        {"readOnlyRootFilesystem", true},
        {"capabilities", {{"drop", json::array({"ALL"})}}}}}};
  const json pod = {
      {"nodeName", "kafka-strimzi-jbod-control-plane"},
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
  return {
      {"apiVersion", "batch/v1"},
      {"kind", "Job"},
      {"metadata",
       {{"name", name}, {"namespace", "kafka"}, {"labels", labels}}},
      {"spec",
       {{"backoffLimit", 0},
        {"activeDeadlineSeconds", duration + 300},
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
  need(!value.empty(), "missing workload identity");
  return value;
}
void executable_spec(json actual, const json &expected, bool admitted_pod) {
  for (const auto *field : {"initContainers", "ephemeralContainers"})
    need(!actual.contains(field) || actual.at(field) == json::array(),
         "unexpected workload auxiliary container");
  for (const auto *field :
       {"hostPID", "hostIPC", "hostNetwork", "shareProcessNamespace"})
    need(!actual.contains(field) || actual.at(field) == false,
         "unexpected workload host namespace");
  const auto &container = actual.at("containers").at(0);
  for (const auto *field : {"args", "envFrom", "volumeDevices"})
    need(!container.contains(field) || container.at(field) == json::array(),
         "unexpected workload executable input");
  for (const auto *field : {"workingDir", "lifecycle"})
    need(!container.contains(field), "unexpected workload execution override");
  const auto &security = container.at("securityContext");
  need(!security.contains("privileged") || security.at("privileged") == false,
       "unexpected privileged workload");
  const auto &capabilities = security.at("capabilities");
  need(!capabilities.contains("add") || capabilities.at("add") == json::array(),
       "unexpected workload capability");
  const auto &mounts = container.at("volumeMounts");
  const auto &expected_mounts =
      expected.at("containers").at(0).at("volumeMounts");
  need(mounts.is_array() && mounts.size() == expected_mounts.size(),
       "workload mount list changed");
  for (std::size_t i = 0; i < mounts.size(); ++i) {
    const auto &mount = mounts[i];
    need(mount.value("readOnly", json(false)).dump() ==
             expected_mounts[i].value("readOnly", json(false)).dump(),
         "workload mount access changed");
    for (const auto *field : {"subPath", "subPathExpr"})
      need(!mount.contains(field) || mount.at(field) == "",
           "unexpected workload mount subpath");
    need(!mount.contains("mountPropagation") ||
             mount.at("mountPropagation") == "None",
         "unexpected workload mount propagation");
  }
  if (admitted_pod) {
    // DefaultTolerationSeconds adds these two Pod tolerations, not Job fields.
    json tolerations = json::array();
    for (const auto &t : actual.at("tolerations")) {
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
  }
  contains(actual, expected);
}
} // namespace
nlohmann::json jbod_job(const nlohmann::json &r) {
  const auto expected = manifest(r);
  if (r.at("mode") == "jbod-job-manifest")
    return expected;
  need(r.at("mode") == "jbod-job-identity", "unknown workload Job mode");
  const auto &job = r.at("job"), &pod = r.at("pod");
  const auto &job_spec = job.at("spec");
  need(integer(job_spec.value("parallelism", json(1))) == 1 &&
           integer(job_spec.value("completions", json(1))) == 1 &&
           job_spec.value("suspend", json(false)) == false &&
           job_spec.value("completionMode", json("NonIndexed")) == "NonIndexed",
       "workload Job must have one unsuspended nonindexed worker");
  contains(job, expected);
  executable_spec(job.at("spec").at("template").at("spec"),
                  expected.at("spec").at("template").at("spec"), false);
  const auto job_uid = identity(job, "uid"), pod_uid = identity(pod, "uid");
  contains(pod.at("metadata"),
           {{"namespace", "kafka"},
            {"labels", expected.at("metadata").at("labels")}});
  need(pod.at("apiVersion") == "v1" && pod.at("kind") == "Pod",
       "unexpected workload Pod type");
  const auto pod_name = identity(pod, "name");
  executable_spec(pod.at("spec"), expected.at("spec").at("template").at("spec"),
                  true);
  const auto &owners = pod.at("metadata").at("ownerReferences");
  need(owners.is_array() && owners.size() == 1, "ambiguous workload Pod owner");
  contains(owners[0], {{"apiVersion", "batch/v1"},
                       {"kind", "Job"},
                       {"name", r.at("job_name")},
                       {"uid", job_uid},
                       {"controller", true}});
  const json receipt = {
      {"job_uid", job_uid}, {"pod_uid", pod_uid}, {"pod", pod_name}};
  if (r.contains("expected_identity"))
    need(receipt == r.at("expected_identity"),
         "workload Job or Pod was replaced");
  need(r.at("require_ready").is_boolean(), "invalid startup readiness mode");
  if (r.at("require_ready") == true) {
    const auto &state = pod.at("status"),
               &statuses = state.at("containerStatuses");
    need(state.at("phase") == "Running" && statuses.is_array() &&
             statuses.size() == 1,
         "workload Pod is not running");
    const auto &status = statuses[0];
    const auto &container_state = status.at("state");
    need(status.at("name") == r.at("role") && status.at("ready") == true &&
             integer(status.at("restartCount")) == 0 &&
             container_state.is_object() &&
             container_state.contains("running") &&
             container_state.at("running").is_object(),
         "workload container is not ready at its startup gate");
    for (const auto *alternative : {"waiting", "terminated"})
      need(!container_state.contains(alternative) ||
               container_state.at(alternative).is_null(),
           "workload container has conflicting startup states");
    for (const auto *field : {"succeeded", "failed"})
      if (job.contains("status") && job.at("status").contains(field))
        need(integer(job.at("status").at(field)) == 0,
             "workload Job already terminated");
    if (job.contains("status") && job.at("status").contains("conditions")) {
      const auto &conditions = job.at("status").at("conditions");
      need(conditions.is_array(), "invalid workload Job conditions");
      for (const auto &condition : conditions) {
        const auto type = condition.at("type").get<std::string>();
        const auto status = condition.at("status").get<std::string>();
        need(status == "True" || status == "False" || status == "Unknown",
             "invalid workload Job condition status");
        need(status != "True" || (type != "Complete" && type != "Failed"),
             "workload Job has a terminal condition");
      }
    }
  }
  return receipt;
}
} // namespace orders
