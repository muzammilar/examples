#include "report.hpp"
#include <cstdint>
#include <set>
#include <stdexcept>
#include <string>

namespace retained {
std::string_view finalization_source_sha256() { return RETAINED_SOURCE_SHA256; }
namespace {
using nlohmann::json;
void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}
std::uint64_t count(const json &value) {
  require(value.is_number_integer() &&
              (value.is_number_unsigned() || value.get<std::int64_t>() >= 0),
          "invalid verification counter");
  return value.get<std::uint64_t>();
}
const std::set<std::string> roles{"kafka-controller-1", "kafka-controller-2",
                                  "kafka-controller-3", "kafka-broker-1",
                                  "kafka-broker-2",     "kafka-broker-3",
                                  "postgres",           "connect-1",
                                  "connect-2",          "processor"};
void identities(const json &values) {
  require(values.is_object() && values.size() == roles.size(),
          "incomplete survivor roster");
  std::set<std::string> ids;
  for (const auto &role : roles) {
    const auto &row = values.at(role);
    const auto id = row.at("id").get<std::string>();
    require(id.size() == 64 &&
                id.find_first_not_of("0123456789abcdef") == id.npos &&
                ids.insert(id).second && row.at("start").is_string() &&
                !row.at("start").get_ref<const std::string &>().empty(),
            "invalid survivor identity");
  }
}
} // namespace
void verify_receipt(const nlohmann::json &result, std::string_view run_id,
                    std::string_view topic, bool mirrored) {
  require(result.at("strict_verification").is_boolean() &&
              result.at("strict_verification") == true &&
              result.at("diagnostic_only").is_boolean() &&
              result.at("diagnostic_only") == false &&
              count(result.at("diagnostic_order_errors")) == 0 &&
              result.at("run_id") == run_id && result.at("topic") == topic &&
              count(result.at("acknowledged_loss")) == 0 &&
              count(result.at("corruption")) == 0 &&
              count(result.at("observed_acknowledged")) ==
                  count(result.at("acknowledged")) &&
              result.at("mirrored_offset_policy").is_boolean() &&
              result.at("mirrored_offset_policy") == mirrored,
          "strict full-body/ACK reconciliation failed");
}
nlohmann::json finalization(const nlohmann::json &request) {
  const auto mode = request.at("mode").get<std::string>();
  if (mode == "verification") {
    const auto side = request.at("side").get<std::string>();
    require(side == "source" || side == "enriched",
            "unknown verification side");
    const auto &plan = request.at("plan"), &metadata = request.at("metadata");
    const auto run = request.at("case").get<std::string>();
    const auto owner = request.at("owner").get<std::string>();
    const auto topic =
        metadata.at(side == "source" ? "input" : "output").get<std::string>();
    require(!run.empty() && !owner.empty() && !topic.empty() &&
                metadata.at("id") == run &&
                metadata.at("owner").at("owner") == owner &&
                plan.at("run_id") == run && plan.at("topic") == topic &&
                plan.at("mirrored").is_boolean() &&
                plan.at("mirrored") == (side == "enriched"),
            "verification plan differs from owned experiment");
    verify_receipt(request.at("result"), run, topic, side == "enriched");
  } else {
    require(mode == "survivors", "unknown finalization mode");
    const auto &initial = request.at("initial"), &final = request.at("final");
    identities(initial);
    identities(final);
    const auto &target = request.at("target");
    require(target.is_null() || (target.is_string() &&
                                 roles.contains(target.get<std::string>())),
            "unknown survivor fault target");
    for (const auto &role : roles) {
      if (target == role)
        continue;
      const auto &old = initial.at(role), &now = final.at(role);
      if (old.at("id") != now.at("id") || old.at("start") != now.at("start"))
        throw std::runtime_error("unrelated survivor restarted: " + role);
    }
  }
  return true;
}
} // namespace retained
