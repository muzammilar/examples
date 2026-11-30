#include "history.hpp"
#include <iostream>
#include <stdexcept>
namespace {
using ducklab::json;
void require(bool valid, const char *message) {
  if (!valid)
    throw std::runtime_error(message);
}
void reject(const json &records) {
  try {
    ducklab::resource_summary(records);
  } catch (const std::exception &) {
    return;
  }
  throw std::runtime_error("malformed resource evidence accepted");
}
json sample(std::uint64_t ns, std::uint64_t cpu,
            const std::string &generation = "1") {
  return {{"role", "primary"},
          {"sample",
           {{"monotonic_ns", ns},
            {"process_started_ticks", generation},
            {"cpu.stat", "usage_usec " + std::to_string(cpu) + "\nuser_usec " +
                             std::to_string(cpu) + "\nsystem_usec 0\n"},
            {"memory.current", "10\n"},
            {"memory.peak", "20\n"},
            {"io.stat", ""},
            {"storage",
             {{"disk", {{"logical_bytes", 100}, {"allocated_bytes", 50}}}}}}}};
}
} // namespace
int main() {
  try {
    auto first = sample(1000000000, 1000000),
         second = sample(3000000000, 3000000),
         third = sample(5000000000, 5000000);
    first["sample"]["io.stat"] = "8:0 rbytes=100 wbytes=100 rios=4\n";
    second["sample"]["io.stat"] = "8:0 rbytes=50 wbytes=180 rios=8 wios=9\n";
    third["sample"]["io.stat"] = "8:0 rbytes=70 rios=9 wios=10\n";
    second["sample"]["memory.current"] = "30\n";
    third["sample"]["memory.current"] = "50\n";
    third["sample"]["storage"]["disk"] = {{"logical_bytes", 101},
                                          {"allocated_bytes", 100}};
    const auto unavailable =
        json{{"role", "primary"}, {"sample", {{"unavailable", false}}}};
    const auto result = ducklab::resource_summary(json::array(
        {first, second, unavailable, third, json{{"role", "ignored"}}}));
    const auto &role = result.at("primary"),
               &io = role.at("block_io_by_device_counter");
    require(role.at("samples") == 4 && role.at("unavailable_samples") == 1,
            "Unavailable key semantics changed");
    require(role.at("observed_cpu_core_seconds") == 4.0 &&
                role.at("observed_cpu_percent_one_core_100") == 100.0,
            "CPU interval arithmetic changed");
    require(io.at("8:0:rbytes") == json{{"observed_delta", 20},
                                        {"observed_seconds", 2.0},
                                        {"per_second", 10.0}},
            "Reset counter was bridged");
    require(io.at("8:0:wbytes") == json{{"observed_delta", 80},
                                        {"observed_seconds", 2.0},
                                        {"per_second", 40.0}},
            "Missing counter gained denominator");
    require(io.at("8:0:wios") == json{{"observed_delta", 1},
                                      {"observed_seconds", 4.0},
                                      {"per_second", 0.25}},
            "New field default changed");
    require(io.at("8:0:rios").at("observed_delta") == 5 &&
                io.at("8:0:rios").at("observed_seconds") == 4.0,
            "Independent counters lost intervals");
    require(role.at("memory_mean_bytes").is_number_float() &&
                role.at("memory_mean_bytes") == 30.0 &&
                role.at("storage_peak_logical_bytes") == 101 &&
                role.at("storage_peak_allocated_bytes") == 100,
            "Gauge statistics changed");
    require(result.at("standby").at("samples") == 0 &&
                result.at("controller").at("memory_mean_bytes").is_null(),
            "Empty roles missing");
    auto bare_first = sample(1000000000, 0, "same"),
         bare_last = sample(3000000000, 0, "same");
    bare_first["sample"]["io.stat"] = "8:0\n";
    bare_last["sample"]["io.stat"] = "8:0\n";
    require(ducklab::resource_summary(json::array({bare_first, bare_last}))
                    .at("primary")
                    .at("block_io_by_device_counter")
                    .at("8:0:rbytes")
                    .at("observed_delta") == 0,
            "Bare device lost legacy zero counters");
    bare_first["sample"]["process_started_ticks"] = 1.0;
    reject(json::array({bare_first}));
    auto reset = sample(7000000000, 1000000, "2"),
         same_time = sample(7000000000, 2000000, "2");
    const auto gaps = ducklab::resource_summary(
                          json::array({first, second, reset, same_time}))
                          .at("primary");
    require(gaps.at("counter_resets_excluded") == 1 &&
                gaps.at("observed_cpu_core_seconds") == 2.0,
            "Reset/nonpositive interval semantics changed");
    auto changed_type = second;
    changed_type["sample"]["process_started_ticks"] = 1;
    require(ducklab::resource_summary(json::array({first, changed_type}))
                    .at("primary")
                    .at("counter_resets_excluded") == 1,
            "Generation type was coerced");
    auto signed_user = second;
    signed_user["sample"]["cpu.stat"] =
        "usage_usec 3000000\nuser_usec 0\nsystem_usec 0\n";
    require(ducklab::resource_summary(json::array({first, signed_user}))
                    .at("primary")
                    .at("observed_user_cpu_core_seconds") == -1.0,
            "Legacy signed user delta changed");
    first["sample"]["memory.current"] = "18446744073709551615\n";
    second["sample"]["memory.current"] = "18446744073709551613\n";
    require(ducklab::resource_summary(json::array({first, second}))
                .at("primary")
                .at("memory_mean_bytes")
                .is_number_float(),
            "Memory mean stopped being a float");
    first["sample"]["cpu.stat"] = "usage_usec -1\nuser_usec 0\nsystem_usec 0\n";
    reject(json::array({first}));
    reject(json::object());
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
