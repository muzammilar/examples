cmake_minimum_required(VERSION 3.25)
project(manifest_probe_replay LANGUAGES CXX)
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

find_package(nlohmann_json 3.12 REQUIRED)

add_library(probe_replay replay.cpp)
target_link_libraries(probe_replay PUBLIC nlohmann_json::nlohmann_json)
target_compile_options(probe_replay PRIVATE -Wall -Wextra -Wpedantic -Werror)

add_executable(manifest-probe-replay main.cpp)
target_link_libraries(manifest-probe-replay PRIVATE probe_replay)
target_compile_options(manifest-probe-replay PRIVATE -Wall -Wextra -Wpedantic -Werror)

include(CTest)
if(BUILD_TESTING)
  add_executable(probe-replay-tests tests.cpp)
  target_link_libraries(probe-replay-tests PRIVATE probe_replay)
  target_compile_options(probe-replay-tests PRIVATE -Wall -Wextra -Wpedantic -Werror)
  add_test(NAME manifest-probe-replay-controls COMMAND probe-replay-tests)
  set_tests_properties(manifest-probe-replay-controls PROPERTIES TIMEOUT 15)
endif()
