#include "cedar.hpp"
#include <algorithm>
#include <boost/asio.hpp>
#include <boost/asio/local/stream_protocol.hpp>
#include <boost/beast/core/flat_buffer.hpp>
#include <boost/beast/http.hpp>
#include <boost/multiprecision/cpp_int.hpp>
#include <fstream>
#include <numeric>
#include <sstream>
namespace cedar {
namespace asio = boost::asio;
namespace http = boost::beast::http;
static Json docker_stats(const std::string &endpoint,
                         const std::string &identity) {
  require(identity.find_first_not_of("0123456789abcdef") == std::string::npos,
          "Invalid stats container ID");
  asio::io_context context;
  asio::local::stream_protocol::socket socket(context);
  asio::steady_timer timer(context);
  http::request<http::empty_body> request{
      http::verb::get,
      "/containers/" + identity + "/stats?stream=false&one-shot=true", 11};
  request.set(http::field::host, "localhost");
  boost::beast::flat_buffer buffer;
  http::response_parser<http::string_body> parser;
  parser.body_limit(16 * 1024 * 1024);
  boost::system::error_code failure;
  bool finished = false, timed_out = false;
  auto done = [&](boost::system::error_code ec) {
    failure = ec;
    finished = true;
    timer.cancel();
  };
  timer.expires_after(std::chrono::seconds(3));
  timer.async_wait([&](boost::system::error_code ec) {
    if (!ec && !finished) {
      timed_out = true;
      boost::system::error_code ignored;
      socket.close(ignored);
    }
  });
  socket.async_connect(
      asio::local::stream_protocol::endpoint(endpoint.substr(7)),
      [&](boost::system::error_code ec) {
        if (ec) {
          done(ec);
          return;
        }
        http::async_write(socket, request,
                          [&](boost::system::error_code ec, std::size_t) {
                            if (ec) {
                              done(ec);
                              return;
                            }
                            http::async_read(socket, buffer, parser,
                                             [&](boost::system::error_code ec,
                                                 std::size_t) { done(ec); });
                          });
      });
  context.run();
  require(!timed_out && !failure && finished,
          "Docker stats timeout/error: " + failure.message());
  require(parser.get().result() == http::status::ok, "Docker stats HTTP error");
  return Json::parse(parser.get().body());
}
Json parse_native_io(const std::string &text) {
  Json devices = Json::object();
  std::istringstream lines(text);
  std::string line;
  while (std::getline(lines, line)) {
    std::istringstream fields(line);
    std::string device, pair;
    if (!(fields >> device))
      continue;
    auto colon = device.find(':');
    require(colon != std::string::npos && colon > 0 &&
                colon + 1 < device.size() &&
                device.find_first_not_of("0123456789:") == std::string::npos &&
                device.find(':', colon + 1) == std::string::npos &&
                !devices.contains(device),
            "Invalid/duplicate I/O device");
    Json values = Json::object();
    while (fields >> pair) {
      auto equal = pair.find('=');
      require(equal != std::string::npos &&
                  !values.contains(pair.substr(0, equal)),
              "Invalid/duplicate I/O counter");
      auto value = pair.substr(equal + 1);
      require(!value.empty() &&
                  value.find_first_not_of("0123456789") == std::string::npos,
              "Invalid I/O value");
      values[pair.substr(0, equal)] = std::stoull(value);
    }
    if (values.empty())
      for (const auto &field : {"rbytes", "wbytes", "rios", "wios"})
        values[field] = 0;
    Json selected = Json::object();
    for (const auto &field : {"rbytes", "wbytes", "rios", "wios"}) {
      require(values.contains(field), "Incomplete I/O counters");
      selected[field] = values[field];
    }
    devices[device] = selected;
  }
  return devices;
}
Recorder::Recorder(Lab &lab, fs::path path,
                   std::vector<std::pair<std::string, std::string>> targets)
    : lab_(lab), path_(std::move(path)), targets_(std::move(targets)) {
  directory(path_.parent_path());
  require(!fs::exists(path_), "Resource evidence already exists");
  seal(path_, "");
  thread_ = std::thread([this] { loop(); });
}
Recorder::~Recorder() {
  try {
    close();
  } catch (...) {
  }
}
void Recorder::phase(const std::string &name) {
  std::lock_guard guard(mutex_);
  phase_ = name;
}
void Recorder::target(const std::string &role, const std::string &id) {
  std::lock_guard guard(mutex_);
  targets_.emplace_back(role, id);
}
void Recorder::loop() {
  try {
    std::ofstream out(path_, std::ios::app);
    require(bool(out), "Cannot append resource samples");
    while (true) {
      std::string phase;
      std::vector<std::pair<std::string, std::string>> targets;
      {
        std::lock_guard guard(mutex_);
        if (stopping_)
          break;
        phase = phase_;
        targets = targets_;
      }
      for (const auto &[role, id] : targets) {
        {
          std::lock_guard guard(mutex_);
          if (stopping_)
            break;
        }
        Json record = {{"role", role},
                       {"container", id},
                       {"phase", phase},
                       {"started_ns", now_ns()}};
        try {
          auto before = lab_.inspect(id);
          auto stats = docker_stats(lab_.endpoint, id);
          auto after = lab_.inspect(id);
          require(before.at("State").at("StartedAt") ==
                          after.at("State").at("StartedAt") &&
                      after.at("State").at("Running") == true,
                  "Process epoch changed/stopped during stats capture");
          record["epoch"] = after.at("State").at("StartedAt");
          record["stats"] = stats;
        } catch (const std::exception &error) {
          record["unavailable"] = error.what();
        }
        try {
          auto disk = lab_.sample_disk(role, id);
          if (!disk.is_null())
            record["disk"] = disk;
        } catch (const std::exception &error) {
          record["disk_unavailable"] = error.what();
        }
        record["ended_ns"] = now_ns();
        out << record.dump() << '\n';
        out.flush();
        require(bool(out), "Cannot persist resource sample");
      }
      for (int i = 0; i < 10; ++i) {
        {
          std::lock_guard guard(mutex_);
          if (stopping_)
            return;
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
      }
    }
  } catch (...) {
    error_ = std::current_exception();
  }
}
void Recorder::close() {
  {
    std::lock_guard guard(mutex_);
    stopping_ = true;
  }
  if (thread_.joinable())
    thread_.join();
  if (error_)
    std::rethrow_exception(error_);
}
static double exact_mean(const std::vector<double> &v) {
  boost::multiprecision::cpp_rational sum = 0;
  for (double n : v)
    sum += n;
  return (sum / v.size()).convert_to<double>();
}
static bool same_epoch(const Json &a, const Json &b) {
  // Old histories have no epoch witness: retain their original decrease-only
  // arithmetic.
  return (!a.contains("epoch") && !b.contains("epoch")) ||
         (a.contains("epoch") && b.contains("epoch") &&
          a.at("container") == b.at("container") &&
          a.at("epoch") == b.at("epoch"));
}
Json summarize(const fs::path &path) {
  return summarize_records(journal(path));
}
Json summarize_records(const Json &records,
                       std::map<std::string, double> *cpu_observed_seconds) {
  std::set<std::string> roles;
  for (const auto &r : records)
    roles.insert(r.at("role"));
  Json result = Json::object();
  for (const auto &role : roles) {
    Json samples = Json::array();
    std::vector<double> memory, cpu;
    unsigned unavailable = 0, resets = 0;
    double seconds = 0, cpu_seconds = 0;
    for (const auto &r : records)
      if (r.at("role") == role) {
        unavailable += r.contains("unavailable");
        if (r.contains("stats")) {
          samples.push_back(r);
          auto m = r["stats"].value("memory_stats", Json::object());
          if (m.contains("usage"))
            memory.push_back(m["usage"]);
        }
      }
    for (std::size_t i = 1; i < samples.size(); ++i) {
      auto &a = samples[i - 1];
      auto &b = samples[i];
      auto av = a["stats"]
                    .value("cpu_stats", Json::object())
                    .value("cpu_usage", Json::object());
      auto bv = b["stats"]
                    .value("cpu_stats", Json::object())
                    .value("cpu_usage", Json::object());
      if (!av.contains("total_usage") || !bv.contains("total_usage"))
        continue;
      if (!same_epoch(a, b) || bv["total_usage"] < av["total_usage"]) {
        ++resets;
        continue;
      }
      auto delta = double(bv["total_usage"].get<uint64_t>() -
                          av["total_usage"].get<uint64_t>()) /
                   1e9;
      auto elapsed =
          double(b["ended_ns"].get<int64_t>() - a["ended_ns"].get<int64_t>()) /
          1e9;
      if (elapsed > 0) {
        cpu_seconds += delta;
        cpu.push_back(delta / elapsed * 100);
        seconds += elapsed;
      }
    }
    if (cpu_observed_seconds)
      (*cpu_observed_seconds)[role] = seconds;
    using Point = std::tuple<int64_t, uint64_t, std::string>;
    std::map<std::string, std::vector<Point>> series;
    std::map<std::string, std::vector<Json>> disks;
    for (const auto &r : samples) {
      auto epoch = r.contains("epoch")
                       ? r.at("container").get<std::string>() + ":" +
                             r.at("epoch").get<std::string>()
                       : "";
      auto ended = r.at("ended_ns").get<int64_t>();
      const auto &stats = r.at("stats");
      auto block = stats.value("blkio_stats", Json::object());
      if (block.is_null())
        block = Json::object();
      for (const auto &[field, suffix] :
           std::vector<std::pair<std::string, std::string>>{
               {"io_service_bytes_recursive", "bytes"},
               {"io_serviced_recursive", "operations"}}) {
        auto values = block.value(field, Json::array());
        if (values.is_null())
          continue;
        for (const auto &v : values) {
          auto op = v.at("op").get<std::string>();
          std::transform(op.begin(), op.end(), op.begin(),
                         [](unsigned char c) { return char(std::tolower(c)); });
          if (op == "read" || op == "write")
            series["block_" + std::to_string(v["major"].get<int>()) + ":" +
                   std::to_string(v["minor"].get<int>()) + "_" + op + "_" +
                   suffix]
                .emplace_back(ended, v.at("value"), epoch);
        }
      }
      auto networks = stats.value("networks", Json::object());
      if (!networks.is_null())
        for (const auto &[name, values] : networks.items())
          for (const auto &key : {"rx_bytes", "tx_bytes"})
            if (values.contains(key))
              series["network_" + name + "_" + key].emplace_back(
                  ended, values.at(key), epoch);
      auto disk = r.value("disk", Json::object());
      auto native_io = disk.value("native_io", Json::object());
      for (const auto &[device, values] : native_io.items())
        for (const auto &[key, suffix] :
             std::vector<std::pair<std::string, std::string>>{
                 {"rbytes", "read_bytes"},
                 {"wbytes", "write_bytes"},
                 {"rios", "read_operations"},
                 {"wios", "write_operations"}})
          series["native_block_" + device + "_" + suffix].emplace_back(
              disk.at("native_io_captured_ns"), values.at(key),
              disk.contains("epoch")
                  ? r.at("container").get<std::string>() + ":" +
                        disk.at("epoch").get<std::string>()
                  : epoch);
      auto paths = disk.value("paths", Json::object());
      for (const auto &[path, values] : paths.items())
        disks[path].push_back(values);
    }
    Json io = Json::object(), disk_summary = Json::object();
    for (const auto &[key, points] : series) {
      uint64_t delta = 0;
      double duration = 0;
      unsigned changed = 0;
      for (std::size_t i = 1; i < points.size(); ++i) {
        const auto &[at, av, ae] = points[i - 1];
        const auto &[bt, bv, be] = points[i];
        if (ae != be || bv < av) {
          ++changed;
          continue;
        }
        if (bt > at) {
          delta += bv - av;
          duration += double(bt - at) / 1e9;
        }
      }
      io[key] = {
          {"observed_delta", duration ? Json(delta) : Json()},
          {"observed_seconds", duration},
          {"per_second", duration ? Json(double(delta) / duration) : Json()},
          {"counter_resets", changed}};
    }
    for (const auto &[path, values] : disks)
      for (const auto &key : {"logical_bytes", "allocated_bytes"}) {
        std::vector<uint64_t> numbers;
        for (const auto &v : values)
          numbers.push_back(v.at(key));
        disk_summary[path][key] =
            Json::array({*std::min_element(numbers.begin(), numbers.end()),
                         *std::max_element(numbers.begin(), numbers.end())});
      }
    result[role] = {
        {"samples", samples.size()},
        {"unavailable_samples", unavailable},
        {"observed_cpu_core_seconds", seconds ? Json(cpu_seconds) : Json()},
        {"average_cpu_percent_one_core_100_observed_intervals",
         seconds ? Json(cpu_seconds / seconds * 100) : Json()},
        {"cpu_percent_one_core_100_min_max",
         cpu.empty()
             ? Json()
             : Json::array({*std::min_element(cpu.begin(), cpu.end()),
                            *std::max_element(cpu.begin(), cpu.end())})},
        {"sampled_charged_memory_bytes_min_mean_max",
         memory.empty()
             ? Json()
             : Json::array({*std::min_element(memory.begin(), memory.end()),
                            exact_mean(memory),
                            *std::max_element(memory.begin(), memory.end())})},
        {"observed_counter_resets", resets},
        {"io_and_network", io},
        {"io_scope", "Kernel per-device and per-interface counters, with reset "
                     "intervals excluded. Missing fields are unavailable, not "
                     "zero. Do not sum stacked devices or both endpoints into "
                     "physical traffic; raw counters remain authoritative."},
        {"sampled_disk_bytes_min_max", disk_summary},
        {"scope", "About 1s cadence. CPU covers deltas between usable native "
                  "samples; restart/reset intervals and initial/final partial "
                  "intervals are excluded, not estimated. Raw block I/O and "
                  "all native fields remain in JSONL. This is not process RSS "
                  "or a complete CPU total across crashes."}};
  }
  return result;
}
} // namespace cedar
