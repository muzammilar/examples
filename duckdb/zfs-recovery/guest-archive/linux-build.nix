# Optional Linux guest helper only; no caller, image or VM lifecycle activation.
let
  pins = builtins.fetchTarball {
    url = "https://github.com/NixOS/nixpkgs/archive/a7868a727837f3c09cee2ce0ca671c76b1589fed.tar.gz";
    sha256 = "sha256-KgItSKML8Xvte0B7/uGnBDsYzSnnKHcOaiUbgWBXLXw=";
  };
  pkgs = import pins { system = "aarch64-linux"; };
  binary = pkgs.fetchurl {
    url = "https://github.com/duckdb/duckdb/releases/download/v1.5.5/libduckdb-linux-arm64.zip";
    sha256 = "abe4f6f005ee0b448a058322f4263584b4bd1b6faf7ab4637b79eeaf978f8e9c";
  };
  gnu = pkgs.stdenv.cc.cc.lib;
  helperSource = pkgs.lib.fileset.toSource {
    root = ./.;
    fileset = pkgs.lib.fileset.unions [
      ./CMakeLists.txt
      ./archive.cpp
      ./archive.hpp
      ./main.cpp
      ./tests.cpp
    ];
  };
in
pkgs.llvmPackages_22.stdenv.mkDerivation {
  pname = "ducklab-guest-archive";
  version = "0.1.0";
  src = helperSource;
  nativeBuildInputs = [ pkgs.cmake pkgs.binutils pkgs.unzip pkgs.patchelf ];
  buildInputs = [ pkgs.nlohmann_json gnu ];
  configurePhase = ''
    runHook preConfigure
    unzip -q ${binary} -d "$PWD/vendor"
    patchelf --set-soname libduckdb.so \
      --set-rpath "${gnu}/lib:${pkgs.glibc}/lib" "$PWD/vendor/libduckdb.so"
    cmake -S . -B build -DCMAKE_BUILD_TYPE=Release -DBUILD_TESTING=ON \
      "-DDUCKDB_INCLUDE_DIR=$PWD/vendor" "-DDUCKDB_LIBRARY=$PWD/vendor/libduckdb.so"
    runHook postConfigure
  '';
  buildPhase = ''
    runHook preBuild
    cmake --build build --parallel 1
    runHook postBuild
  '';
  checkPhase = ''
    runHook preCheck
    ctest --test-dir build --output-on-failure --no-tests=error
    runHook postCheck
  '';
  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin" "$out/lib"
    cp build/ducklab-archive "$out/bin/"
    cp vendor/libduckdb.so "$out/lib/"
    # Keep compiler runtime store paths, replacing the temporary vendor directory.
    runtime_rpath=$(patchelf --print-rpath "$out/bin/ducklab-archive" \
      | tr ':' '\n' | sed -n '\|^/nix/store/|p' | paste -sd :)
    test -n "$runtime_rpath" || { echo 'Missing compiler runtime RPATH' >&2; exit 1; }
    patchelf --set-rpath "$out/lib:$runtime_rpath" "$out/bin/ducklab-archive"
    runHook postInstall
  '';
  postFixup = ''
    LC_ALL=C readelf -h -l -d "$out/bin/ducklab-archive" "$out/lib/libduckdb.so" > "$out/elf.txt"
    grep -q AArch64 "$out/elf.txt"
    if grep -q '/nix/var/nix/builds/' "$out/elf.txt"; then
      echo 'Guest helper retains a build-time runtime path' >&2
      exit 1
    fi
  '';
  doCheck = true;
  meta.platforms = [ "aarch64-linux" ];
}
