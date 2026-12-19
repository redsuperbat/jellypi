{
  pkgs,
  lib,
  ...
}: {
  system.stateVersion = "26.05";
  networking.hostName = "jellypi";

  # The base SD image enables ZFS; not needed here and slows builds
  boot.supportedFilesystems.zfs = lib.mkForce false;

  # --- Raspberry Pi 4 boot, firmware and video decoding ---
  # nixos-raspberrypi (see flake.nix) provides the Raspberry Pi kernel, which has
  # the Pi 4's hardware decoders: HEVC up to 4Kp60 10-bit (rpi-hevc-dec, V4L2
  # request API) and H.264 up to 1080p (bcm2835-codec, V4L2 M2M). The mainline
  # kernel has neither.
  hardware.raspberry-pi.config.all = {
    dt-overlays.vc4-kms-v3d.enable = true;
    # The 3.5 mm jack; HDMI audio comes from vc4 (see below).
    base-dt-params.audio = {
      enable = true;
      value = lib.mkForce "off";
    };
  };

  # Contiguous memory (CMA) for the decoders and display buffers. The overlay's
  # cma-512 doesn't fit: under U-Boot the initrd and device tree sit just below
  # 512 MB and the firmware's GPU memory at the top of the 1 GB DMA zone, which
  # leaves free gaps of about 450 and 436 MB, and the kernel then falls back to a
  # 32 MB pool (too small for HEVC and GPUI). 400 MB fits the upper gap and is
  # enough for 4K HEVC decode buffers plus 1080p display buffers.
  boot.kernelParams = ["cma=400M"];

  # Install only the Pi 4's firmware files. The full set for every Pi model does
  # not fit the 30 MB FIRMWARE partition of SD cards flashed from the old image.
  boot.loader.raspberry-pi.firmwarePackage = pkgs.runCommand "raspberrypifw-pi4" {} ''
    src=${pkgs.raspberrypifw}/share/raspberrypi/boot
    dst=$out/share/raspberrypi/boot
    mkdir -p $dst
    cp -r $src/overlays $dst/
    cp $src/bootcode.bin $src/bcm2711-*.dtb $src/start4*.elf $src/fixup4*.dat $dst/
  '';

  nixpkgs.overlays = [
    (final: prev: {
      # mpv linked against Raspberry Pi's FFmpeg (prebuilt in the nixos-raspberrypi
      # cache). Its v4l2-request hwaccel is the only way to drive the HEVC decoder,
      # and its v4l2m2m H.264 decoder hands frames over without a copy.
      # Only Wayland output is needed under cage; the rest is trimmed so the Pi
      # has less to build.
      mpv-rpi = (prev.mpv-unwrapped.override {
        ffmpeg = final.rpi.ffmpeg;
        x11Support = false;
        vaapiSupport = false;
        vdpauSupport = false;
        vapoursynthSupport = false;
        sdl2Support = false;
        cacaSupport = false;
        sixelSupport = false;
        openalSupport = false;
        jackaudioSupport = false;
        cddaSupport = false;
        dvdnavSupport = false;
        bluraySupport = false;
        dvbinSupport = false;
      }).overrideAttrs (old: {
        # nixpkgs only links libGL (EGL) when X11 is on. mpv needs EGL to render on
        # the Pi: Mesa's Vulkan driver can't open mpv's output under cage, and the
        # decoders' DRM PRIME frames are imported through EGL.
        buildInputs = old.buildInputs ++ [final.libGL];
      });
      jellyview = final.callPackage ./jellyview/package.nix {
        # The player is passed at runtime (JELLYVIEW_PLAYER below), so rebuilding
        # mpv doesn't rebuild Jellyview.
        mpv = null;
        # GPUI needs a newer Rust than nixpkgs 26.05's (prebuilt, from rust-overlay).
        craneLib = final.crane.overrideToolchain (p: p.rust-bin.stable.latest.minimal);
      };
    })
  ];

  # --- Kiosk: boot straight into Jellyview, nothing else ---
  users.users.tv = {
    isNormalUser = true;
    # video: /dev/video* decoders, /dev/media* and /dev/dma_heap/* buffers
    extraGroups = ["video" "render" "audio" "input"];
  };

  services.cage = {
    enable = true;
    user = "tv";
    program = "${lib.getExe pkgs.jellyview} --fullscreen";
    environment = {
      RUST_LOG = "jellyview=info";
      JELLYVIEW_PLAYER = lib.getExe pkgs.mpv-rpi;
      # Jellyview (GPUI) draws its mouse cursor from a cursor theme; without one
      # it sets none, and after mpv hides the cursor it stays invisible.
      XCURSOR_THEME = "Vanilla-DMZ";
      # Kernel 6.18.65 bug (raspberrypi/linux#7816, fixed in c9052a6, not yet in a
      # release): when cage hands a fullscreen video buffer straight to the
      # display controller, the Pi 4 shows a stale bounce-buffer copy instead
      # (the picture freezes or turns purple after a while). Composite instead.
      # Drop this once the kernel is newer than stable_20261127.
      WLR_SCENE_DISABLE_DIRECT_SCANOUT = "1";
    };
  };
  # No waiting for the network here: Jellyview shows a connecting screen until
  # the server answers.
  # Restart the client if it crashes or is quit
  systemd.services."cage-tty1".serviceConfig = {
    Restart = "always";
    # Mesa 26.1.8's Pi GPU driver (v3d) leaks one sync_file fd per
    # eglSwapBuffers on Wayland, so mpv leaks one per video frame. At the
    # default 1024 that runs out after ~40 s of a 24 fps film and the picture
    # turns purple ("Failed to duplicate dmabuf fd: Too many open files").
    # 524288 lasts ~6 h of video; each movie starts a fresh mpv.
    LimitNOFILE = 524288;
  };
  # The kiosk owns tty1. Without this, `nixos-rebuild switch` starts the login
  # prompt there (as getty@tty1, or as autovt@tty1 via logind), which stops the
  # kiosk: the two conflict.
  systemd.services."getty@tty1".enable = false;
  systemd.services."autovt@tty1".enable = false;

  hardware.graphics.enable = true;
  fonts.enableDefaultPackages = true; # GPUI renders text with fontconfig fonts

  # Headroom for the 4 GB Pi, e.g. when building Jellyview (Rust) on it.
  zramSwap.enable = true;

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
  # The vc4 KMS driver exposes /dev/cec0; let the tv user open it.
  # Debugging over SSH: `jellyview --check-hwdec`, `v4l2-ctl --list-devices`,
  # `cec-ctl -d /dev/cec0 --monitor`.
  environment.systemPackages = [
    pkgs.jellyview
    pkgs.mpv-rpi
    pkgs.vanilla-dmz # cursor theme, see XCURSOR_THEME above
    pkgs.libcec
    pkgs.v4l-utils
  ];
  services.udev.extraRules = ''
    KERNEL=="cec[0-9]*", GROUP="video", MODE="0660"
    # The kernel also turns the TV remote's buttons into key presses on a
    # keyboard named vc4-hdmi-0/1. Jellyview reads CEC itself, so hide that
    # keyboard from the compositor, or every button counts twice.
    ACTION=="add|change", SUBSYSTEM=="input", ATTRS{name}=="vc4-hdmi-[01]", ENV{LIBINPUT_IGNORE_DEVICE}="1"
  '';

  # --- Network & admin ---
  hardware.enableRedistributableFirmware = true; # Pi 4 Wi-Fi (brcmfmac) firmware

  # Wi-Fi name and password live on the Pi, not in git. /etc/jellypi/wifi.env:
  #   WIFI_SSID="MyNetwork"
  #   WIFI_PSK="hunter2"
  # Raspberry Pi Imager's Customisation step writes it (see jellypi-preseed below).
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
  # Jellyview finds Jellyfin servers by broadcasting to UDP port 7359. Their
  # answers come from another address than the broadcast went to, so the
  # firewall's connection tracking doesn't let them in by itself.
  networking.firewall.extraCommands = ''
    iptables -A nixos-fw -p udp --sport 7359 -j nixos-fw-accept
  '';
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

  # The SSH keys aren't in this config (the SD image is public): sshd reads them
  # for admin from authorized_keys on the FIRMWARE partition, which shows up as
  # a drive when the card is plugged into a computer. Edits apply at next login.
  users.users.admin = {
    isNormalUser = true;
    extraGroups = ["wheel" "networkmanager"];
  };
  users.allowNoPasswordLogin = true; # NixOS can't see the keys on FIRMWARE
  services.openssh.authorizedKeysCommand = "/etc/ssh/jellypi-authorized-keys %u";
  # A real file, not a store symlink: sshd refuses commands under the
  # group-writable /nix/store.
  environment.etc."ssh/jellypi-authorized-keys" = {
    mode = "0555";
    text = ''
      #!${pkgs.bash}/bin/bash
      # Runs as nobody; the FAT partition is world-readable. Strips Windows line ends.
      [ "$1" = admin ] && [ -r /boot/firmware/authorized_keys ] &&
        ${pkgs.coreutils}/bin/tr -d '\r' < /boot/firmware/authorized_keys
      exit 0
    '';
  };
  sdImage.populateFirmwareCommands = lib.mkAfter ("\n" + ''
    cat > ./firmware/authorized_keys <<'KEYS'
    # SSH public keys allowed to log in as admin@jellypi.local, one per line,
    # e.g. the contents of ~/.ssh/id_ed25519.pub. Lines starting with # are ignored.
    KEYS
  '');
  security.sudo.wheelNeedsPassword = false;

  # Wi-Fi and SSH keys from Raspberry Pi Imager's Customisation step, which it
  # writes to rpi-preseed.toml on FIRMWARE when flashing from the manifest that
  # CI publishes (.github/workflows/sd-image.yml). Applied once, at first boot.
  systemd.services.jellypi-preseed = {
    description = "Apply Raspberry Pi Imager settings from the FIRMWARE partition";
    wantedBy = ["multi-user.target"];
    before = ["NetworkManager-ensure-profiles.service"];
    unitConfig.RequiresMountsFor = "/boot/firmware";
    serviceConfig = {
      Type = "oneshot";
      ExecStart = lib.getExe (pkgs.writeShellApplication {
        name = "jellypi-preseed";
        runtimeInputs = [pkgs.yq-go pkgs.jq];
        text = builtins.readFile ./preseed.sh;
      });
    };
  };

  # No passwords anywhere: tv is auto-logged in by cage, admin is SSH-key only.
  # Accounts come only from this config (drops the stock image's nixos user).
  users.mutableUsers = false;

  nix.settings = {
    experimental-features = ["nix-command" "flakes"];
    trusted-users = ["admin"]; # allows nixos-rebuild --target-host
    # Prebuilt Raspberry Pi kernel and FFmpeg, and Jellyview and mpv built by
    # GitHub Actions (.github/workflows/build.yml), so the Pi doesn't compile them.
    extra-substituters = [
      "https://nixos-raspberrypi.cachix.org"
      "https://github.com/redsuperbat/jellypi/releases/download/nix-cache"
    ];
    extra-trusted-public-keys = [
      "nixos-raspberrypi.cachix.org-1:4iMO9LXa8BqhU+Rpg6LQKiGa2lsNh/j2oiYLNOQ5sPI="
      "jellypi-github-1:ejbt6Qaupc2+1geFpfqxGb4TD0VGC5sYPpCVJZjGC0c="
    ];
  };

  # SD cards wear out: keep logs in RAM and trim old generations
  services.journald.extraConfig = "Storage=volatile";
  nix.gc = {
    automatic = true;
    options = "--delete-older-than 14d";
  };
}
