{
  description = "jellyview - a desktop Jellyfin viewer built with GPUI";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Builds the dependencies separately, so they're cached.
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      rust-overlay,
      crane,
    }:
    # x86_64/aarch64 Linux (incl. Raspberry Pi 4/5 on a 64-bit OS) and macOS.
    flake-utils.lib.eachSystem
      [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ]
      (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          inherit (pkgs) lib stdenv;

          # GPUI tracks the latest stable Rust.
          rustToolchain = pkgs.rust-bin.stable.latest.default.override {
            extensions = [
              "rust-src"
              "rust-analyzer"
              "clippy"
              "rustfmt"
            ];
          };

          craneLib = (crane.mkLib pkgs).overrideToolchain rustToolchain;

          # mpv is the external video/audio player jellyview launches.
          player = pkgs.mpv;

          jellyview = pkgs.callPackage ./package.nix {
            inherit craneLib;
            mpv = player;
          };
        in
        {
          packages.default = jellyview;

          apps.default = flake-utils.lib.mkApp { drv = self.packages.${system}.default; };

          devShells.default = pkgs.mkShell {
            inputsFrom = [ jellyview ];

            packages = [
              rustToolchain
              player
              pkgs.cargo-watch
            ];

            env = {
              RUST_SRC_PATH = "${rustToolchain}/lib/rustlib/src/rust/library";
              RUST_LOG = "jellyview=info,gpui=warn";
              JELLYVIEW_MPV = "${player}/bin/mpv";
            }
            // lib.optionalAttrs stdenv.hostPlatform.isLinux {
              # wgpu and xkbcommon dlopen() these at runtime.
              LD_LIBRARY_PATH = lib.makeLibraryPath jellyview.runtimeLibs;
            };
          };

          formatter = pkgs.nixfmt-rfc-style;
        }
      );
}
