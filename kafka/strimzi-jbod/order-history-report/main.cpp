#include "report.hpp"
#include <iostream>
#include <stdexcept>
#include <string>
#include <string_view>
int main(int argc, char **argv) {
  try {
    if (orders::source_sha256() != ORDER_REPORT_SOURCE_SHA256 ||
        orders::topology_source_sha256() != ORDER_REPORT_SOURCE_SHA256 ||
        orders::physical_source_sha256() != ORDER_REPORT_SOURCE_SHA256 ||
        orders::disk_source_sha256() != ORDER_REPORT_SOURCE_SHA256 ||
        orders::process_source_sha256() != ORDER_REPORT_SOURCE_SHA256 ||
        orders::job_source_sha256() != ORDER_REPORT_SOURCE_SHA256 ||
        orders::mirror_process_source_sha256() != ORDER_REPORT_SOURCE_SHA256 ||
        orders::archive_source_sha256() != ORDER_REPORT_SOURCE_SHA256)
      throw std::runtime_error("reporter library source identity differs");
    if (argc == 2 && std::string_view(argv[1]) == "--source-sha256") {
      if (!(std::cout << ORDER_REPORT_SOURCE_SHA256 << '\n' << std::flush))
        throw std::runtime_error("source identity write failed");
      return 0;
    }
    if (argc == 3 && std::string_view(argv[1]) == "--docker-resources") {
      if (!(std::cout << orders::summarize_docker(argv[2]).dump(2) << '\n'
                      << std::flush))
        throw std::runtime_error("Docker resource report write failed");
      return 0;
    }
    if (argc == 3 && std::string_view(argv[1]) == "--cri-resources") {
      if (!(std::cout << orders::summarize_cri(argv[2]).dump(2) << '\n'
                      << std::flush))
        throw std::runtime_error("resource report write failed");
      return 0;
    }
    const bool topology =
        argc == 2 && std::string_view(argv[1]) == "--native-topology";
    const bool physical =
        argc == 2 && (std::string_view(argv[1]) == "--physical-capture" ||
                      std::string_view(argv[1]) == "--physical-replay");
    if (argc != 1 && !topology && !physical)
      throw std::runtime_error("unexpected arguments");
    std::string body;
    char c;
    while (std::cin.get(c)) {
      if (body.size() >= (topology ? 16 : 1) * 1024 * 1024)
        throw std::runtime_error(topology
                                     ? "native topology request exceeds 16 MiB"
                                     : "request exceeds 1 MiB");
      body += c;
    }
    if (std::cin.bad())
      throw std::runtime_error("request read failed");
    if (body.find('\0') != std::string::npos)
      throw std::runtime_error("request contains a raw NUL byte");
    const auto request = nlohmann::json::parse(body);
    if (physical) {
      const bool diagnostic = std::string_view(argv[1]) == "--physical-replay";
      auto result = orders::physical_capture(request, diagnostic);
      if (diagnostic)
        result["scope"] = "physical replay only; durable intents unavailable; "
                          "original remains failed";
      if (!(std::cout << result.dump() << '\n' << std::flush))
        throw std::runtime_error("physical capture result write failed");
      return 0;
    }
    if (topology) {
      const auto mode = request.at("mode").get<std::string>();
      nlohmann::json result;
      if (mode == "healthy")
        result =
            orders::native_healthy(request.at("snapshot"), request.at("topics"),
                                   request.at("cluster").get<std::string>());
      else if (mode == "jbod-healthy")
        result =
            orders::jbod_healthy(request.at("snapshot"), request.at("topics"),
                                 request.at("cluster").get<std::string>());
      else if (mode == "partitions")
        result =
            orders::native_partitions(request.at("text").get<std::string>());
      else if (mode == "embedded-json")
        result =
            orders::native_embedded_json(request.at("text").get<std::string>());
      else if (mode == "checkpoints")
        result = orders::native_checkpoints(
            request.at("text").get<std::string>(),
            request.at("diagnostics").get<std::string>(),
            request.at("group").get<std::string>(),
            request.at("topic").get<std::string>());
      else if (mode == "mirror-zero-offsets")
        result =
            orders::mirror_zero_offsets(request.at("text").get<std::string>(),
                                        request.at("topic").get<std::string>());
      else if (mode == "mirror-recovery-receipt")
        result = orders::mirror_recovery_receipt(request);
      else if (mode == "sealed-file-digest")
        result = orders::sealed_file_sha256(request.at("path").get<std::string>());
      else if (mode == "mirror-archive")
        result = orders::mirror_archive(request);
      else if (mode == "jbod-retirement-archive")
        result = orders::jbod_archive(request);
      else if (mode == "jbod-retirement-images")
        result = orders::jbod_image_plan(request);
      else if (mode == "jbod-retirement-image")
        result = orders::jbod_image_custody(request);
      else if (mode == "jbod-diagnostic-state")
        result = orders::jbod_diagnostic_state(
            request.at("proof"), request.at("run_id").get<std::string>());
      else if (mode.starts_with("jbod-disk-"))
        result = orders::jbod_disk(request);
      else if (mode.starts_with("mirror-process-"))
        result = orders::mirror_process(request);
      else if (mode.starts_with("mirror-job-"))
        result = orders::mirror_job(request);
      else if (mode.starts_with("jbod-owner-") ||
               mode.starts_with("jbod-kind-"))
        result = orders::jbod_owner(request);
      else if (mode.starts_with("jbod-job-"))
        result = orders::jbod_job(request);
      else if (mode.starts_with("jbod-process-"))
        result = orders::jbod_process(request);
      else
        throw std::runtime_error("unknown native topology mode");
      if (!(std::cout << result.dump() << '\n' << std::flush))
        throw std::runtime_error("native topology result write failed");
      return 0;
    }
    const auto mode = request.at("mode").get<std::string>();
    if (mode != "same-log" && mode != "replication" && mode != "connect")
      throw std::runtime_error("unknown reconciliation mode");
    const auto result = orders::reconcile(
        request.at("root").get<std::string>(), request.at("plan"),
        request.at("phases"), mode != "same-log", mode == "connect");
    if (!(std::cout << result.dump(2) << '\n' << std::flush))
      throw std::runtime_error("report write failed");
    return 0;
  } catch (const std::exception &e) {
    std::cerr << "order-history-report: " << e.what() << '\n';
    return 2;
  }
}
