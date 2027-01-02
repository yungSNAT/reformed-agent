{
  description = "Reformed Agent – an AI agent framework in Rust";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, rust-overlay, ... }:
    let
      systems = [ "aarch64-darwin" "aarch64-linux" "x86_64-linux" ]
        ++ nixpkgs.lib.optional (builtins ? currentSystem) builtins.currentSystem;
      forEachSystem = build: nixpkgs.lib.genAttrs systems (system:
        let
          pkgs = import nixpkgs { inherit system; overlays = [ (import rust-overlay) ]; };
          rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
        in { default = build pkgs rustToolchain; });
    in {
      packages = forEachSystem (pkgs: rustToolchain:
        (pkgs.makeRustPlatform {
          cargo = rustToolchain;
          rustc = rustToolchain;
        }).buildRustPackage {
          pname = "reformed-agent";
          version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          cargoBuildFlags = [ "-p" "hermes-cli" "--bin" "reformed" ];
          cargoInstallFlags = [ "--bin" "reformed" ];
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = with pkgs; [ openssl sqlite ];

          meta = {
            description = "Reformed Agent – an AI agent framework";
            homepage = "https://github.com/yungSNAT/reformed-agent";
            license = pkgs.lib.licenses.mit;
            mainProgram = "reformed";
          };
        });

      devShells = forEachSystem (pkgs: rustToolchain: pkgs.mkShell {
        buildInputs = with pkgs; [ rustToolchain rust-analyzer pkg-config openssl sqlite ];
      });
    };
}
