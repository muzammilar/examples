# Evaluate/build inside the Linux Docker builder. The source is limited to this
# example's three native components; journals, disks and host artifacts are absent.
{ system ? "aarch64-linux" }:
let
  source = builtins.fetchTarball {
    url = "https://github.com/NixOS/nixpkgs/archive/a7868a727837f3c09cee2ce0ca671c76b1589fed.tar.gz";
    sha256 = "sha256-KgItSKML8Xvte0B7/uGnBDsYzSnnKHcOaiUbgWBXLXw=";
  };
  pkgs = import source { inherit system; };
  exampleSource = pkgs.lib.fileset.toSource {
    root = ../.;
    fileset = pkgs.lib.fileset.unions [ ./. ../host-control ../recovery-audit ];
  };
in
pkgs.llvmPackages_22.stdenv.mkDerivation {
  pname = "ducklab-vm-boot";
  version = "0.1.0";
  src = exampleSource;
  nativeBuildInputs = [ pkgs.cmake ];
  buildInputs = [ pkgs.nlohmann_json pkgs.openssl ];
  configurePhase = ''
    runHook preConfigure
    cmake -S vm-boot -B build -DCMAKE_BUILD_TYPE=Release -DBUILD_TESTING=OFF
    runHook postConfigure
  '';
  buildPhase = ''
    runHook preBuild
    cmake --build build --target ducklab-vm-boot --parallel 1
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    cp build/ducklab-vm-boot "$out/bin/ducklab-vm-boot"
    runHook postInstall
  '';
  doCheck = false; # Linux VM execution and runtime qualification are separate gates.
  meta.platforms = [ "aarch64-linux" ];
}
