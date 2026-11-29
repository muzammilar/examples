# Native controller dependencies

The repository's pinned Nix shell supplies Clang 21.1.8, CMake 4.4.3,
Boost 1.91.0 and nlohmannJSON 3.12.0. CMake uses their installed package
configurations; no configure-time dependency download is performed.

The implementation was checked against the installed Boost 1.91 headers:
`process/v2/posix/default_launcher.hpp` documents and invokes the
`on_exec_setup` initializer before `exec`; `stdio.hpp` supplies native
file bindings; `process.hpp` owns/reaps the child. Commands use regular-file
captures rather than custom pipe management. `waitid(WNOWAIT)` reserves the
leader PID while its process group is fenced; the Darwin-specific native group
inspection handles XNU's zombie-only-group `EPERM` without accepting arbitrary
permission errors. This is Unix-only supervision, not a cross-platform framework.

Boost.Hash2 `sha2.hpp` supplies SHA-256; the standard `abc` test vector is an
independent regression. nlohmannJSON handles all JSON parsing/serialization.
The workload image manifest matches its unchanged Dockerfile's exact `sha256sum`
input order: Cargo files, Dockerfile, `.dockerignore`, sorted `src/*.rs`.
Additional nested/non-Rust source inputs are rejected until that inventory is
explicitly updated. Do not silently weaken cached-image validation.

References: [Boost.Process](https://www.boost.org/doc/libs/1_91_0/libs/process/),
[Boost.Hash2](https://www.boost.org/doc/libs/1_91_0/libs/hash2/),
[nlohmannJSON](https://json.nlohmann.me/).
