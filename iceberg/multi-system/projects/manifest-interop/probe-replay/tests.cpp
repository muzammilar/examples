#include "replay.hpp"

#include <iostream>
#include <limits>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string>

namespace {

using manifest::Outcome;
using nlohmann::json;
constexpr auto prefix = "/warehouse/lab/test/metadata/";
const std::string path = std::string(prefix) + "manifest.avro";
const json stopped{
    {"Running", false}, {"Pid", 0}, {"OOMKilled", false}, {"ExitCode", 1}};
const json failure{{"passed", false},
                   {"dropped_requests", 1},
                   {"error", "Server returned nothing: " + path}};
const json success{{"passed", true},
                   {"dropped_requests", 0},
                   {"rows", 10'000},
                   {"amount_sum", 50'005'000}};
const json intent{{"action", "manifest-connection-close-intent"},
                  {"method", "GET"},
                  {"request_uri", path},
                  {"signed_host", "127.0.0.1:9999"},
                  {"ns", 1'795'360'000'000'000'001LL}};

json with(json value, std::string_view key, const json &next) {
  value[std::string(key)] = next;
  return value;
}

std::string line(const json &entry) { return entry.dump() + '\n'; }

void equal(Outcome actual, Outcome expected) {
  if (actual != expected)
    throw std::runtime_error("Incorrect probe decision");
}

void rejected(const auto &operation, std::string_view label) {
  try {
    operation();
  } catch (const std::exception &) {
    return;
  }
  throw std::runtime_error("Accepted invalid " + std::string(label));
}

void controls() {
  const std::string forwarded = line(with(intent, "action", "forward"));
  const auto closed = with(with(intent, "action", "manifest-connection-closed"),
                           "ns", 1'795'360'000'000'000'002LL);
  const std::string witness = line(intent) + line(closed);
  const auto clean = with(stopped, "ExitCode", 0);
  equal(manifest::assess_probe("healthy", clean, success, forwarded, "", 10'000,
                               prefix),
        Outcome::healthy);
  json observation{
      {"mode", "healthy"},         {"state", clean}, {"report", success},
      {"requests", json::array()}, {"stderr", ""},   {"rows", 10'000},
      {"metadata_prefix", prefix}};
  if (!manifest::score_observation(observation).at("passed").get<bool>())
    throw std::runtime_error("Empty healthy list API failed");
  rejected(
      [&] {
        manifest::score_observation(with(observation, "journal", forwarded));
      },
      "ambiguous request representation");
  observation.erase("requests");
  observation["journal"] = "";
  rejected([&] { manifest::score_observation(observation); },
           "empty raw journal");
  const auto fault = [&](const json &state, const json &report,
                         std::string_view requests,
                         std::string_view stderr_log = "") {
    return manifest::assess_probe("drop-data-manifest", state, report, requests,
                                  stderr_log, 10'000, prefix);
  };
  equal(fault(stopped, failure, witness), Outcome::handled_error);
  equal(fault(with(stopped, "ExitCode", 2), nullptr, witness,
              "SIGABRT: Server returned nothing"),
        Outcome::native_abort);

  for (const auto &changes : {
           with(stopped, "Running", true),
           with(stopped, "Pid", 12),
           with(stopped, "OOMKilled", true),
           with(stopped, "ExitCode", 137),
           with(stopped, "Pid", std::numeric_limits<std::uint64_t>::max()),
       })
    rejected([&] { fault(changes, failure, witness); }, "process exit");
  for (const auto &journal : {
           std::string{},
           line(closed),
           line(closed) + line(intent),
           witness.substr(0, witness.size() - 1),
           line(intent) + line(with(closed, "signed_host", "foreign")),
           line(intent) + line(with(closed, "ns",
                                    intent.at("ns").get<std::int64_t>() - 1)),
           line(intent) + line(with(closed, "request_uri",
                                    std::string(prefix) + "snap-1.avro")),
       })
    rejected([&] { fault(stopped, failure, journal); }, "request journal");
  rejected(
      [&] {
        fault(stopped, with(failure, "error", "Server returned nothing"),
              witness);
      },
      "unrelated SQL error");
  rejected(
      [&] {
        manifest::assess_probe("healthy", clean,
                               with(success, "amount_sum", 50'004'999),
                               forwarded, "", 10'000, prefix);
      },
      "healthy checksum");
  rejected(
      [&] {
        manifest::assess_probe("healthy", clean, success, forwarded, "",
                               9'000'000'000'000'000'000LL, prefix);
      },
      "overflowing checksum");
}

} // namespace

int main() {
  try {
    controls();
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
