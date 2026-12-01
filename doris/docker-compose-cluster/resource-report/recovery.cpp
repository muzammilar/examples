#include "recovery.hpp"

#include <array>
#include <charconv>
#include <cmath>
#include <filesystem>
#include <map>
#include <set>
#include <stdexcept>

namespace doris {
namespace {
using nlohmann::json;

void need(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}

std::int64_t integer(const json &row, const char *field) {
  const auto &text = row.at(field).get_ref<const std::string &>();
  std::int64_t value{};
  const auto [end, error] =
      std::from_chars(text.data(), text.data() + text.size(), value);
  need(error == std::errc{} && end == text.data() + text.size(),
       "invalid native topology counter");
  return value;
}

bool flag(const json &row, const char *field) {
  auto text = row.at(field).get<std::string>();
  for (auto &letter : text)
    if (letter >= 'A' && letter <= 'Z')
      letter += 'a' - 'A';
  need(text == "true" || text == "false", "invalid native topology flag");
  return text == "true";
}

const json &backend(const json &snapshot, const std::string &root) {
  const auto &id = snapshot.at("Id").get_ref<const std::string &>();
  const auto &labels = snapshot.at("Config").at("Labels");
  need(id.size() == 64 && id.find_first_not_of("0123456789abcdef") == id.npos &&
           snapshot.at("Name") == "/doris-replicated-orders-be1-1" &&
           labels.at("com.docker.compose.project") ==
               "doris-replicated-orders" &&
           labels.at("com.docker.compose.service") == "be1" &&
           labels.at("com.docker.compose.project.working_dir") == root,
       "unexpected backend container identity");
  const auto &state = snapshot.at("State");
  const auto &start = state.at("StartedAt").get_ref<const std::string &>();
  need(!start.empty(), "missing backend incarnation");
  return state;
}

const json &stopped_backend(const json &snapshot, const std::string &root) {
  const auto &state = backend(snapshot, root);
  need(state.at("Status") == "exited" && state.at("Running") == false &&
           state.at("Paused") == false && state.at("Restarting") == false &&
           state.at("OOMKilled") == false &&
           state.at("Pid").is_number_integer() && state.at("Pid") == 0 &&
           state.at("ExitCode").is_number_integer() &&
           state.at("ExitCode") == 137,
       "expected stopped non-OOM backend with exit 137");
  const auto &start = state.at("StartedAt").get_ref<const std::string &>();
  const auto &finish = state.at("FinishedAt").get_ref<const std::string &>();
  need(!start.empty() && !finish.empty() && start != finish,
       "missing stopped backend incarnation");
  return state;
}

double number(const json &row, const char *field) {
  const auto &value = row.at(field);
  need(value.is_number(), "expected numeric elapsed time");
  const auto seconds = value.get<double>();
  need(std::isfinite(seconds) && seconds >= 0, "invalid elapsed time");
  return seconds;
}
} // namespace

json topology(const json &observed) {
  const auto &frontends = observed.at("frontends");
  need(frontends.is_array() && frontends.size() == 3,
       "expected three voting frontends");
  std::set<std::string> frontend_hosts, frontend_names;
  const auto cluster = integer(frontends.front(), "ClusterId");
  std::size_t leaders = 0;
  for (const auto &row : frontends) {
    const auto &name = row.at("Name").get_ref<const std::string &>();
    need(!name.empty() && frontend_names.insert(name).second &&
             frontend_hosts.insert(row.at("Host").get<std::string>()).second &&
             cluster > 0 && integer(row, "ClusterId") == cluster &&
             row.at("Role") == "FOLLOWER" && flag(row, "Join") &&
             flag(row, "Alive"),
         "invalid or duplicate voting frontend");
    leaders += flag(row, "IsMaster");
  }
  const std::set<std::string> expected_fe{"172.30.42.11", "172.30.42.12",
                                          "172.30.42.13"};
  need(frontend_hosts == expected_fe && leaders == 1,
       "wrong frontend placement or leader count");
  const auto &backends = observed.at("backends");
  need(backends.is_array() && backends.size() == 3, "expected three backends");
  std::set<std::string> backend_hosts;
  std::set<std::int64_t> backend_ids;
  for (const auto &row : backends) {
    const auto id = integer(row, "BackendId");
    need(id > 0 && backend_ids.insert(id).second &&
             backend_hosts.insert(row.at("Host").get<std::string>()).second &&
             flag(row, "Alive") && !flag(row, "SystemDecommissioned"),
         "invalid or duplicate backend");
  }
  const std::set<std::string> expected_be{"172.30.42.21", "172.30.42.22",
                                          "172.30.42.23"};
  need(backend_hosts == expected_be, "wrong backend placement");

  const auto &replicas = observed.at("replicas");
  need(replicas.is_array() && replicas.size() == 24,
       "expected 24 tablet replica records");
  struct Tablet {
    std::int64_t version;
    std::set<std::int64_t> owners;
  };
  std::map<std::int64_t, Tablet> tablets;
  std::set<std::int64_t> replica_ids;
  for (const auto &row : replicas) {
    const auto tablet = integer(row, "TabletId");
    const auto replica = integer(row, "ReplicaId");
    const auto version = integer(row, "Version");
    auto &record =
        tablets.try_emplace(tablet, Tablet{version, {}}).first->second;
    need(tablet > 0 && replica > 0 && replica_ids.insert(replica).second &&
             record.owners.insert(integer(row, "BackendId")).second &&
             version >= 0 && record.version == version &&
             row.at("State") == "NORMAL" &&
             integer(row, "LstFailedVersion") <= 0,
         "invalid, duplicate or inconsistent tablet replica");
  }
  need(tablets.size() == 8, "expected eight tablets");
  for (const auto &[tablet, record] : tablets) {
    (void)tablet;
    need(record.owners == backend_ids, "wrong tablet owners");
  }
  return {{"voting_frontends", frontends.size()},
          {"leaders", leaders},
          {"backends", backends.size()},
          {"tablets", tablets.size()},
          {"replica_records", replicas.size()},
          {"copies_per_tablet", backend_ids.size()},
          {"versions_agree", true}};
}

json outage_attempt(const json &attempt) {
  const auto &code = attempt.at("code");
  need(code.is_number_integer(), "expected verifier exit status");
  const auto elapsed = number(attempt, "elapsed_since_fault_s");
  need(number(attempt, "duration_s") <= elapsed,
       "attempt duration exceeds time since fault");
  const auto &error = attempt.at("stderr").get_ref<const std::string &>();
  need(error.find("wrong order") == error.npos &&
           error.find("incomplete output") == error.npos,
       "correctness violation; do not retry");
  if (code != 0)
    return nullptr;
  need(elapsed <= 90, "no exact fresh read within 90 seconds");
  const auto receipt =
      parse(attempt.at("stdout").get_ref<const std::string &>());
  constexpr std::array<std::pair<const char *, std::int64_t>, 6>
      expected_fields{{
          {"orders", 1000000},
          {"amount_cents", 599500000},
          {"expected_revision", 1},
          {"fixed_replica_index", -1},
          {"missing", 0},
          {"wrong", 0},
      }};
  for (const auto &[field, expected] : expected_fields) {
    const auto &value = receipt.at(field);
    need(value.is_number_integer() && value == expected,
         "fresh read does not match the full revision-1 oracle");
  }
  need(number(receipt, "query_and_fetch_verify_ms") >=
           number(receipt, "fetch_verify_ms"),
       "verifier fetch cannot outlast the complete query");
  return receipt;
}

void verify_backend_outage(const json &request) {
  const auto &root = request.at("root").get_ref<const std::string &>();
  const std::filesystem::path directory(root);
  need(directory.is_absolute() && directory == directory.lexically_normal(),
       "unexpected backend example root");
  const auto &selected = request.at("selected");
  const auto &running = backend(selected, root);
  need(running.at("Status") == "running" && running.at("Running") == true &&
           running.at("Paused") == false && running.at("Restarting") == false &&
           running.at("Pid").is_number_integer() && running.at("Pid") > 0,
       "expected an owned running backend");
  const auto killed = request.find("killed");
  const auto after = request.find("after");
  if (killed == request.end()) {
    need(after == request.end(), "missing killed backend receipt");
    return;
  }
  const auto &stopped = stopped_backend(*killed, root);
  need(selected.at("Id") == killed->at("Id") &&
           running.at("StartedAt") == stopped.at("StartedAt"),
       "stopped backend differs from the selected incarnation");
  if (after == request.end())
    return;
  const auto &final = stopped_backend(*after, root);
  need(killed->at("Id") == after->at("Id") &&
           stopped.at("StartedAt") == final.at("StartedAt") &&
           stopped.at("FinishedAt") == final.at("FinishedAt"),
       "backend changed incarnation during the outage");
}
} // namespace doris
