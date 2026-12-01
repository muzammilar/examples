#include "evidence.hpp"
#include <iostream>
#include <map>
#include <set>

namespace project_report {
// Directory order is significant for the old publishers' unsorted per-case
// glob results. Sort only where their original code used sorted().
std::vector<fs::path> files(Inputs &in, const fs::path &root,
                            std::string_view extension = {},
                            bool sorted = false) {
  in.watch(root);
  std::vector<fs::path> result;
  for (const auto &entry : fs::directory_iterator(root)) {
    in.watch(entry.path());
    if (extension.empty() || entry.path().extension() == extension)
      result.push_back(entry.path());
  }
  if (sorted)
    std::sort(result.begin(), result.end());
  return result;
}
bool prefix(const fs::path &p, std::string_view name) {
  return p.filename().string().starts_with(name);
}
Json rows(Inputs &in, const fs::path &p) {
  Json result = Json::array();
  const auto append = [&](std::string_view line) {
    try {
      auto item = parse(line);
      if (item.is_object())
        result.push_back(std::move(item));
    } catch (const Json::parse_error &) {
      // Native diagnostics are mixed with complete JSON records, just as in
      // the original publisher. Invalid JSON diagnostic lines are omitted.
    }
  };
  in.lines(p, [&](const std::string &line, bool) {
    // Path.read_text().splitlines() also splits CR, ASCII separators and the
    // UTF-8 NEL/line/paragraph separators, even inside diagnostic text.
    std::size_t start = 0;
    for (std::size_t i = 0; i < line.size(); ++i) {
      const auto c = static_cast<unsigned char>(line[i]);
      std::size_t width =
          (c == '\r' || c == '\v' || c == '\f' || (c >= 0x1c && c <= 0x1e)) ? 1
                                                                            : 0;
      if (line.compare(i, 2, "\xc2\x85") == 0)
        width = 2;
      if (line.compare(i, 3, "\xe2\x80\xa8") == 0 ||
          line.compare(i, 3, "\xe2\x80\xa9") == 0)
        width = 3;
      if (width) {
        append(std::string_view(line).substr(start, i - start));
        i += width - 1;
        start = i + 1;
      }
    }
    append(std::string_view(line).substr(start));
  });
  return result;
}
bool event(const Json &row, std::initializer_list<std::string_view> names) {
  return row.contains("event") && std::ranges::any_of(names, [&](auto name) {
           return row["event"] == name;
         });
}
bool truth(const Json &value) {
  if (value.is_null())
    return false;
  if (value.is_boolean())
    return value.get<bool>();
  if (value.is_number())
    return value.get<double>() != 0;
  return !value.empty();
}
Json selected(const Json &records,
              std::initializer_list<std::string_view> names) {
  Json result = Json::array();
  for (const auto &row : records)
    if (event(row, names))
      result.push_back(row);
  return result;
}
Json timing(const Json &records, std::string_view name, bool historical = false,
            const Json &table = nullptr) {
  Json values = Json::array();
  for (const auto &row : records)
    if (event(row, {name}) && (table.is_null() || row.at("table") == table))
      values.push_back(row.at("duration_ms"));
  // The adapter uses the original statistics.median (including int/float type
  // and exact halfway rounding). Selection and grouping happen only here.
  return {{"_orders_timing_values", values}, {"historical", historical}};
}
Json with_log(const std::string &name, const Json &value) {
  require(!value.contains("log"),
          "Log record overrides its actual evidence name");
  Json result = {{"log", name}};
  result.update(value);
  return result;
}
std::string sha(std::string_view data) {
  std::array<unsigned char, 32> digest{};
  unsigned size{};
  require(EVP_Digest(data.data(), data.size(), digest.data(), &size,
                     EVP_sha256(), nullptr) == 1 &&
              size == 32,
          "Cannot hash reader manifest");
  std::string result;
  for (auto byte : digest) {
    result += "0123456789abcdef"[byte >> 4];
    result += "0123456789abcdef"[byte & 15];
  }
  return result;
}
fs::path reference(const fs::path &parent, const fs::path &path) {
  const auto relative = path.lexically_relative(parent / "results");
  require(path.is_absolute() && path == path.lexically_normal() &&
              !relative.empty() &&
              std::ranges::none_of(
                  relative, [](const auto &part) { return part == ".."; }),
          "Evidence reference leaves parent results");
  return path;
}
Json clickhouse(Inputs &in, const fs::path &parent, const fs::path &root) {
  Json phases = Json::array();
  std::set<std::string> fixtures;
  for (const auto &folder : files(in, root / "results", {}, true)) {
    if (!fs::is_directory(folder) || !in.exists(folder / "status.json"))
      continue;
    Json row = {{"path", folder.lexically_relative(root).string()}};
    row.update(in.get(folder / "status.json"));
    for (const auto &file : files(in, folder, ".json"))
      if (file.filename() != "status.json")
        row[file.stem().string()] = in.get(file);
    if (in.exists(folder / "volume-inventory-path.txt")) {
      std::string text;
      in.stream(folder / "volume-inventory-path.txt",
                [&](auto part) { text += part; });
      const auto first = text.find_first_not_of(" \t\r\n");
      require(first != text.npos, "Empty volume inventory reference");
      const auto inventory = reference(
          parent,
          text.substr(first, text.find_last_not_of(" \t\r\n") - first + 1));
      row["volume_inventory"] =
          selected(rows(in, inventory / "volumes.jsonl"), {"volume_sizes"});
    }
    row["readbacks"] = Json::object();
    for (const auto &file : files(in, folder, ".jsonl"))
      row["readbacks"][file.filename().string()] = rows(in, file);
    row["checks"] = Json::array();
    struct Group {
      Json key;
      Json values = Json::array();
    };
    std::vector<Group> groups;
    Json writer = Json::array(), live = Json::array();
    bool has_live = false;
    for (const auto &file : files(in, folder, ".log")) {
      const auto records = rows(in, file);
      if (file.filename() == "writer.log")
        writer = records;
      for (const auto &record : records)
        if (event(record, {"verified", "witness_verified", "receipts_verified",
                           "fatal", "configuration", "resources", "source"}))
          row["checks"].push_back(with_log(file.filename().string(), record));
      if (file.filename() == "live-query-checks.log") {
        live = records;
        has_live = true;
        row["live_query_results"] = {
            {"successful_verified", selected(records, {"query"}).size()},
            {"errors", selected(records, {"fatal"})}};
        continue;
      }
      std::string manifest;
      Json backend = nullptr;
      bool found_source = false, found_backend = false;
      for (const auto &record : records) {
        if (!found_source && event(record, {"source"})) {
          manifest = record.value("manifest", std::string{});
          found_source = true;
        }
        if (!found_backend && event(record, {"configuration"})) {
          backend = record.value("backend", Json(nullptr));
          found_backend = true;
        }
      }
      const auto reader_hash = sha(manifest);
      for (const auto &record : records) {
        if (!event(record, {"query"}) ||
            truth(record.value("warmup", Json(false))))
          continue;
        const Json key =
            Json::array({backend, record.at("query"), record.at("cache"),
                         record.at("trial"), reader_hash});
        auto group = std::ranges::find_if(
            groups, [&](const Group &g) { return g.key == key; });
        if (group == groups.end()) {
          groups.push_back({key});
          group = groups.end() - 1;
        }
        group->values.push_back(record.at("duration_ms"));
      }
    }
    row["witness_ack_latency"] = timing(writer, "ack");
    row["witness_ambiguous"] = selected(writer, {"ambiguous"});
    if (has_live)
      row["live_query_latency"] = timing(live, "query");
    row["query_trials"] = Json::array();
    for (const auto &group : groups) {
      Json trial = {{"backend", group.key[0]},
                    {"query", group.key[1]},
                    {"cache", group.key[2]},
                    {"trial", group.key[3]},
                    {"reader_source_manifest_sha256", group.key[4]}};
      trial["_orders_timing_values"] = group.values;
      trial["historical"] = false;
      row["query_trials"].push_back(std::move(trial));
    }
    if (row.contains("fixture") && row["fixture"].is_object())
      fixtures.insert(row["fixture"].at("id").get<std::string>());
    phases.push_back(std::move(row));
  }
  Json lifecycle = Json::array();
  for (const auto &folder : files(in, parent / "results")) {
    if (!prefix(folder, "docker-down-") || !fs::is_directory(folder))
      continue;
    if (in.exists(folder / "fixture.json") &&
        in.exists(folder / "status.json") &&
        fixtures.contains(
            in.get(folder / "fixture.json").at("id").get<std::string>())) {
      Json item = {{"path", folder.lexically_relative(parent).string()}};
      item.update(in.get(folder / "status.json"));
      item["cleanup"] = in.exists(folder / "cleanup.json")
                            ? in.get(folder / "cleanup.json")
                            : Json(nullptr);
      lifecycle.push_back(std::move(item));
    }
  }
  return {
      {"performance_depth", 3}, {"lifecycle", lifecycle}, {"phases", phases}};
}
Json historical(Inputs &in, const fs::path &parent, const fs::path &root) {
  Json phases = Json::array(), recoveries = Json::object();
  std::set<std::string> fixtures;
  for (const auto &folder : files(in, root / "results", {}, true)) {
    if (!prefix(folder, "replay-") || !fs::is_directory(folder) ||
        !in.exists(folder / "status.json"))
      continue;
    Json phase = {{"path", folder.lexically_relative(root).string()}};
    phase.update(in.get(folder / "status.json"));
    for (const auto *name : {"identity", "budgets", "snapshot-oracle",
                             "live-progress", "fault", "topology-verdict"}) {
      const auto file = folder / (std::string(name) + ".json");
      if (in.exists(file))
        phase[name] = in.get(file);
    }
    Json events = Json::object();
    phase["native_transactions"] = Json::array();
    phase["exact_checks"] = Json::array();
    for (const auto &file : files(in, folder, ".log")) {
      const auto records = rows(in, file);
      events[file.filename().string()] = records;
      for (const auto &record : records) {
        if (event(record, {"transaction", "commit_response", "race_source"}))
          phase["native_transactions"].push_back(
              with_log(file.filename().string(), record));
        if (event(record, {"verified", "receipts_verified"}))
          phase["exact_checks"].push_back(
              with_log(file.filename().string(), record));
      }
    }
    const auto writer = events.value("writer.log", Json::array());
    const auto reader = events.value("reader.log", Json::array());
    phase["source_ack_transactions"] = timing(writer, "ack", true);
    phase["source_ambiguous"] = selected(writer, {"ambiguous"});
    phase["warm_historical_reads"] = Json::object();
    for (const auto *table : {"checkpointed", "asynchronous"})
      phase["warm_historical_reads"][table] =
          timing(reader, "read", true, table);
    phase["read_errors"] = selected(reader, {"read_error", "fatal"});
    phase["spark"] =
        selected(events.value("spark.log", Json::array()), {"spark_complete"});
    if (phase.contains("identity")) {
      const auto &identity = phase["identity"];
      const auto data =
          reference(parent, parent / identity.at("data").get<std::string>());
      phase["prepared_batches"] = Json::array();
      for (const auto &file : files(in, data, ".json", true))
        if (prefix(file, "prepare-"))
          phase["prepared_batches"].push_back(in.get(file));
      fixtures.insert(identity.at("fixture").at("id").get<std::string>());
    }
    phases.push_back(std::move(phase));
  }
  for (const auto &file : files(in, root / "results", ".log", true))
    if (prefix(file, "recovery-"))
      recoveries[file.filename().string()] = rows(in, file);
  Json volumes = Json::array(), lifecycle = Json::array();
  for (const auto &folder : files(in, parent / "results", {}, true)) {
    if (!prefix(folder, "resources-") || !fs::is_directory(folder))
      continue;
    if (in.exists(folder / "volumes.jsonl") &&
        in.exists(folder / "fixture.json") &&
        fixtures.contains(
            in.get(folder / "fixture.json").at("id").get<std::string>()))
      volumes.push_back({{"path", folder.lexically_relative(parent).string()},
                         {"rows", rows(in, folder / "volumes.jsonl")}});
  }
  for (const auto *mode : {"down-", "docker-down-"})
    for (const auto &folder : files(in, parent / "results", {}, true)) {
      if (!prefix(folder, mode) || !fs::is_directory(folder))
        continue;
      if (in.exists(folder / "fixture.json") &&
          in.exists(folder / "status.json") &&
          fixtures.contains(
              in.get(folder / "fixture.json").at("id").get<std::string>())) {
        Json item = {{"path", folder.lexically_relative(parent).string()}};
        item.update(in.get(folder / "status.json"));
        lifecycle.push_back(std::move(item));
      }
    }
  return {{"performance_depth", 3},
          {"lifecycle", lifecycle},
          {"phases", phases},
          {"independent_original_case_recovery", recoveries},
          {"volume_inventories", volumes}};
}
} // namespace project_report

