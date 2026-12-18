# jellypi

A NixOS appliance for a Raspberry Pi 4 that boots straight into
[Jellyfin Desktop](https://github.com/jellyfin/jellyfin-desktop) (the successor to Jellyfin Media
Player) in TV mode.
There is no desktop and no Kodi. The TV remote drives it over HDMI-CEC.

| Layer   | Choice                                        |
|---------|-----------------------------------------------|
| OS      | NixOS 26.05, generic aarch64 SD image         |
| Kernel  | mainline (cached; no HW H.264/HEVC decode)    |
| Display | `cage` Wayland kiosk                          |
| Client  | `jellyfin-desktop --tv --fullscreen` (mpv)    |
| Remote  | HDMI-CEC (`/dev/cec0`)                        |
| Audio   | PipeWire over HDMI                            |

## First install

1. Build the SD image. It needs an aarch64-linux builder: either set
   `boot.binfmt.emulatedSystems = [ "aarch64-linux" ]` on another NixOS box, or use a remote builder.
   ```sh
   nix build .#sdImage
   ```
2. Flash `result/sd-image/*.img.zst` with `zstd -d` and `dd`, or with Raspberry Pi Imager.
3. Boot the Pi on wired Ethernet. It shows up as `jellypi.local`.
4. On the TV, enter the server URL, then log in with **Quick Connect**. Approve the code from
   your phone under Jellyfin → Profile → Quick Connect. SSO logins don't work on TV clients.

## Updating

```sh
./deploy.fish          # build on the Pi and switch
./deploy.fish boot     # activate on next reboot
```

## Open questions

- **CEC input:** jellyfin-desktop is built with libcec input support (`src/input/InputCEC.cpp`),
  but it hasn't been tested on a Pi yet. To debug, run `cec-ctl -d /dev/cec0 --monitor` over SSH.
- **Hardware video decoding:** the mainline kernel has none on the Pi 4, so heavy files
  (HEVC, 4K) need the server to transcode. `nixos-hardware`'s `linux-rpi` kernel adds HEVC
  decoding, but it isn't in the binary cache. Build it on a fast aarch64 machine, not on the Pi.
- **Pi 5:** won't boot this image. It would need the community `nixos-raspberrypi` flake.
- **Wi-Fi:** the `home-wifi` profile reads `WIFI_SSID` and `WIFI_PSK` from
  `/etc/jellypi/wifi.env` on the Pi. Keep that file out of git. To change networks, edit the file and restart
  NetworkManager.
