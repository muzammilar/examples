#include "evidence.hpp"
#include "prefault.hpp"
#include <iostream>
#include <nlohmann/json.hpp>
#include <stdexcept>
int main(int argc, char **argv) {
  try {
    if (compound::source_sha256() != EVIDENCE_SOURCE_SHA256 ||
        compound::preservation_source_sha256() != EVIDENCE_SOURCE_SHA256 ||
        compound::planned_preservation_source_sha256() !=
            EVIDENCE_SOURCE_SHA256 ||
        compound::verification_source_sha256() != EVIDENCE_SOURCE_SHA256 ||
        compound::retirement_source_sha256() != EVIDENCE_SOURCE_SHA256 ||
        compound::cold_cleanup_source_sha256() != EVIDENCE_SOURCE_SHA256 ||
        compound::registry_source_sha256() != EVIDENCE_SOURCE_SHA256 ||
        compound::lifecycle_source_sha256() != EVIDENCE_SOURCE_SHA256 ||
        compound::readback_source_sha256() != EVIDENCE_SOURCE_SHA256 ||
        prefault::source_sha256() != EVIDENCE_SOURCE_SHA256)
      throw std::runtime_error("compiled checker objects differ");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << EVIDENCE_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("receipt write failed");
      return 0;
    }
    if (argc != 3)
      throw std::runtime_error(
          "usage: compound-original-evidence CASE PROJECT | "
          "--failed-preservation CASE | --check-compound-receipt CASE | "
          "--check-preservation-proof CASE | --check-planned-preservation CASE "
          "| "
          "--prefault-MODE CASE | "
          "--check-verification CASE | --check-native-versions CASE | "
          "--check-clients CASE | --check-retirement-original CASE | "
          "--check-retirement-readonly CASE | "
          "--check-cold-cleanup CASE | --check-cold-cleanup-plan CASE | "
          "--check-fixture-registry LAB | --check-lifecycle LAB | "
          "--check-cold-readback CASE | --check-runtime-proof LAB");
    nlohmann::json result;
    const std::string_view mode(argv[1]);
    if (mode == "--failed-preservation" || mode.starts_with("--prefault-") ||
        mode.starts_with("--check-")) {
      std::string body;
      char c;
      while (std::cin.get(c)) {
        if (c == '\0')
          throw std::runtime_error("NUL in evidence request");
        if (body.size() >= 4 * 1024 * 1024)
          throw std::runtime_error("evidence request exceeds 4 MiB");
        body += c;
      }
      if (std::cin.bad())
        throw std::runtime_error("evidence request read failed");
      const auto request = nlohmann::json::parse(body);
      if (mode == "--failed-preservation")
        result = compound::failed_preservation(argv[2], request);
      else if (mode == "--check-planned-preservation")
        result = compound::check_planned_preservation(argv[2], request);
      else if (mode == "--check-preservation-proof")
        result = compound::check_preservation_proof(argv[2], request);
      else if (mode == "--check-compound-receipt")
        result = compound::check_compound_receipt(argv[2], request);
      else if (mode == "--check-runtime-proof")
        result = compound::check_runtime_proof(argv[2], request);
      else if (mode == "--check-verification")
        result = compound::check_verification(argv[2], request);
      else if (mode == "--check-native-versions")
        result = compound::check_native_versions(argv[2], request);
      else if (mode == "--check-clients")
        result = compound::check_clients(argv[2], request);
      else if (mode == "--check-retirement-original")
        result = compound::check_retirement_original(argv[2], request);
      else if (mode == "--check-retirement-readonly")
        result = compound::check_retirement_readonly(argv[2], request);
      else if (mode == "--check-cold-cleanup-plan")
        result = compound::plan_cold_cleanup(argv[2], request);
      else if (mode == "--check-fixture-registry")
        result = compound::check_fixture_registry(argv[2], request);
      else if (mode == "--check-lifecycle")
        result = compound::check_lifecycle(argv[2], request);
      else if (mode == "--check-cold-readback")
        result = compound::check_cold_readback(argv[2], request);
      else if (mode == "--check-cold-cleanup") {
        compound::require_cold_cleanup(request);
        result = true;
      } else if (mode.starts_with("--prefault-"))
        result = prefault::check(argv[2], mode.substr(11), request);
      else
        throw std::runtime_error("unknown original-evidence mode");
    } else
      result = compound::original_evidence(argv[1], argv[2]);
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("evidence output failed");
    return 0;
  } catch (const std::filesystem::filesystem_error &error) {
    std::cerr << "compound-original-evidence: " << error.what() << '\n';
    const auto mode = argc == 3 ? std::string_view(argv[1]) : "";
    return (mode == "--check-fixture-registry" ||
            mode == "--check-lifecycle") &&
                   error.code() == std::errc::no_such_file_or_directory
               ? 3
               : 2;
  } catch (const std::exception &error) {
    std::cerr << "compound-original-evidence: " << error.what() << '\n';
    return 2;
  }
}
