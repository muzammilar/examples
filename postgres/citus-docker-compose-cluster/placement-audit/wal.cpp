#include <charconv>
#include <cstdint>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>

#include <nlohmann/json.hpp>

namespace {
using Json = nlohmann::json;

void require(bool condition, std::string_view error) {
  if (!condition)
    throw std::runtime_error(std::string(error));
}

std::uint32_t lsn_part(std::string_view field) {
  std::uint32_t value = 0;
  const auto [end, error] =
      std::from_chars(field.data(), field.data() + field.size(), value, 16);
  require(!field.empty() && field.size() <= 8 && error == std::errc{} &&
              end == field.data() + field.size(),
          "Malformed native WAL position");
  return value;
}

std::uint64_t lsn(const Json &value) {
  const auto &string = value.get_ref<const std::string &>();
  const std::string_view text(string);
  const auto separator = text.find('/');
  require(separator != text.npos, "Malformed native WAL position");
  return (std::uint64_t{lsn_part(text.substr(0, separator))} << 32) |
         lsn_part(text.substr(separator + 1));
}
} // namespace

nlohmann::json wal_group(const nlohmann::json &request) {
  const auto &group = request.at("group");
  require(group.is_number_unsigned() && group.get<std::uint64_t>() <= INT32_MAX,
          "Invalid Citus group");
  const auto prefix = "s" + std::to_string(group.get<std::uint64_t>()) + "n";
  const std::set<std::string> expected{prefix + "0", prefix + "1",
                                       prefix + "2"};
  const auto primary = request.at("primary").get<std::string>();
  require(expected.contains(primary) && request.at("native_primary") == primary,
          "Citus has not learned the frozen primary");
  const auto &peers = request.at("peers");
  require(peers.is_array() && peers.size() == 2,
          "Native redundancy incomplete");
  std::set<std::string> observed;
  bool synchronous = false;
  for (const auto &peer : peers) {
    const auto name = peer.at("node").get<std::string>();
    require(name != primary && expected.contains(name) &&
                observed.insert(name).second && peer.at("state") == "streaming",
            "Native redundancy incomplete or repeated peer");
    synchronous |= peer.at("sync") == "sync";
  }
  require(synchronous, "No synchronous streaming standby");

  const auto &states = request.at("members");
  const auto &system_id = request.at("system_id");
  require(system_id.is_string() &&
              !system_id.get_ref<const std::string &>().empty() &&
              states.is_object() && states.size() == expected.size(),
          "Missing physical member roster");
  const auto cut = lsn(request.at("frozen_lsn"));
  for (const auto &name : expected) {
    const auto &member = states.at(name);
    const auto &replica = member.at("replica");
    require(member.at("system_id") == system_id && replica.is_boolean() &&
                replica.get<bool>() == (name != primary),
            "Wrong physical member or role");
    require(lsn(member.at("lsn")) >= cut, "Member behind frozen WAL barrier");
  }
  return {{"primary", primary},
          {"frozen_lsn", request.at("frozen_lsn")},
          {"peers", peers},
          {"members", states}};
}