int main(int argc, char **argv) {
  using namespace project_report;
  try {
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      std::cout << ORDERS_REPORT_SOURCE_SHA256 << '\n';
      return 0;
    }
    require(argc == 3, "usage: orders-project-report "
                       "{clickhouse-control|historical-replay} OWNED_PARENT");
    const std::string mode = argv[1];
    require(mode == "clickhouse-control" || mode == "historical-replay",
            "Unknown report project");
    const fs::path parent = argv[2];
    require(parent.is_absolute() && parent == parent.lexically_normal() &&
                fs::canonical(parent) == parent,
            "Expected physical absolute report root");
    Inputs in(parent);
    const auto root = parent / "projects" / mode;
    auto result = mode == "clickhouse-control" ? clickhouse(in, parent, root)
                                               : historical(in, parent, root);
    Json resources = Json::array();
    for (const auto &raw : files(in, root / "results", ".jsonl", true))
      if (prefix(raw, "resources-")) {
        in.watch(raw);
        resources.push_back(raw.lexically_relative(parent).string());
      }
    result["_resource_paths"] = resources;
    const Json envelope = {{"source_sha256", ORDERS_REPORT_SOURCE_SHA256},
                           {"value", result},
                           {"inputs", in.finish()}};
    std::cout << envelope.dump() << '\n';
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 2;
  }
}
