#include "report.hpp"
#include <fstream>
#include <iostream>
#include <stdexcept>
#include <unistd.h>
using nlohmann::json;
namespace fs = std::filesystem;
void expect(bool valid) {
  if (!valid)
    throw std::runtime_error("control failed");
}
json guest(const std::string &boot = "old", int n = 10) {
  return {{"boot_id", boot},
          {"diskstats",
           "252 0 vda " + std::to_string(n) + " 0 " + std::to_string(n * 2) +
               " 0 " + std::to_string(n * 3) + " 0 " + std::to_string(n * 4) +
               " 0 0 " + std::to_string(n * 5) +
               " 0\n252 1 vda1 999 0 999 0 999 0 999 0 0 999 0\n253 0 dm-0 999 "
               "0 999 0 999 0 999 0 0 999 0\n"}};
}
json window(const json &value) { return {{"guests", {{"0", value}}}}; }
int main() {
  try {
    const auto initial = window(guest()), final = window(guest("old", 20));
    const auto result = backup::guest_io(initial, final);
    expect(result["0"]["whole_device_deltas"].size() == 1);
    expect(result["0"]["whole_device_deltas"]["vda"] ==
           json{{"read_ios", 10},
                {"write_ios", 30},
                {"read_bytes", 20 * 512},
                {"write_bytes", 40 * 512},
                {"device_io_ms", 50}});
    expect(backup::guest_io(
               initial,
               window(guest("new", 20)))["0"]["whole_device_deltas"]["vda"]
               .is_null());
    expect(
        backup::guest_io(
            initial, window(guest("old", 1)))["0"]["whole_device_deltas"]["vda"]
            .is_null());
    auto pattern =
        (fs::temp_directory_path() / "cephfs-report-XXXXXX").string();
    const auto name = mkdtemp(pattern.data());
    expect(name != nullptr);
    const fs::path root = fs::canonical(name);
    struct Cleanup {
      fs::path path;
      ~Cleanup() {
        std::error_code e;
        fs::remove_all(path, e);
      }
    } cleanup{root};
    fs::create_directories(root / "results/backup-create-100000000000");
    fs::create_directories(root / "results/backup-restore-200000000000");
    {
      std::ofstream file(root / "results/manifest.json");
      file << "{}";
    }
    auto write = [&](const std::string &name, const std::string &command) {
      std::ofstream file(root / "results" / name);
      file << json{{"command", json::array({command})}}.dump() << '\n';
    };
    write("resources-99000000000.jsonl", "backup");
    write("resources-199000000000.jsonl", "restore");
    backup::Inputs inputs{root, root / "results/manifest.json",
                          root / "results/backup-create-100000000000",
                          root / "results/backup-restore-200000000000"};
    expect(backup::observations(inputs).size() == 2);
    write("resources-98000000000.jsonl", "backup");
    bool rejected = false;
    try {
      backup::observations(inputs);
    } catch (const std::exception &) {
      rejected = true;
    }
    expect(rejected);
    fs::remove(root / "results/resources-98000000000.jsonl");
    fs::rename(root / "results/resources-99000000000.jsonl",
               root / "outside.jsonl");
    fs::create_symlink(root / "outside.jsonl",
                       root / "results/resources-99000000000.jsonl");
    rejected = false;
    try {
      backup::observations(inputs);
    } catch (const std::exception &) {
      rejected = true;
    }
    expect(rejected);
    std::cout << "backup report controls passed\n";
    return 0;
  } catch (const std::exception &e) {
    std::cerr << e.what() << '\n';
    return 1;
  }
}
