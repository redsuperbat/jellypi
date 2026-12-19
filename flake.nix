{
  description = "jellypi: a Raspberry Pi 4 that boots straight into Jellyview";

  # Prebuilt Raspberry Pi kernel, firmware and FFmpeg. Without this cache the
  # kernel compiles on the Pi for hours.
  nixConfig = {
    extra-substituters = ["https://nixos-raspberrypi.cachix.org"];
    extra-trusted-public-keys = [
      "nixos-raspberrypi.cachix.org-1:4iMO9LXa8BqhU+Rpg6LQKiGa2lsNh/j2oiYLNOQ5sPI="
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
  };

  outputs = {
    self,
    nixos-raspberrypi,
    rust-overlay,
    ...
  }: {
    nixosConfigurations.jellypi = nixos-raspberrypi.lib.nixosSystem {
      modules = [
        nixos-raspberrypi.nixosModules.raspberry-pi-4.base
        # SD image layout (FIRMWARE + NIXOS_SD). Also mounts FIRMWARE at
        # /boot/firmware so config.txt and the firmware can be updated.
        nixos-raspberrypi.nixosModules.sd-image
        {nixpkgs.overlays = [rust-overlay.overlays.default];}
        ./configuration.nix
      ];
    };

    # nix build .#sdImage  (needs an aarch64-linux builder, e.g. the Pi itself)
    packages.aarch64-linux = {
      sdImage = self.nixosConfigurations.jellypi.config.system.build.sdImage;
      inherit (self.nixosConfigurations.jellypi.pkgs) jellyview mpv-rpi;
    };
  };
}
