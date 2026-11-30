#include "report.hpp"

#include <cstdlib>
#include <fstream>
#include <initializer_list>
#include <iostream>
#include <stdexcept>
#include <unistd.h>
#include <utility>

namespace fs = std::filesystem;
using nlohmann::json;

namespace {
void require(bool condition, const char *message) {
  if (!condition)
    throw std::runtime_error(message);
}

void rejects(const auto &operation) {
  try {
    operation();
  } catch (const std::exception &) {
    return;
  }
  throw std::runtime_error("Invalid snapshot evidence was accepted");
}

void write(const fs::path &path, const json &value) {
  std::ofstream stream(path);
  stream << value.dump(2) << '\n';
  require(bool(stream), "Cannot save offline fixture");
}

struct Fixture {
  fs::path root;
  std::array<fs::path, 2> inputs;
  std::array<json, 2> original;

  explicit Fixture(const fs::path &archived) {
    std::ifstream source(archived);
    const auto curated = json::parse(source);
    original = {curated.at("cases").at(0), curated.at("cases").at(1)};
    auto prefix =
        (fs::temp_directory_path() / "snapshot-report-XXXXXX").string();
    const auto *directory = ::mkdtemp(prefix.data());
    require(directory != nullptr, "Cannot make offline result directory");
    root = fs::canonical(directory);
    fs::create_directory(root / "results");
    for (const auto &[name, _] : original[0].at("source_sha256").items()) {
      const auto path = root / name;
      fs::create_directories(path.parent_path());
      std::ofstream(path) << "abc";
    }
    for (std::size_t i = 0; i < original.size(); ++i) {
      const auto name = "results/engine-" + std::to_string(i) + ".json";
      inputs[i] = root / name;
      original[i]["source_result"] = name;
      for (auto &[_, digest] : original[i]["source_sha256"].items())
        digest =
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
      auto raw = original[i];
      raw.erase("source_result");
      raw.erase("sampled_native_file_bytes_max");
      raw.erase("raw_native_file_samples_scope");
      write(inputs[i], raw);
    }
  }

  ~Fixture() {
    std::error_code ignored;
    fs::remove_all(root, ignored);
  }
};
} // namespace

int main(int argc, char **argv) {
  if (argc != 2)
    return 2;
  try {
    Fixture f(argv[1]);
    const auto actual = snapshots::report(f.root, f.inputs);
    const auto expected = json::array({f.original[0], f.original[1]});
    require(
        actual.at("cases") == expected,
        "Recorded case fields or storage peak differ from the Python report");

    const auto ray_case = [&] {
      std::ifstream stream(f.inputs[0]);
      return json::parse(stream);
    }();
    for (const auto &[pointer, bad] :
         std::initializer_list<std::pair<const char *, json>>{
             {"/records/1/cpus", 2},
             {"/records/1/engine", "duckdb"},
             {"/records/1/language", "python"},
             {"/records/1/records", json::array()},
             {"/records/1/records/0/elapsed_ns", "missing timing"},
             {"/fixture/rows", 1},
             {"/dimension_verification/sha256", "wrong"},
             {"/verified_export_removed", false},
             {"/environment/host/0", "other-host"},
             {"/environment", nullptr},
             {"/source_sha256/persistence.py", "different"},
         }) {
      auto changed = ray_case;
      changed.at(json::json_pointer(pointer)) = bad;
      write(f.inputs[0], changed);
      rejects([&] { snapshots::report(f.root, f.inputs); });
    }
    auto repeated_save = ray_case;
    repeated_save["records"][1]["records"] =
        repeated_save["records"][0]["records"];
    write(f.inputs[0], repeated_save);
    rejects([&] { snapshots::report(f.root, f.inputs); });
    write(f.inputs[0], ray_case);
    rejects([&] { snapshots::report(f.root, {f.inputs[0], f.inputs[0]}); });
    const auto alias = f.root / "results/alias.json";
    fs::create_symlink(f.inputs[0], alias);
    rejects([&] { snapshots::report(f.root, {alias, f.inputs[1]}); });

    std::ifstream stream(f.inputs[0]);
    require(json::parse(stream) == ray_case,
            "Native publisher changed input evidence");

    for (std::size_t i = 0; i < f.inputs.size(); ++i) {
      auto incomplete = f.original[i];
      incomplete.at("source_sha256").erase("persistence.py");
      write(f.inputs[i], incomplete);
    }
    rejects([&] { snapshots::report(f.root, f.inputs); });

    const std::array layout{
        std::pair{"persistence.py",
                  "projects/snapshots/scripts/persistence.py"},
        std::pair{"experiment.py", "scripts/experiment.py"},
        std::pair{"persistence-contract.json",
                  "config/persistence-contract.json"}};
    std::array<json, 2> current = f.original;
    for (const auto &[before, after] : layout) {
      const auto destination = f.root / after;
      fs::create_directories(destination.parent_path());
      fs::copy_file(f.root / before, destination);
      for (auto &input : current) {
        auto &sources = input.at("source_sha256");
        sources[after] = sources.at(before);
        sources.erase(before);
      }
    }
    for (std::size_t i = 0; i < f.inputs.size(); ++i)
      write(f.inputs[i], current[i]);
    require(snapshots::report(f.root, f.inputs).at("cases") ==
                json::array({current[0], current[1]}),
            "Current-layout snapshot sources changed the report");
    const auto verifier = "projects/ingestion/scripts/ingestion.py";
    fs::create_directories((f.root / verifier).parent_path());
    std::ofstream(f.root / verifier) << "abc";
    for (auto &input : current) {
      input["source_manifest_version"] = 2;
      input["body_verifier_source"] =
          json{{"callable", "ingestion.verify_export"}, {"path", verifier}};
      input["source_sha256"][verifier] =
          "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    }
    const auto save_current = [&] {
      for (std::size_t i = 0; i < f.inputs.size(); ++i)
        write(f.inputs[i], current[i]);
    };
    const auto receipt = f.inputs[0].parent_path() / "source-manifest.json";
    const json source_receipt{
        {"source_manifest_version", 2},
        {"body_verifier_source", current[0].at("body_verifier_source")},
        {"source_sha256", current[0].at("source_sha256")}};
    write(receipt, source_receipt);
    save_current();
    require(snapshots::report(f.root, f.inputs).at("cases") ==
                json::array({current[0], current[1]}),
            "Version-2 imported verifier evidence did not replay exactly");
    fs::remove(receipt);
    rejects([&] { snapshots::report(f.root, f.inputs); });
    auto altered_receipt = source_receipt;
    altered_receipt["body_verifier_source"]["path"] = "foreign.py";
    write(receipt, altered_receipt);
    rejects([&] { snapshots::report(f.root, f.inputs); });
    write(receipt, source_receipt);
    const auto complete = current;
    for (auto &input : current)
      input["source_sha256"].erase(verifier);
    save_current();
    rejects([&] { snapshots::report(f.root, f.inputs); });
    current = complete;
    for (auto &input : current)
      input["body_verifier_source"]["path"] = "foreign.py";
    save_current();
    rejects([&] { snapshots::report(f.root, f.inputs); });
    current = complete;
    for (auto &input : current)
      input.erase("source_manifest_version");
    save_current();
    rejects([&] { snapshots::report(f.root, f.inputs); });
    current = complete;
    save_current();
    std::ofstream(f.root / verifier) << "changed verifier";
    rejects([&] { snapshots::report(f.root, f.inputs); });
    std::cout << "Version-2 imported verifier controls passed\n";
    std::cout << "Saved-snapshot report parity and 15 rejection cases passed\n";
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
