#pragma once
#include "cedar.hpp"
namespace cedar {
Json build_inputs(const fs::path &);
inline Json volume_identity(const Json &v) {
  return {{"Name", v.at("Name")},
          {"CreatedAt", v.at("CreatedAt")},
          {"Mountpoint", v.at("Mountpoint")},
          {"Driver", v.at("Driver")},
          {"Labels", v.at("Labels")},
          {"Options", v.at("Options")}};
}
} // namespace cedar
