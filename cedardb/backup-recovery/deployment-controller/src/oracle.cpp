#include "cedar.hpp"
#include <array>
#include <charconv>
#include <cmath>
#include <csv.hpp>
#include <fstream>
#include <iomanip>
#include <sstream>
#include <sys/stat.h>
#include <time.h>
#include <zlib.h>
namespace cedar {
void csv_rows(const fs::path &path, const std::vector<std::string> &header,
              const CsvCallback &callback) {
  regular_file(path);
  csv::CSVFormat format;
  format.delimiter(',').quote('"').header_row(0).variable_columns(
      csv::VariableColumnPolicy::THROW);
  // The library's stream API retains stale field offsets across 10 MB chunks
  // in this pinned release. Its supported filename API resets those offsets
  // and reads bounded, row-aligned memory-map windows instead.
  auto filename = path.string();
  csv::CSVReader reader(filename, format);
  require(reader.get_col_names() == header,
          "Wrong CSV schema: " + path.string());
  uint64_t record = 0;
  try {
    for (auto &row : reader) {
      ++record;
      require(row.size() == header.size(), "CSV field count differs");
      std::vector<std::string> fields;
      fields.reserve(row.size());
      for (std::size_t i = 0; i < row.size(); ++i)
        fields.push_back(row[i].get<std::string>());
      callback(fields);
    }
  } catch (const std::exception &error) {
    throw std::runtime_error("CSV " + path.string() + " data record " +
                             std::to_string(record) + ": " + error.what());
  }
}
std::string body(int64_t id) {
  require(id >= 0, "Negative identity");
  std::ostringstream prefix;
  prefix << "customer-" << std::setw(5) << std::setfill('0') << id % 10000
         << '|';
  std::string payload;
  for (int i = 0; i < 13; ++i)
    payload += prefix.str();
  return payload.substr(0, 192) + sha256("order:" + std::to_string(id));
}
static double cpu_seconds() {
  timespec value{};
  require(clock_gettime(CLOCK_THREAD_CPUTIME_ID, &value) == 0,
          "Cannot measure compression CPU");
  return double(value.tv_sec) + double(value.tv_nsec) / 1e9;
}
Json compression(const fs::path &path, bool exclude_read_time) {
  regular_file(path);
  std::ifstream in(path, std::ios::binary);
  require(bool(in), "Cannot open compression source");
  z_stream stream{};
  require(deflateInit2(&stream, 1, Z_DEFLATED, 31, 8, Z_DEFAULT_STRATEGY) ==
              Z_OK,
          "Cannot initialize native zlib");
  struct End {
    z_stream &s;
    ~End() { deflateEnd(&s); }
  } end{stream};
  std::array<unsigned char, 1024 * 1024> input{}, output{};
  uint64_t compressed = 0;
  double wall = 0, cpu = 0;
  auto entire_start = std::chrono::steady_clock::now();
  auto entire_cpu = cpu_seconds();
  auto compress = [&](int mode) {
    auto start = std::chrono::steady_clock::now();
    auto before = cpu_seconds();
    int code;
    do {
      stream.next_out = output.data();
      stream.avail_out = output.size();
      code = deflate(&stream, mode);
      require(code == Z_OK || code == Z_STREAM_END,
              "Native compression failed");
      compressed += output.size() - stream.avail_out;
    } while (stream.avail_out == 0 ||
             (mode == Z_FINISH && code != Z_STREAM_END));
    wall +=
        std::chrono::duration<double>(std::chrono::steady_clock::now() - start)
            .count();
    cpu += cpu_seconds() - before;
  };
  while (in.read(reinterpret_cast<char *>(input.data()), input.size()) ||
         in.gcount()) {
    stream.next_in = input.data();
    stream.avail_in = unsigned(in.gcount());
    compress(Z_NO_FLUSH);
  }
  require(!in.bad(), "Compression source read failed");
  stream.avail_in = 0;
  compress(Z_FINISH);
  if (!exclude_read_time) {
    wall = std::chrono::duration<double>(std::chrono::steady_clock::now() -
                                         entire_start)
               .count();
    cpu = cpu_seconds() - entire_cpu;
  }
  struct stat st{};
  require(::stat(path.c_str(), &st) == 0, "Cannot stat CSV allocation");
  return {{"csv_sha256", file_hash(path)},
          {"compression_library",
           {{"name", "zlib"},
            {"runtime_version", zlibVersion()},
            {"compiled_version", ZLIB_VERSION},
            {"cpu_clock", "CLOCK_THREAD_CPUTIME_ID"},
            {"level", 1},
            {"container", "gzip"}}},
          {"csv_bytes", st.st_size},
          {"host_allocated_csv_bytes", st.st_blocks * 512},
          {"gzip1_bytes", compressed},
          {"gzip1_ratio", double(st.st_size) / double(compressed)},
          {"compression_wall_seconds", wall},
          {"compression_cpu_seconds", cpu},
          {"compression_cpu_scope",
           "Calling-thread CPU only; the concurrent resource sampler and other "
           "controller threads are excluded."},
          {"compression_scope",
           exclude_read_time
               ? "Off-path gzip level 1 calls only, excluding file "
                 "reads/hash/fsync/body verification. Not native engine "
                 "compression; native automatic codec CPU is not isolated from "
                 "whole-container cost."
               : "Off-path gzip level 1 including file reads, excluding "
                 "hash/body validation; not native engine compression."}};
}
static int64_t integer(const std::string &text) {
  int64_t value;
  auto [end, error] =
      std::from_chars(text.data(), text.data() + text.size(), value);
  require(error == std::errc{} && end == text.data() + text.size(),
          "Invalid integer CSV value");
  return value;
}
Json verify_export(const fs::path &path, int64_t rows, const Ids &attempted,
                   const Ids &ack, const Ids *required_value) {
  const Ids &required = required_value ? *required_value : ack;
  Ids seen;
  int64_t next_seed = 0, previous = -1;
  csv_rows(path, {"id", "customer", "amount", "payload"},
           [&](const auto &fields) {
             auto id = integer(fields[0]);
             require(id > previous && integer(fields[1]) == id % 10000 &&
                         integer(fields[2]) == (id % 100000) * 17 % 100000 &&
                         fields[3] == body(id),
                     "Wrong exported body/order at " + std::to_string(id));
             previous = id;
             if (id < rows) {
               require(id == next_seed, "Missing baseline row");
               ++next_seed;
             } else {
               require(attempted.contains(id), "Unwitnessed live row");
               seen.insert(id);
             }
           });
  require(next_seed == rows && std::includes(seen.begin(), seen.end(),
                                             required.begin(), required.end()),
          "Missing baseline or acknowledged rows");
  std::size_t excluded = 0, unacknowledged = 0;
  for (auto id : ack)
    excluded += !seen.contains(id);
  for (auto id : seen)
    unacknowledged += !ack.contains(id);
  Json value = compression(path);
  value.update({{"seed_rows", rows},
                {"live_rows", seen.size()},
                {"observed_live_ids", seen},
                {"required_acks", required.size()},
                {"missing_required_acks", 0},
                {"all_historical_acks", ack.size()},
                {"snapshot_excluded_acks", excluded},
                {"unacknowledged_intents_present", unacknowledged}});
  return value;
}
Json check_read_history(const Json &writes, const Json &reads,
                        int64_t seed_rows) {
  std::vector<std::pair<int64_t, int64_t>> acks;
  for (const auto &event : writes) {
    require(event.at("kind") != "mismatch",
            "Historical writer observed incorrect data");
    if (event.at("kind") == "ok")
      acks.emplace_back(event.at("ended_ns"), event.at("id"));
  }
  std::sort(acks.begin(), acks.end());
  int64_t highest = seed_rows - 1;
  for (auto &ack : acks) {
    highest = std::max(highest, ack.second);
    ack.second = highest;
  }
  unsigned checked = 0;
  for (const auto &event : reads) {
    require(event.at("kind") != "mismatch",
            "Historical reader observed incorrect data");
    if (event.at("kind") == "ok") {
      auto time = event.at("started_ns").get<int64_t>();
      auto end = std::upper_bound(acks.begin(), acks.end(),
                                  std::pair{time, INT64_MAX});
      auto minimum =
          end == acks.begin() ? seed_rows - 1 : std::prev(end)->second;
      require(event.at("id").get<int64_t>() >= minimum,
              "Successful read preceded an acknowledged key");
      ++checked;
    }
  }
  return {{"successful_reads_checked", checked},
          {"stale_successes", 0},
          {"scope",
           "Offline lower-bound check: latest ID must cover ACKs completed "
           "before read invocation. Actors share the Docker VM wall clock. "
           "This is not a general linearizability or SQL anomaly checker."}};
}
Json phase_summary(const Json &events, int64_t start, int64_t end) {
  require(end > start, "Nonpositive phase");
  Json result = Json::object();
  for (const auto &kind : {"ok", "fail", "ambiguous", "mismatch"}) {
    std::vector<double> values;
    for (const auto &event : events)
      if (event.at("kind") == kind &&
          event.at("started_ns").get<int64_t>() >= start &&
          event.at("started_ns").get<int64_t>() < end)
        values.push_back(event.at("elapsed_ns").get<double>() / 1e6);
    result[kind] = {
        {"count", values.size()},
        {"rate", double(values.size()) / (double(end - start) / 1e9)},
        {"p50_ms", values.empty() ? Json() : Json(median(values))},
        {"p99_ms", values.empty() ? Json() : Json(percentile(values, .99))}};
  }
  return result;
}
} // namespace cedar
