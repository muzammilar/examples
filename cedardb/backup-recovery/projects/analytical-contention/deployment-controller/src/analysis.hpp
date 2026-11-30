#pragma once
#include "cedar.hpp"
namespace cedar::analytical::detail {
double mean(const std::vector<double> &);
int64_t host_rss_bytes(int64_t, const std::string &);
Json measurement_queries(const Json &);
Json trial_summaries(const Json &, bool historical_replay);

void test_statistics(const fs::path &);
} // namespace cedar::analytical::detail
