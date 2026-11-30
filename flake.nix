{
  description = "Examples dev shell (Rust, C++, Go and local cluster tools)";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs?ref=nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils, ... }:
    # nixpkgs dropped x86_64-darwin (Intel Macs) in 26.11
    flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ] (system:
      let
        pkgs = import nixpkgs { inherit system; };
      in {
        devShells.default = pkgs.mkShell {
          nativeBuildInputs = with pkgs; [
            # Go
            go
            golangci-lint
            gotools

            # Native example controllers and tests
            cargo
            rustc
            rustfmt
            clippy
            cmake
            llvmPackages_22.clang
            llvmPackages_22.clang-tools
            boost
            lz4
            nlohmann_json
            openssl
            libarchive
            zlib
            pkg-config

            # Kubernetes (kind clusters, operators, Helm charts)
            kind
            kubectl
            kubernetes-helm
            k9s

            # Valkey CLI (valkey-cli)
            valkey

            # Utilities
            jq
            yq-go
            gettext # provides envsubst
            colorized-logs # provides ansi2txt

            # LSPs
            gopls
          ];

          CC = "${pkgs.llvmPackages_22.clang}/bin/clang";
          CXX = "${pkgs.llvmPackages_22.clang}/bin/clang++";

          # Docker is not provided: use Docker Desktop, or Docker Engine on Linux.
          shellHook = ''
            # go install puts binaries in $HOME/go/bin
            export PATH="$PATH:$HOME/go/bin"

            # Loading personal environment files is an explicit user choice.
            if [ "''${EXAMPLES_LOAD_DOTENV:-0}" = 1 ] && [ -f .env ]; then
              set -a; . ./.env; set +a
            fi
          '';
        };
      });
}
