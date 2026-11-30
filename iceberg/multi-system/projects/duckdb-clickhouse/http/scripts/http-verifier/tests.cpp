#include "verify.hpp"

#include <cstdlib>
#include <fstream>
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <string>
#include <string_view>
#include <unistd.h>

namespace {
namespace fs = std::filesystem;

constexpr auto good_rows =
    "[{\"rows\":100000,\"unique_ids\":100000,\"first_id\":0,"
    "\"last_id\":99999,\"amount_total_cents\":500050000,"
    "\"invalid_bodies\":0}]";
constexpr auto extensions = R"([
  {"extension_name":"http_client","extension_version":"9bf6584a9d","loaded":true},
  {"extension_name":"httpfs","extension_version":"f71cfdb4bf","loaded":true}
])";
constexpr auto invocation =
    R"({"mode":"connector-http-hot","rows":100000,"customers":10000,"batch_rows":100000})";

void write(const fs::path &path, std::string_view body) {
  std::ofstream output(path, std::ios::binary);
  output << body;
  output.close();
  if (!output)
    throw std::runtime_error("Could not write test receipt");
}

struct Fixture {
  fs::path directory;

  Fixture() {
    auto pattern =
        (fs::canonical(fs::temp_directory_path()) / "verify-duckdb-http-XXXXXX")
            .string();
    const auto created = ::mkdtemp(pattern.data());
    if (!created)
      throw std::runtime_error("Could not create test directory");
    directory = created;
    write(directory / "invocation.json", invocation);
    write(directory / "loaded-extensions.json", extensions);
    for (const auto *file : {"create-response.json", "insert-0-response.json"})
      write(directory / file, R"([{"value":{"status":200,"body":""}}])");
    write(directory / "hot-rows.json", good_rows);
    write(directory / "ack-0.json", R"([{"first_id":0,"end_id":100000}])");
  }

  ~Fixture() {
    std::error_code ignored;
    fs::remove_all(directory, ignored);
  }
};

void rejected(const Fixture &fixture, std::string_view reason,
              std::int64_t rows = 100'000) {
  try {
    http_witness::verify(fixture.directory, rows);
  } catch (const std::exception &error) {
    if (std::string_view(error.what()).find(reason) == std::string_view::npos)
      throw;
    return;
  }
  throw std::runtime_error("Accepted invalid HTTP evidence: " +
                           std::string(reason));
}

void controls() {
  const Fixture fixture;
  const auto &case_path = fixture.directory;
  const auto report = http_witness::verify(case_path, 100'000);
  if (report.at("stages_verified") != nlohmann::json::array({"hot"}) ||
      report.at("hot_cold_restored_bodies_correct") != false ||
      report.at("production_qualified") != false)
    throw std::runtime_error("Unexpected hot-only verification");
  rejected(fixture, "whole 100,000-row batches", 99'999);

  auto wrong_invocation = nlohmann::json::parse(invocation);
  wrong_invocation["batch_rows"] = 10'000;
  write(case_path / "invocation.json", wrong_invocation.dump());
  rejected(fixture, "HTTP invocation workload settings");
  write(case_path / "invocation.json", invocation);

  const auto response = case_path / "insert-0-response.json";
  write(response, R"([{"value":{"status":403,"body":"denied"}}])");
  rejected(fixture, "HTTP mutation");
  write(response, R"([{"value":{"status":200,"body":"Code: 241"}}])");
  rejected(fixture, "HTTP mutation");
  fs::remove(response);
  rejected(fixture, "HTTP response witness");
  write(response, R"([{"value":{"status":200,"body":""}}])");

  const auto ack = case_path / "ack-0.json";
  fs::remove(ack);
  rejected(fixture, "HTTP acknowledged interval inventory");
  write(ack, R"([{"first_id":1,"end_id":100000}])");
  rejected(fixture, "HTTP acknowledged interval");
  fs::rename(ack, case_path / "alternate-ack.json");
  fs::create_symlink("alternate-ack.json", ack);
  rejected(fixture, "ack-0.json");
  fs::remove(ack);
  write(ack, R"([{"first_id":0,"end_id":100000}])");
  const auto extra_ack = case_path / "ack-100000.json";
  write(extra_ack, R"([{"first_id":100000,"end_id":200000}])");
  rejected(fixture, "HTTP acknowledged interval inventory");
  fs::remove(extra_ack);

  std::string wrong_body = good_rows;
  const std::string_view counter = "\"invalid_bodies\":";
  wrong_body.at(wrong_body.find(counter) + counter.size()) = '1';
  write(case_path / "hot-rows.json", wrong_body);
  rejected(fixture, "deterministic body oracle");
  write(case_path / "hot-rows.json", good_rows);

  auto wrong_versions = nlohmann::json::parse(extensions);
  wrong_versions[0]["extension_version"] = "foreignpin";
  write(case_path / "loaded-extensions.json", wrong_versions.dump());
  rejected(fixture, "HTTP extension versions");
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
