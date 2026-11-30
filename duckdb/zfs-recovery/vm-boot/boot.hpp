#pragma once
#include "history.hpp"
#include <chrono>
namespace ducklab::boot {
struct Configuration {
  std::string node;
  int disk_gib = 16;
  fs::path state = "/state";
  fs::path public_key = "/keys/id_ed25519.pub";
  fs::path base = "/opt/base.qcow2";
  fs::path firmware = "/usr/share/qemu-efi-aarch64/QEMU_EFI.fd";
};
int disk_size(const std::string &value);
void validate(const Configuration &config);
std::vector<std::vector<std::string>>
disk_commands(const Configuration &config);
std::vector<std::string> qemu_arguments(const Configuration &config);
json cloud_config(const Configuration &config, const std::string &key);
json metadata(const Configuration &config);
// Read-only inventory. Refuse partial, linked, foreign-owned or changed
// layouts.
json inventory(const Configuration &config);
void verify_image(const Configuration &config, const std::string &name,
                  const json &information);
class Ownership {
  int descriptor_ = -1;

public:
  explicit Ownership(const fs::path &state);
  ~Ownership();
  Ownership(const Ownership &) = delete;
  Ownership &operator=(const Ownership &) = delete;
};
int run(const Configuration &config);
} // namespace ducklab::boot
