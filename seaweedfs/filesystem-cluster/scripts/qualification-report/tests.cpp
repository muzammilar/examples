#include "report.hpp"
#include <fstream>
#include <iostream>
#include <stdexcept>
#include <unistd.h>
namespace fs = std::filesystem;
void expect(bool valid) {
  if (!valid)
    throw std::runtime_error("control failed");
}
int main() {
  try {
    auto pattern =
        (fs::temp_directory_path() / "seaweed-qualification-XXXXXX").string();
    const auto name = mkdtemp(pattern.data());
    expect(name != nullptr);
    const auto root = fs::canonical(name);
    struct Cleanup {
      fs::path path;
      ~Cleanup() {
        std::error_code e;
        fs::remove_all(path, e);
      }
    } cleanup{root};
    const auto file = root / "writer.log";
    {
      std::ofstream out(file);
      out << "non-JSON native diagnostic\n"
          << R"({"event":"ack","utc_ms":10,"duration_ms":2})" << '\n'
          << R"({"event":"ambiguous"})" << '\n'
          << R"({"event":"ack","utc_ms":20,"utc_end_ms":21,"duration_ms":7})"
          << '\n'
          << R"({"event":"read_cycle_fail"})" << '\n'
          << R"({"event":"resources","rss":10})" << '\n'
          << R"({"event":"resources","rss":20})" << '\n'
          << R"({"event":"ack","utc_ms":30,"duration_ms":99})";
    }
    const auto summary = qualification::operation_summary(file, "ack");
    expect(summary["successes"] == 2 && summary["ambiguous"] == 1 &&
           summary["read_rpc_errors"] == 1);
    expect(summary["max_success_operation_ms"] == 7 &&
           summary["max_success_completion_gap_ms"] == 11 &&
           summary["application_resources"]["rss"] == 10);
    {
      std::ofstream out(file);
      out << "native progress\r"
          << R"({"event":"ack","utc_ms":10,"duration_ms":2})" << "\r\n"
          << R"({"event":"ack","utc_ms":20,"duration_ms":3})" << '\n';
    }
    expect(qualification::operation_summary(file, "ack")["successes"] == 2);
    {
      std::ofstream out(file);
      out << "unstructured line\n";
    }
    const auto empty = qualification::operation_summary(file, "ack");
    expect(empty["successes"] == 0 &&
           empty["max_success_operation_ms"].is_null());
    {
      std::ofstream out(file);
      out << "{invalid}\n";
    }
    bool rejected = false;
    try {
      qualification::operation_summary(file, "ack");
    } catch (const std::exception &) {
      rejected = true;
    }
    expect(rejected);
    std::cout << "qualification controls passed\n";
    return 0;
  } catch (const std::exception &e) {
    std::cerr << e.what() << '\n';
    return 1;
  }
}
