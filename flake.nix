{
  description = "rusuna: a GraphQL-to-SQL compiler and server library";
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    leanfran = {
      url = "github:conao3/lean-leanfran";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    leankeel = {
      url = "github:conao3/rust-leankeel";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };
  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "x86_64-linux"
        "aarch64-darwin"
      ];
      imports = [ inputs.treefmt-nix.flakeModule ];
      perSystem =
        { pkgs, system, ... }:
        let
          leanfran = inputs.leanfran.packages.${system}.leanfran;
          cargo-leanfran = inputs.leanfran.packages.${system}.cargo-leanfran.overrideAttrs {
            doCheck = false;
          };
          leanVersion = pkgs.lib.removePrefix "leanprover/lean4:v" (
            pkgs.lib.trim (builtins.readFile ./lean-toolchain)
          );
          lean =
            assert pkgs.lib.assertMsg (
              pkgs.lean4.version == leanVersion
            ) "nixpkgs has Lean ${pkgs.lean4.version}, but lean-toolchain pins ${leanVersion}";
            pkgs.lean4;
        in
        {
          treefmt = {
            projectRootFile = "flake.nix";
            programs.nixfmt.enable = true;
            programs.rustfmt.enable = true;
            programs.shfmt.enable = true;
          };
          devShells.default = pkgs.mkShell {
            packages = [
              pkgs.cargo
              pkgs.rustc
              pkgs.clippy
              pkgs.rustfmt
              pkgs.rust-analyzer
              pkgs.cargo-deny
              lean
              pkgs.gnumake
              (pkgs.lib.getBin pkgs.postgresql_17)
              leanfran
              cargo-leanfran
              (inputs.leankeel.packages.${system}.default.overrideAttrs { doCheck = false; })
            ];
            LEANFRAN_CLI = "${leanfran}/bin/leanfran";
          };
          devShells.deny = pkgs.mkShellNoCC {
            packages = [
              pkgs.cargo
              pkgs.cargo-deny
              pkgs.gnumake
            ];
          };
          packages.default = pkgs.rustPlatform.buildRustPackage {
            pname = "rusuna";
            version = "0.8.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            cargoBuildFlags = [
              "-p"
              "rusuna-cli"
            ];
            doCheck = false;
            dontCargoUseSystemLibs = true;
            LEANFRAN_OFFLINE = "1";
            meta.mainProgram = "rusuna";
            meta.license = pkgs.lib.licenses.asl20;
          };
        };
    };
}
