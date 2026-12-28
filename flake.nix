{
  description = "wasmo - stateful in-process AWS mock for every language, powered by a single WebAssembly module";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{ flake-parts, nixpkgs, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];

      perSystem =
        { system, ... }:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [
              inputs.rust-overlay.overlays.default
              # nixpkgs-unstable before the cargo 1.100 build layout fix for
              # wasmtime (NixOS/nixpkgs#607985).
              (final: prev: {
                wasmtime = prev.wasmtime.overrideAttrs (old: {
                  postInstall =
                    builtins.replaceStrings
                      [ "wasmtime-c-api-impl-*/out/include" ]
                      [ "wasmtime-c-api-impl/*/out/include" ]
                      old.postInstall;
                });
              })
            ];
          };
          inherit (pkgs) lib;

          # `rust-toolchain.toml` is the only place that names the Rust version.
          rust = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = rust;
            rustc = rust;
          };

          crateArgs = {
            version = lib.trim (builtins.readFile ./VERSION);
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./Cargo.lock
                ./Cargo.toml
                ./crates
                ./parity
                ./rustfmt.toml
                ./vendor
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;
          };

          wasmo-wasm = rustPlatform.buildRustPackage (
            crateArgs
            // {
              pname = "wasmo-wasm";
              buildPhase = ''
                runHook preBuild
                cargo build --release --offline --target wasm32-unknown-unknown -p wasmo-wasm
                runHook postBuild
              '';
              installPhase = ''
                runHook preInstall
                install -Dm644 target/wasm32-unknown-unknown/release/wasmo_wasm.wasm $out/lib/wasmo.wasm
                runHook postInstall
              '';
              # The module runs only under a host, so `checks.rust` tests the crates natively.
              doCheck = false;
              dontFixup = true;
              meta = {
                description = "The WebAssembly module every wasmo adapter embeds";
                homepage = "https://github.com/conao3/wasm-wasmo";
                license = lib.licenses.asl20;
              };
            }
          );

          checks = {
            inherit wasmo-wasm;

            rust = rustPlatform.buildRustPackage (
              crateArgs
              // {
                pname = "wasmo-rust-checks";
                WASMO_WASM = "${wasmo-wasm}/lib/wasmo.wasm";
                buildPhase = ''
                  runHook preBuild
                  cargo fmt --all -- --check
                  cargo clippy --workspace --all-targets --offline -- -D warnings
                  runHook postBuild
                '';
                checkPhase = ''
                  runHook preCheck
                  cargo test --workspace --offline
                  runHook postCheck
                '';
                installPhase = "touch $out";
                dontFixup = true;
              }
            );

            formal =
              pkgs.runCommand "wasmo-formal"
                {
                  nativeBuildInputs = [ pkgs.lean4 ];
                  src = lib.fileset.toSource {
                    root = ./formal;
                    fileset = lib.fileset.fileFilter (f: f.name != ".lake") ./formal;
                  };
                }
                ''
                  cp -r $src formal
                  chmod -R u+w formal
                  cd formal
                  HOME=$TMPDIR lake build --wfail
                  touch $out
                '';
          };
        in
        {
          formatter = pkgs.nixfmt;

          packages = {
            inherit wasmo-wasm;
            default = wasmo-wasm;
          };

          inherit checks;

          devShells.default = pkgs.mkShell {
            packages = [
              rust
              pkgs.cargo-deny
              pkgs.go
              pkgs.nodejs
              pkgs.bun
              pkgs.wabt
              pkgs.gnumake
              pkgs.jq
              pkgs.actionlint
              pkgs.shellcheck
              pkgs.zip
              pkgs.unzip
              pkgs.jdk17
              pkgs.maven
              pkgs.dotnet-sdk_8
              (pkgs.python3.withPackages (ps: [
                ps.boto3
                ps.build
                ps.hatchling
                ps.pytest
                ps.wasmtime
              ]))
              pkgs.ruff
              pkgs.uv
              pkgs.ruby
              pkgs.bundler
              pkgs.libffi
              pkgs.pkg-config
              pkgs.lean4
            ];
            LANG = "C.UTF-8";
            DOTNET_CLI_TELEMETRY_OPTOUT = "1";
            DOTNET_NOLOGO = "1";
          };
        };
    };
}
