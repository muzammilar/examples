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
  nativeBuildInputs = [ pkgs.cmake pkgs.binutils pkgs.openssh ];
  buildInputs = [ pkgs.boost pkgs.nlohmann_json pkgs.openssl ];
  configurePhase = ''
    runHook preConfigure
    cmake -S vm-boot -B .build/vm-boot -DCMAKE_BUILD_TYPE=Release -DBUILD_TESTING=ON
    runHook postConfigure
  '';
  buildPhase = ''
    runHook preBuild
    cmake --build .build/vm-boot --parallel 1
    runHook postBuild
  '';
  checkPhase = ''
    runHook preCheck
    ctest --test-dir .build/vm-boot --output-on-failure --no-tests=error
    runHook postCheck
  '';
  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    cp .build/vm-boot/ducklab-vm-boot "$out/bin/ducklab-vm-boot"
    cp .build/vm-boot/host-control/recovery-audit/ducklab-history "$out/bin/ducklab-history"
    runHook postInstall
  '';
  postFixup = ''
    for executable in ducklab-vm-boot ducklab-history; do
      LC_ALL=C readelf -h -l -d "$out/bin/$executable" > elf-inspection.txt
      grep -Eq 'Class:[[:space:]]+ELF64$' elf-inspection.txt
      grep -Eq 'Machine:[[:space:]]+AArch64$' elf-inspection.txt
      cat elf-inspection.txt
    done
  '';
  doCheck = true;
  meta.platforms = [ "aarch64-linux" ];
}
