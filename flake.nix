{
  description = "UnifyZip archive normalization utility";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      cargoPackage = (lib.importTOML ./Cargo.toml).package;
      environments = lib.genAttrs systems (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
        in
        {
          package = rustPlatform.buildRustPackage {
            pname = cargoPackage.name;
            inherit (cargoPackage) version;

            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./src
                ./tests
                ./unify_zip.ini
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;

            meta = {
              inherit (cargoPackage) description;
              license = lib.licenses.mit;
              mainProgram = cargoPackage.name;
            };
          };

          devShell = pkgs.mkShell {
            packages = [ toolchain ];
          };
        }
      );
    in
    {
      packages = lib.mapAttrs (_: environment: { default = environment.package; }) environments;
      devShells = lib.mapAttrs (_: environment: { default = environment.devShell; }) environments;
    };
}
