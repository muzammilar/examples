cmake_minimum_required(VERSION 3.25)
project(duckdb_http_verifier LANGUAGES CXX)
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

find_package(nlohmann_json 3.12 REQUIRED)

add_library(http_witness verify.cpp)
target_link_libraries(http_witness PUBLIC nlohmann_json::nlohmann_json)
target_compile_options(http_witness PRIVATE -Wall -Wextra -Wpedantic -Werror)

add_executable(verify-duckdb-http main.cpp)
target_link_libraries(verify-duckdb-http PRIVATE http_witness)
target_compile_options(verify-duckdb-http PRIVATE -Wall -Wextra -Wpedantic -Werror)

include(CTest)
if(BUILD_TESTING)
  add_executable(http-witness-tests tests.cpp)
  target_link_libraries(http-witness-tests PRIVATE http_witness)
  target_compile_options(http-witness-tests PRIVATE -Wall -Wextra -Wpedantic -Werror)
  add_test(NAME http-witness-controls COMMAND http-witness-tests)
  set_tests_properties(http-witness-controls PROPERTIES TIMEOUT 15)
endif()
