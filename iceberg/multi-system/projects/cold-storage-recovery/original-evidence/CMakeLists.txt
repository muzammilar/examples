cmake_minimum_required(VERSION 3.25)
project(compound_original_evidence LANGUAGES CXX)
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
find_package(nlohmann_json 3.12 REQUIRED)
find_package(OpenSSL 3 REQUIRED COMPONENTS Crypto)
set(evidence_inputs CMakeLists.txt main.cpp evidence.cpp evidence.hpp files.hpp prefault.cpp prefault.hpp preservation.cpp planned_preservation.cpp verification.cpp retirement.cpp cold_cleanup.cpp registry.cpp lifecycle.cpp readback.cpp)
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS ${evidence_inputs})
set(input_hashes "")
foreach(source IN LISTS evidence_inputs)
  file(SHA256 "${CMAKE_CURRENT_SOURCE_DIR}/${source}" source_hash)
  string(APPEND input_hashes "${source_hash}")
endforeach()
string(SHA256 evidence_source_sha256 "${input_hashes}")
set(compiled_source "${CMAKE_CURRENT_BINARY_DIR}/source-${evidence_source_sha256}")
file(MAKE_DIRECTORY "${compiled_source}")
foreach(source IN LISTS evidence_inputs)
  if(NOT source STREQUAL "CMakeLists.txt")
    configure_file("${CMAKE_CURRENT_SOURCE_DIR}/${source}" "${compiled_source}/${source}" COPYONLY)
  endif()
endforeach()
add_library(original_evidence
  "${compiled_source}/evidence.cpp"
  "${compiled_source}/prefault.cpp"
  "${compiled_source}/preservation.cpp"
  "${compiled_source}/planned_preservation.cpp"
  "${compiled_source}/verification.cpp"
  "${compiled_source}/retirement.cpp"
  "${compiled_source}/cold_cleanup.cpp"
  "${compiled_source}/registry.cpp"
  "${compiled_source}/lifecycle.cpp"
  "${compiled_source}/readback.cpp")
target_link_libraries(original_evidence PUBLIC nlohmann_json::nlohmann_json PRIVATE OpenSSL::Crypto)
target_compile_definitions(original_evidence PRIVATE EVIDENCE_SOURCE_SHA256="${evidence_source_sha256}")
target_compile_options(original_evidence PRIVATE -Wall -Wextra -Wpedantic -Werror)
add_executable(compound-original-evidence "${compiled_source}/main.cpp")
target_link_libraries(compound-original-evidence PRIVATE original_evidence)
target_compile_definitions(compound-original-evidence PRIVATE EVIDENCE_SOURCE_SHA256="${evidence_source_sha256}")
target_compile_options(compound-original-evidence PRIVATE -Wall -Wextra -Wpedantic -Werror)
include(CTest)
if(BUILD_TESTING)
  add_executable(original-evidence-tests tests.cpp)
  target_link_libraries(original-evidence-tests PRIVATE original_evidence OpenSSL::Crypto)
  target_compile_options(original-evidence-tests PRIVATE -Wall -Wextra -Wpedantic -Werror)
  add_test(NAME compound-original-evidence-controls COMMAND original-evidence-tests)
  set_tests_properties(compound-original-evidence-controls PROPERTIES TIMEOUT 15)
endif()
