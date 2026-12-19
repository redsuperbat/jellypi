{
  description = "jellypi: a Raspberry Pi 4 that boots straight into Jellyview";

  # Prebuilt Raspberry Pi kernel, firmware and FFmpeg (without it the kernel
  # compiles on the Pi for hours), and Jellyview and mpv as built by GitHub
  # Actions (.github/workflows/build.yml). The Pi has both in its nix.conf too.
  nixConfig = {
    extra-substituters = [
      "https://nixos-raspberrypi.cachix.org"
      "https://github.com/redsuperbat/jellypi/releases/download/nix-cache"
    ];
    extra-trusted-public-keys = [
      "nixos-raspberrypi.cachix.org-1:4iMO9LXa8BqhU+Rpg6LQKiGa2lsNh/j2oiYLNOQ5sPI="
      "jellypi-github-1:ejbt6Qaupc2+1geFpfqxGb4TD0VGC5sYPpCVJZjGC0c="
    ];
  };

  inputs = {
    # Raspberry Pi kernel (with the HEVC and H.264 hardware decoders), firmware,
    # config.txt management and Raspberry Pi's FFmpeg.
    nixos-raspberrypi.url = "github:nvmd/nixos-raspberrypi/main";
    # Must be nixos-raspberrypi's own nixpkgs, or its binary cache misses.
    nixpkgs.follows = "nixos-raspberrypi/nixpkgs";
    # GPUI (Jellyview's UI toolkit) needs a newer Rust than nixpkgs 26.05 ships.
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Builds Jellyview's dependencies separately, so they're cached.
    # v0.23 is the last crane release that supports nixpkgs 26.05.
    crane.url = "github:ipetkov/crane/v0.23.4";
  };

  outputs = {
    self,
    nixos-raspberrypi,
    rust-overlay,
    crane,
    ...
  }: {
    nixosConfigurations.jellypi = nixos-raspberrypi.lib.nixosSystem {
      modules = [
        nixos-raspberrypi.nixosModules.raspberry-pi-4.base
        # SD image layout (FIRMWARE + NIXOS_SD). Also mounts FIRMWARE at
        # /boot/firmware so config.txt and the firmware can be updated.
        nixos-raspberrypi.nixosModules.sd-image
        {
          nixpkgs.overlays = [
            rust-overlay.overlays.default
            (final: _: {crane = crane.mkLib final;})
          ];
        }
        ./configuration.nix
      ];
    };

    # nix build .#sdImage  (needs an aarch64-linux builder, e.g. the Pi itself)
    packages.aarch64-linux = let
      inherit (self.nixosConfigurations.jellypi) pkgs;
    in {
      sdImage = self.nixosConfigurations.jellypi.config.system.build.sdImage;
      inherit (pkgs) jellyview mpv-rpi;
      # Jellyview's compiled dependencies; CI caches them with the rest.
      jellyview-deps = pkgs.jellyview.cargoArtifacts;
    };
  };
}
