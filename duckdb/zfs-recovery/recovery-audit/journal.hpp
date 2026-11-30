#pragma once
#include "history.hpp"
#include <map>
namespace ducklab {
// Publication and append failures propagate; a failed fsync is never an ACK.
void save(const fs::path &path, const json &value);
class Journal {
  int descriptor_ = -1;

public:
  explicit Journal(const fs::path &path);
  ~Journal();
  Journal(const Journal &) = delete;
  Journal &operator=(const Journal &) = delete;
  void emit(const json &value);
  void close();
};
class Acknowledgements {
  fs::path root_;
  std::map<fs::path, std::uintmax_t> offsets_;
  json latest_ = nullptr;

public:
  explicit Acknowledgements(fs::path root) : root_(std::move(root)) {}
  json poll();
};
json summaries(const fs::path &root, std::int64_t now_ns);
} // namespace ducklab
