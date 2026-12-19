<p align="center">
  <img src="logo/jellypi-256.png" alt="JellyPi logo" width="160">
</p>

# jellypi

A NixOS image for the Raspberry Pi 4 that boots straight into [Jellyview](jellyview/), a Jellyfin
client. Video plays in mpv on the Pi's hardware decoders (HEVC up to 4Kp60, H.264 up to 1080p),
controlled with the TV remote over HDMI-CEC.

![Home](docs/screenshots/home.jpg)

<table>
  <tr>
    <td><img src="docs/screenshots/movies.jpg" alt="Library"></td>
    <td><img src="docs/screenshots/details.jpg" alt="Details"></td>
    <td><img src="docs/screenshots/search.jpg" alt="Search"></td>
  </tr>
</table>

## Install

1. In Raspberry Pi Imager 2.1+, open
   [`jellypi.rpi-imager-manifest`](https://github.com/redsuperbat/jellypi/releases/download/sd-image/jellypi.rpi-imager-manifest)
   via **App Options → Content Repository → Edit → Use custom file**.
2. Pick **Raspberry Pi 4** → **JellyPi**, and under **Customisation** add your Wi-Fi and SSH public
   key (for `ssh admin@jellypi.local`).
3. Boot the Pi. On the TV, pick your server (or type its address) and approve the Quick Connect
   code from a Jellyfin app you're signed in to, or sign in with a password.

## Update

```sh
./deploy.fish          # build on the Pi and switch
./deploy.fish boot     # activate on next reboot
```

Push to `main` and let the **Build for the Pi** workflow finish first, so the Pi downloads
Jellyview and mpv from the binary cache instead of compiling them.
