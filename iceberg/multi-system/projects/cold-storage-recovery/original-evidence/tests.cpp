#include "evidence.hpp"
#include <array>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <nlohmann/json.hpp>
#include <openssl/evp.h>
#include <sstream>
#include <stdexcept>
#include <sys/stat.h>
#include <unistd.h>
namespace fs = std::filesystem;
using nlohmann::json;
namespace {
void expect(bool value) {
  if (!value)
    throw std::runtime_error("control failed");
}
void rejected(const auto &operation) {
  try {
    operation();
  } catch (const std::exception &) {
    return;
  }
  throw std::runtime_error("invalid evidence accepted");
}
void write(const fs::path &p, const std::string &value) {
  fs::create_directories(p.parent_path());
  std::ofstream out(p);
  out << value;
  expect(bool(out));
}
std::string digest(const std::string &body) {
  std::array<unsigned char, EVP_MAX_MD_SIZE> bytes{};
  unsigned size = 0;
  expect(EVP_Digest(body.data(), body.size(), bytes.data(), &size, EVP_sha256(),
                    nullptr) == 1);
  std::ostringstream out;
  out << std::hex << std::setfill('0');
  for (unsigned i = 0; i < size; ++i)
    out << std::setw(2) << unsigned(bytes[i]);
  return out.str();
}
} // namespace
int main() {
  try {
    auto pattern =
        (fs::temp_directory_path() / "compound-original-XXXXXX").string();
    const auto temporary = mkdtemp(pattern.data());
    expect(temporary);
    struct Cleanup {
      fs::path root;
      ~Cleanup() {
        std::error_code e;
        fs::remove_all(root, e);
      }
    } cleanup{temporary};
    const fs::path root = fs::canonical(cleanup.root);
    write(root / "body.txt", "known failed state");
    write(root / "compound-archives/attempt/invocation.json", "{}");
    const auto manifest =
        json{{"run_id", "2b463a19-1a8c-43bf-b84d-5a0fa03f5836"},
             {"files",
              {{"body.txt",
                {{"sha256", digest("known failed state")}, {"bytes", 18}}}}}};
    write(root / "seal.json", manifest.dump());
    const auto files = compound::inventory(root);
    expect(files.size() == 2 &&
           !files.contains("compound-archives/attempt/invocation.json"));
    compound::seal(root, "seal.json", files.at("seal.json").get<std::string>(),
                   1, files, false);
    rejected(
        [&] { compound::seal(root, "seal.json", "wrong", 1, files, false); });
    rejected([&] {
      compound::seal(root, "seal.json",
                     files.at("seal.json").get<std::string>(), 2, files, false);
    });
    auto changed = files;
    changed["body.txt"] = "wrong";
    rejected([&] {
      compound::seal(root, "seal.json",
                     files.at("seal.json").get<std::string>(), 1, changed,
                     false);
    });
    auto escaped = manifest;
    escaped["files"] = {
        {"../foreign", {{"sha256", "irrelevant"}, {"bytes", 1}}}};
    write(root / "seal.json", escaped.dump());
    const auto escaped_files = compound::inventory(root);
    rejected([&] {
      compound::seal(root, "seal.json",
                     escaped_files.at("seal.json").get<std::string>(), 1,
                     escaped_files, false);
    });
    fs::create_symlink(root / "body.txt", root / "linked");
    rejected([&] { compound::inventory(root); });
    fs::remove(root / "linked");
    expect(::mkfifo((root / "special").c_str(), 0600) == 0);
    rejected([&] { compound::inventory(root); });
    fs::remove(root / "special");
    fs::create_directories(root / "processes");
    fs::create_directories(root / "maintenance");
    rejected([&] { compound::clients(root, {}, compound::inventory(root)); });
    const std::array<std::pair<std::string, std::string>, 17> registry{
        {{"processes", "08049c398d1e40e9999d4f29e87fa8f1"},
         {"processes", "114875c68ea94550ae471b9aa408e9e2"},
         {"processes", "478cfc26cec4493d9f0286f4e45d25fe"},
         {"processes", "56a989f427474facb52695a7900f4fe8"},
         {"processes", "665742ad50614943a2c2e98cc78687bb"},
         {"processes", "7c7eaa7ac98e49d1b3f0e841261dd84f"},
         {"processes", "ad8179b97a2041c8bcd32c431ddfbe84"},
         {"processes", "beae6b2db4cd4d659dbfec770a638842"},
         {"processes", "c4f71641ea3c473e8e77554c3eb3516b"},
         {"processes", "c7128de2a20a4f869a3720e60ddeff9f"},
         {"processes", "d4553497d4b94d2f9f309aae251dbf9e"},
         {"processes", "e79de86d147d4205a8d0161882b45072"},
         {"processes", "fc746702b07d4cf48ac39767b0a03150"},
         {"maintenance", "15211c7f17b14154a736edcc5192de9a"},
         {"maintenance", "3d03916f185448488f0a4963897cc52e"},
         {"maintenance", "46c7a012f11c409eb6b4f8dd601a4320"},
         {"maintenance", "e48ac9b3da614031b512124f19040890"}}};
    std::set<std::string> originals;
    unsigned counter = 0;
    for (const auto &[parent, name] : registry) {
      const auto directory = root / parent / name;
      originals.insert(parent + "/" + name);
      const json state{{"ExitCode", 0},
                       {"Running", false},
                       {"Pid", 0},
                       {"StartedAt", "2026-11-22"},
                       {"FinishedAt", "2026-11-23"}};
      auto id = std::string(63, '0') + "0123456789abcdef"[counter % 16];
      if (counter == 16)
        id[0] = '1';
      const json record{{"id", id},
                        {"image_id", "sha256:" + std::string(64, 'a')},
                        {"restart_count", 0},
                        {"state", state}};
      write(directory / "launch.json",
            json{{"run_id", "2b463a19-1a8c-43bf-b84d-5a0fa03f5836"},
                 {"invocation", name}}
                .dump());
      write(directory / "started.json", record.dump());
      write(directory / "ended.json", record.dump());
      ++counter;
    }
    expect(
        compound::clients(root, originals, compound::inventory(root)).size() ==
        17);
    const auto first =
        root / registry[0].first / registry[0].second / "ended.json";
    auto stopped = json::parse(std::ifstream(first));
    const auto frozen_files = compound::inventory(root);
    auto changed_bytes = stopped;
    changed_bytes["state"]["Pid"] = 1;
    write(first, changed_bytes.dump());
    rejected([&] { compound::clients(root, originals, frozen_files); });
    write(first, stopped.dump());
    for (const auto key : {"Pid", "ExitCode"}) {
      auto malformed = stopped;
      malformed["state"][key] = 0.0;
      write(first, malformed.dump());
      rejected([&] {
        compound::clients(root, originals, compound::inventory(root));
      });
    }
    auto rounded = stopped;
    rounded["restart_count"] = 9007199254740992.0;
    write(first, rounded.dump());
    rejected(
        [&] { compound::clients(root, originals, compound::inventory(root)); });
    write(first, stopped.dump());
    auto live = stopped;
    live["state"]["Pid"] = 1;
    write(first, live.dump());
    rejected(
        [&] { compound::clients(root, originals, compound::inventory(root)); });
    write(first, stopped.dump());
    fs::create_directory(root / "processes/unregistered");
    rejected(
        [&] { compound::clients(root, originals, compound::inventory(root)); });
    return 0;
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
