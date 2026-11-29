cmake_minimum_required(VERSION 3.25)
project(cedar_recovery_controller LANGUAGES CXX)
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
find_package(Boost 1.91 CONFIG REQUIRED COMPONENTS process filesystem)
find_package(nlohmann_json 3.12 REQUIRED)
find_package(ZLIB REQUIRED)
file(GLOB_RECURSE CONTROLLER_INPUTS CONFIGURE_DEPENDS
  "${CMAKE_CURRENT_SOURCE_DIR}/src/*.cpp" "${CMAKE_CURRENT_SOURCE_DIR}/src/*.hpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/tests/*.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/../projects/*/deployment-controller/*.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/../projects/*/deployment-controller/*.hpp")
list(APPEND CONTROLLER_INPUTS "${CMAKE_CURRENT_SOURCE_DIR}/CMakeLists.txt")
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS ${CONTROLLER_INPUTS})
set(CONTROLLER_MANIFEST "{}")
foreach(INPUT IN LISTS CONTROLLER_INPUTS)
  file(SHA256 "${INPUT}" INPUT_SHA)
  file(RELATIVE_PATH INPUT_NAME "${CMAKE_CURRENT_SOURCE_DIR}/.." "${INPUT}")
  string(JSON CONTROLLER_MANIFEST SET "${CONTROLLER_MANIFEST}" "${INPUT_NAME}" "\"${INPUT_SHA}\"")
endforeach()
file(CONFIGURE OUTPUT "${CMAKE_BINARY_DIR}/compiled-source.hpp"
  CONTENT "#pragma once\nnamespace cedar { inline constexpr const char *compiled_manifest = R\"source(${CONTROLLER_MANIFEST})source\"; }\n" @ONLY)
set(CSV_HEADER "${CMAKE_BINARY_DIR}/dependencies/csv.hpp")
file(MAKE_DIRECTORY "${CMAKE_BINARY_DIR}/dependencies")
if(NOT EXISTS "${CSV_HEADER}")
  file(DOWNLOAD
    "https://raw.githubusercontent.com/vincentlaucsb/csv-parser/105b44d819a37d9329df16ca4417c3b3f6c2ad98/single_include/csv.hpp"
    "${CSV_HEADER}"
    EXPECTED_HASH SHA256=c7eff1ae9436e36f732e7004b4a5361e022bfca3d6ce0bcff47c1c9c40eea65e
    TLS_VERIFY ON)
endif()
file(SHA256 "${CSV_HEADER}" CSV_ACTUAL)
if(NOT CSV_ACTUAL STREQUAL "c7eff1ae9436e36f732e7004b4a5361e022bfca3d6ce0bcff47c1c9c40eea65e")
  message(FATAL_ERROR "Pinned csv-parser header hash differs")
endif()
set(ANALYTICAL "../projects/analytical-contention/deployment-controller/src")
set(MUTABLE "../projects/transactional-mutations/deployment-controller/src")
add_library(controller src/evidence.cpp src/process.cpp src/oracle.cpp
  src/resources.cpp src/lab.cpp src/lifecycle.cpp src/recovery.cpp src/report.cpp
  "${ANALYTICAL}/analytics.cpp" "${ANALYTICAL}/report.cpp" "${ANALYTICAL}/tests.cpp"
  "${MUTABLE}/oracle.cpp" "${MUTABLE}/lab.cpp" "${MUTABLE}/benchmark.cpp"
  "${MUTABLE}/report.cpp" "${MUTABLE}/functional_cli.cpp" "${MUTABLE}/tests.cpp")
target_include_directories(controller PUBLIC src PRIVATE "${CMAKE_BINARY_DIR}")
target_include_directories(controller SYSTEM PRIVATE "${CMAKE_BINARY_DIR}/dependencies")
target_link_libraries(controller PUBLIC Boost::process Boost::filesystem
  nlohmann_json::nlohmann_json ZLIB::ZLIB)
target_compile_options(controller PUBLIC -Wall -Wextra -Wpedantic -Werror)
add_executable(cedar-controller src/main.cpp)
target_link_libraries(cedar-controller PRIVATE controller)
include(CTest)
if(BUILD_TESTING)
  add_executable(controller-tests tests/tests.cpp)
  target_link_libraries(controller-tests PRIVATE controller)
  add_test(NAME offline-controller COMMAND controller-tests "${CMAKE_CURRENT_SOURCE_DIR}/..")
  set_tests_properties(offline-controller PROPERTIES TIMEOUT 120)
endif()
