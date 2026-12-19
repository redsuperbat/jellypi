<p align="center">
  <img src="logo/jellypi-256.png" alt="JellyPi logo" width="160">
</p>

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
   [`jellypi.rpi-imager-manifest`](https://github.com/redsuperbat/jellypi/releases/download/sd-image/jellypi.rpi-imager-manifest)
   and open it in Raspberry Pi Imager (2.1 or newer): **App Options → Content Repository → Edit →
   Use custom file**. Or start Imager with it:

   ```sh
   /Applications/Raspberry\ Pi\ Imager.app/Contents/MacOS/rpi-imager \
     --repo https://github.com/redsuperbat/jellypi/releases/download/sd-image/jellypi.rpi-imager-manifest
   ```

2. Pick **Raspberry Pi 4** and **JellyPi**, then the card. Under **Customisation**, add your Wi-Fi
   and, for SSH, your public key (e.g. `~/.ssh/id_ed25519.pub`). It lets you log in as
   `admin@jellypi.local`; the image itself trusts no keys. Hostname, user, password and locale
   are ignored. At first boot the Pi applies the settings and deletes the file Imager wrote them
   to, `rpi-preseed.toml` on the card's `FIRMWARE` drive.
3. Boot the Pi and, on the TV, enter the server URL, username and password.

The manifest lists [`jellypi.img.zst`](https://github.com/redsuperbat/jellypi/releases/download/sd-image/jellypi.img.zst),
which CI builds from `main` (or build it with `nix build .#sdImage` on an aarch64-linux builder).
Flashed some other way, there is no customisation: boot on Ethernet, and add SSH keys by plugging
the card into your computer and adding them to `authorized_keys` on the `FIRMWARE` drive. That
file also works after Imager, to add or remove keys later.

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

- **Logo:** `logo/jellypi.png` (882 px) with copies at 512, 256, 128 and 64 px. Raspberry Pi
  Imager shows the 128 px one. `logo/jellypi-mark.png` (and `-256`, 256 px tall) is the raspberry
  alone on a transparent background, as on Jellyview's sign-in screen.

- **Remote:** some TVs only forward remote keys over CEC after you pick the device in their
  input menu (on TCL: Option → T-Link → Setup → Guide menu). Unmapped keys are logged:
  `journalctl -u cage-tty1 | grep "TV remote"`.
- **Wi-Fi:** the `home-wifi` profile reads `WIFI_SSID` and `WIFI_PSK` from
  `/etc/jellypi/wifi.env` on the Pi, which Imager's Customisation writes (see Install). Keep that
  file out of git. WPA3-only networks and networks without a password are not supported.
