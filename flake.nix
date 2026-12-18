{
  description = "jellypi: a Raspberry Pi that boots straight into Jellyfin";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-26.05";
  };

  outputs = {
    self,
    nixpkgs,
    ...
  }: {
    nixosConfigurations.jellypi = nixpkgs.lib.nixosSystem {
      system = "aarch64-linux";
      modules = [
        # Generic aarch64 SD image with the mainline kernel: fully cached, unlike
        # nixos-hardware's linux-rpi (hours to compile on a 2 GB Pi 4). Mainline
        # has HDMI-CEC and KMS but no hardware H.264/HEVC decoding.
        "${nixpkgs}/nixos/modules/installer/sd-card/sd-image-aarch64.nix"
        ./configuration.nix
      ];
    };

    # nix build .#sdImage  (needs an aarch64-linux builder)
    packages.aarch64-linux.sdImage =
      self.nixosConfigurations.jellypi.config.system.build.sdImage;
  };
}
