# jellypi

A NixOS appliance for the Raspberry Pi 4 that boots straight into [Jellyview](jellyview/), a
Jellyfin client that plays through mpv. Video is decoded on the Pi's hardware decoders; the server
always sends the original file and never transcodes.

- **OS:** NixOS via [nixos-raspberrypi](https://github.com/nvmd/nixos-raspberrypi), with the
  Raspberry Pi kernel and FFmpeg fork (needed for the hardware decoders)
- **Display:** `cage` Wayland kiosk running `jellyview --fullscreen`
- **Remote:** the TV remote over HDMI-CEC
- **Audio:** PipeWire over HDMI

HEVC (up to 4Kp60 10-bit) and H.264 (up to 1080p) are decoded in hardware. AV1, VP9 and the rest
are decoded on the CPU, which manages 1080p at best. Check what was detected with
`jellyview --check-hwdec` on the Pi.

## Install

1. Download
   [`jellypi.img.zst`](https://github.com/redsuperbat/jellypi/releases/download/sd-image/jellypi.img.zst),
   which CI builds from `main` (or build it with `nix build .#sdImage` on an aarch64-linux
   builder), and flash it with Raspberry Pi Imager.
2. Optional, for SSH: plug the card back into your computer, open the `FIRMWARE` drive and add
   your public key (e.g. `~/.ssh/id_ed25519.pub`) to `authorized_keys`. It lets you log in as
   `admin@jellypi.local`; the image itself trusts no keys.
3. Boot the Pi on Ethernet and, on the TV, enter the server URL, username and password.

## Update

```sh
./deploy.fish          # build on the Pi and switch
./deploy.fish boot     # activate on next reboot
```

Push to `main` first and let the **Build for the Pi** workflow finish (`gh run watch`). It builds
Jellyview and mpv on GitHub's ARM runners and publishes them as a signed Nix binary cache in the
`nix-cache` release, so the Pi downloads them instead of compiling for ~35 minutes. The signing key
is the `NIX_SIGNING_KEY` repository secret; its public key is in `flake.nix`, `configuration.nix`
and the workflow.

## Notes

- **Remote:** some TVs only forward remote keys over CEC after you pick the device in their
  input menu (on TCL: Option → T-Link → Setup → Guide menu). Unmapped keys are logged:
  `journalctl -u cage-tty1 | grep "TV remote"`.
- **Wi-Fi:** the `home-wifi` profile reads `WIFI_SSID` and `WIFI_PSK` from
  `/etc/jellypi/wifi.env` on the Pi. Keep that file out of git.
