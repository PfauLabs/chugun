{
  description = "chugun — one Rust build for all your git worktrees";

  nixConfig = {
    extra-substituters = [ "https://pfaulabs.cachix.org" ];
    extra-trusted-public-keys = [
      "pfaulabs.cachix.org-1:hvoz5TibQUn3DroaF54+aqVVPEJTLpgsQpzAb5niPQo="
    ];
  };

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = inputs@{ flake-parts, nixpkgs, rust-overlay, ... }:
    let
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
      version = cargoToml.workspace.package.version;

      mkChugun = pkgs:
        let
          rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = rustToolchain;
            rustc = rustToolchain;
          };
        in
        rustPlatform.buildRustPackage {
          pname = "chugun";
          inherit version;

          src = pkgs.lib.cleanSourceWith {
            src = ./.;
            filter = path: type:
              let
                base = baseNameOf path;
              in
              !(base == "target" || base == "dist" || base == ".git")
              && pkgs.lib.cleanSourceFilter path type;
          };

          cargoLock.lockFile = ./Cargo.lock;
          cargoBuildFlags = [ "-p" "chugun" ];

          buildInputs = pkgs.lib.optionals pkgs.stdenv.isDarwin [ pkgs.libiconv ];

          # Full integration tests run cargo/rustc and macOS sandbox checks in CI; keep
          # the package build fast and verify the binary via `checks.smoke`.
          doCheck = false;

          meta = {
            description = "One Rust build for all your git worktrees";
            homepage = "https://github.com/PfauLabs/chugun";
            license = with pkgs.lib.licenses; [ mit asl20 ];
            mainProgram = "chugun";
            platforms = pkgs.lib.platforms.unix;
          };
        };
    in
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];

      flake.overlays.default = final: _prev:
        let
          pkgsWithRust = import nixpkgs {
            system = final.stdenv.hostPlatform.system;
            overlays = [ (import rust-overlay) ];
          };
        in
        {
          chugun = mkChugun pkgsWithRust;
        };

      perSystem = { system, ... }:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ (import rust-overlay) ];
          };
          rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          chugun = mkChugun pkgs;
        in
        {
          packages = {
            inherit chugun;
            default = chugun;
          };

          apps = {
            chugun = {
              type = "app";
              program = "${chugun}/bin/chugun";
            };
            default = {
              type = "app";
              program = "${chugun}/bin/chugun";
            };
          };

          devShells.default = pkgs.mkShell {
            packages = [
              rustToolchain
              pkgs.just
            ];
          };

          checks.smoke = pkgs.runCommand "chugun-nix-smoke" {
            nativeBuildInputs = [ chugun ];
          } ''
            set -euo pipefail
            actual="$(chugun --version)"
            test "$actual" = "chugun ${version}"
            chugun help > /dev/null
            touch "$out"
          '';
        };
    };
}
