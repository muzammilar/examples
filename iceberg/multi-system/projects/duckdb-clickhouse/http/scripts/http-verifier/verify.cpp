#include "verify.hpp"

#include <algorithm>
#include <array>
#include <cerrno>
#include <dirent.h>
#include <fcntl.h>
#include <map>
#include <memory>
#include <nlohmann/json.hpp>
#include <set>
#include <stdexcept>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <system_error>
#include <unistd.h>
#include <vector>

namespace http_witness {
namespace {
namespace fs = std::filesystem;
using nlohmann::json;

constexpr auto batch_rows = 100'000;
constexpr auto customers = 10'000;
constexpr auto amount_per_customer_cycle = customers * (customers + 1) / 2;
constexpr auto max_receipt_bytes = 1 << 20;

struct ReceiptNames {
  std::set<std::string> responses;
  std::set<std::string> acknowledgments;
};

class File {
public:
  File(int fd, const std::string &name) : fd_(fd) {
    if (fd_ < 0)
      throw std::system_error(errno, std::generic_category(), name);
  }
  ~File() { ::close(fd_); }
  File(const File &) = delete;
  File &operator=(const File &) = delete;

  json read(const std::string &name) const {
    struct stat status{};
    if (::fstat(fd_, &status) != 0)
      throw std::system_error(errno, std::generic_category(), name);
    if (!S_ISREG(status.st_mode) || status.st_size > max_receipt_bytes)
      throw std::runtime_error("HTTP witness must be a small regular file: " +
                               name);
    std::string body;
    std::array<char, 4096> buffer;
    for (;;) {
      const auto size = ::read(fd_, buffer.data(), buffer.size());
      if (size == 0)
        return json::parse(body);
      if (size < 0) {
        if (errno == EINTR)
          continue;
        throw std::system_error(errno, std::generic_category(), name);
      }
      if (body.size() + size > max_receipt_bytes)
        throw std::runtime_error("HTTP witness exceeded its size bound: " +
                                 name);
      body.append(buffer.data(), static_cast<std::size_t>(size));
    }
  }

  File open(const std::string &name) const {
    return File(::openat(fd_, name.c_str(),
                         O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK),
                name);
  }

  ReceiptNames receipt_names() const {
    const int listing = ::fcntl(fd_, F_DUPFD_CLOEXEC, 0);
    if (listing < 0)
      throw std::system_error(errno, std::generic_category(),
                              "Duplicate HTTP evidence directory");
    DIR *stream = ::fdopendir(listing);
    if (stream == nullptr) {
      const int error = errno;
      ::close(listing);
      throw std::system_error(error, std::generic_category(),
                              "Open HTTP evidence directory listing");
    }
    const auto close_directory = [](DIR *value) { ::closedir(value); };
    const std::unique_ptr<DIR, decltype(close_directory)> directory(
        stream, close_directory);
    ReceiptNames names;
    for (;;) {
      errno = 0;
      const auto *entry = ::readdir(directory.get());
      if (entry == nullptr) {
        if (errno != 0)
          throw std::system_error(errno, std::generic_category(),
                                  "Read HTTP evidence directory listing");
        return names;
      }
      const std::string_view name(entry->d_name);
      if (name.ends_with("-response.json"))
        names.responses.emplace(name);
      if (name.starts_with("ack-") && name.ends_with(".json"))
        names.acknowledgments.emplace(name);
    }
  }

