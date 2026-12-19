{
  pkgs,
  lib,
  ...
}: {
  system.stateVersion = "26.05";
  networking.hostName = "jellypi";

  # The base SD image enables ZFS; not needed here and slows builds
  boot.supportedFilesystems.zfs = lib.mkForce false;

  # --- Kiosk: boot straight into a Jellyfin client, nothing else ---
  # Fladder's video player links the unfree MDK SDK.
  nixpkgs.config.allowUnfreePredicate = pkg: builtins.elem (lib.getName pkg) ["mdk-sdk"];
  users.users.tv = {
    isNormalUser = true;
    extraGroups = ["video" "audio" "input"];
  };

  services.cage = {
    enable = true;
    user = "tv";
    # Alternatives: "${lib.getExe pkgs.jellyfin-desktop} --tv --fullscreen" (official
    # web UI, built-in CEC remote support, but CPU-heavy on a Pi 4)
    program = lib.getExe pkgs.fladder;
  };
  # Restart the client if it crashes or is quit
  systemd.services."cage-tty1".serviceConfig.Restart = "always";

  hardware.graphics.enable = true;

  # HDMI audio. Drop the 3.5 mm jack driver, otherwise WirePlumber picks it as
  # the default sink over HDMI. Full volume: the TV remote controls loudness.
  boot.blacklistedKernelModules = ["snd_bcm2835"];
  security.rtkit.enable = true; # realtime priority for PipeWire, fewer dropouts
  services.pipewire = {
    enable = true;
    alsa.enable = true;
    pulse.enable = true;
    wireplumber.extraConfig."51-jellypi-volume" = {
      "wireplumber.settings"."device.routes.default-sink-volume" = 1.0;
    };
  };

  # --- TV remote over HDMI-CEC ---
  # jellyfin-desktop is built with libcec input. The vc4 KMS driver exposes
  # /dev/cec0; let the tv user open it. libcec/v4l-utils are for debugging.
  environment.systemPackages = [pkgs.libcec pkgs.v4l-utils];
  services.udev.extraRules = ''
    KERNEL=="cec[0-9]*", GROUP="video", MODE="0660"
  '';

  # --- Network & admin ---
  hardware.enableRedistributableFirmware = true; # Pi 4 Wi-Fi (brcmfmac) firmware

  # Wi-Fi name and password live on the Pi, not in git. /etc/jellypi/wifi.env:
  #   WIFI_SSID="MyNetwork"
  #   WIFI_PSK="hunter2"
  networking.networkmanager = {
    enable = true;
    ensureProfiles = {
      environmentFiles = ["/etc/jellypi/wifi.env"];
      profiles.home-wifi = {
        connection = {
          id = "home-wifi";
          type = "wifi";
          autoconnect = true;
        };
        wifi = {
          mode = "infrastructure";
          ssid = "$WIFI_SSID";
        };
        wifi-security = {
          key-mgmt = "wpa-psk";
          psk = "$WIFI_PSK";
        };
        ipv4.method = "auto";
        ipv6.method = "auto";
      };
    };
  };
  # Keep the Wi-Fi from power-saving, which causes playback stutter
  networking.networkmanager.wifi.powersave = false;
  services.avahi = {
    enable = true;
    nssmdns4 = true;
    publish = {
      enable = true;
      addresses = true;
    };
  }; # reachable as jellypi.local

  services.openssh = {
    enable = true;
    settings = {
      PasswordAuthentication = false;
      PermitRootLogin = "no";
    };
  };

  users.users.max = {
    isNormalUser = true;
    extraGroups = ["wheel" "networkmanager"];
    openssh.authorizedKeys.keys = [
      "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEECNLPP3T+IAXl/TKrcgmJj3z91KhqwVfICPqntEBZJ max.netterberg@gmail.com"
      "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOxAEttPxZCweg+8fc3qj2cyKEYufoFz/J5rD9zBiFFI maxnetterberg@Maxs-MacBook-Pro.local"
    ];
  };
  security.sudo.wheelNeedsPassword = false;

  # No passwords anywhere: tv is auto-logged in by cage, max is SSH-key only.
  # Accounts come only from this config (drops the stock image's nixos user).
  users.mutableUsers = false;

  nix.settings = {
    experimental-features = ["nix-command" "flakes"];
    trusted-users = ["max"]; # allows nixos-rebuild --target-host from the Mac
  };

  # SD cards wear out: keep logs in RAM and trim old generations
  services.journald.extraConfig = "Storage=volatile";
  nix.gc = {
    automatic = true;
    options = "--delete-older-than 14d";
  };
}