  void sync(const std::string &name) const {
    if (::fsync(fd_) != 0)
      throw std::system_error(errno, std::generic_category(), name);
  }

private:
  int fd_;
};

json single(const json &value, const std::string &name) {
  if (!value.is_array() || value.size() != 1)
    throw std::runtime_error("Expected one HTTP witness row: " + name);
  return value.front();
}

bool exact_counters(const json &actual, const json &expected) {
  return actual == expected &&
         std::ranges::all_of(actual, [](const json &value) {
           return value.is_number_integer();
         });
}

} // namespace

json verify(const fs::path &root, std::int64_t rows) {
  if (rows < batch_rows || rows > 10'000'000 || rows % batch_rows != 0)
    throw std::runtime_error(
        "HTTP verifier requires whole 100,000-row batches");
  if (fs::canonical(root) != fs::absolute(root).lexically_normal())
    throw std::runtime_error("Linked HTTP evidence directory");
  const File directory(
      ::open(root.c_str(), O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW),
      root.string());
  const auto load = [&directory](const std::string &name) {
    return directory.open(name).read(name);
  };

  const auto invocation = load("invocation.json");
  const auto mode = invocation.at("mode");
  const bool full = mode == "connector-http";
  if (!full && mode != "connector-http-hot")
    throw std::runtime_error("Unexpected HTTP verification mode");
  if (!invocation.at("rows").is_number_integer() ||
      invocation.at("rows") != rows)
    throw std::runtime_error("HTTP witness row count differs from invocation");
  if (!invocation.at("customers").is_number_integer() ||
      invocation.at("customers") != customers ||
      !invocation.at("batch_rows").is_number_integer() ||
      invocation.at("batch_rows") != batch_rows)
    throw std::runtime_error("Unexpected HTTP invocation workload settings");

  const auto loaded = load("loaded-extensions.json");
  if (!loaded.is_array())
    throw std::runtime_error("Expected HTTP extension witness array");
  std::map<std::string, std::string> extensions;
  for (const auto &extension : loaded) {
    if (extension.at("loaded") != true)
      throw std::runtime_error("Expected a loaded HTTP extension witness");
    if (!extensions
             .emplace(extension.at("extension_name").get<std::string>(),
                      extension.at("extension_version").get<std::string>())
             .second)
      throw std::runtime_error("Duplicate HTTP extension witness");
  }
  if (!extensions.contains("http_client") ||
      extensions.at("http_client") != "9bf6584a9d" ||
      !extensions.contains("httpfs") ||
      extensions.at("httpfs") != "f71cfdb4bf" ||
      extensions.contains("clickhouse_scanner"))
    throw std::runtime_error(
        "HTTP extension versions or forbidden scanner differ");

  std::set<std::string> expected_responses{"create-response.json"};
  std::set<std::string> expected_acknowledgments;
  for (std::int64_t first = 0; first < rows; first += batch_rows) {
    expected_responses.insert("insert-" + std::to_string(first) +
                              "-response.json");
    expected_acknowledgments.insert("ack-" + std::to_string(first) + ".json");
  }
  if (full)
    expected_responses.insert({"catalog-response.json", "publish-response.json",
                               "create-restored-response.json",
                               "restore-response.json"});
  const auto names = directory.receipt_names();
  if (names.responses != expected_responses)
    throw std::runtime_error("HTTP response witness is incomplete");
  if (names.acknowledgments != expected_acknowledgments)
    throw std::runtime_error("HTTP acknowledged interval inventory differs");
  for (const auto &name : names.responses) {
    const auto receipt = single(load(name), name).at("value");
    if (!receipt.at("status").is_number_integer() ||
        receipt.at("status") != 200 || receipt.at("body") != "")
      throw std::runtime_error("HTTP mutation was not acknowledged cleanly: " +
                               name);
  }

  const std::vector<std::string> stages =
      full ? std::vector<std::string>{"hot", "cold", "restored"}
           : std::vector<std::string>{"hot"};
  const json expected{
      {"rows", rows},
      {"unique_ids", rows},
      {"first_id", 0},
      {"last_id", rows - 1},
      {"amount_total_cents", rows / customers * amount_per_customer_cycle},
      {"invalid_bodies", 0}};
  for (const auto &stage : stages) {
    const auto name = stage + "-rows.json";
    if (!exact_counters(single(load(name), name), expected))
      throw std::runtime_error("Complete deterministic body oracle failed: " +
                               name);
  }
  for (std::int64_t first = 0; first < rows; first += batch_rows) {
    const auto name = "ack-" + std::to_string(first) + ".json";
    const auto ack = directory.open(name);
    if (!exact_counters(single(ack.read(name), name),
                        {{"first_id", first}, {"end_id", first + batch_rows}}))
      throw std::runtime_error("HTTP acknowledged interval differs: " + name);
    ack.sync(name);
  }
  directory.sync(root.string());
  return {{"rows_per_stage", rows},
          {"stages_verified", stages},
          {"hot_cold_restored_bodies_correct", full},
          {"application_path", "DuckDB http_client POST and core httpfs "
                               "JSONEachRow reads; no clickhouse_scanner"},
          {"production_qualified", false}};
}

} // namespace http_witness
