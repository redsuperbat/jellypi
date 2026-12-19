# Jellyview

A desktop Jellyfin viewer written in Rust with [GPUI](https://gpui.rs) (Zed's GPU UI framework).
Browse libraries, continue watching, search, and play through `mpv`.

## Development (macOS or Linux)

Requires Nix with flakes and direnv.

```sh
direnv allow          # or: nix develop
cargo run             # windowed
cargo run -- --fullscreen
```

The dev shell provides the Rust toolchain, mpv, and on Linux the Vulkan/GL, Wayland, X11, and xkbcommon libraries.

## Raspberry Pi

Supported: Raspberry Pi 4 or 5 running a **64-bit** OS (aarch64), with Mesa's V3D driver (the default on Raspberry Pi OS Bookworm). GPUI draws through wgpu, which uses Vulkan (v3dv) and falls back to OpenGL ES.

Install Nix on the Pi, then either:

```sh
# run straight from the repo
nix run github:<you>/jellyview -- --fullscreen

# or build in a checkout
nix build && ./result/bin/jellyview --fullscreen
```

Or use the dev shell (`direnv allow`) and `cargo build --release`. The first build on a Pi takes a while, and the Pi needs swap if it has 2 GB of RAM or less.

## Usage

| Key | Action |
| --- | --- |
| Esc / Alt+← | Back |
| F5 / Ctrl+R | Refresh |
| Ctrl+Q | Quit |
| Tab / Enter | Next field / submit on the login screen |

The session token is stored in `~/.config/jellyview/session.json` (on macOS, `~/Library/Application Support/jellyview/`). Downloaded posters are cached in the user cache directory.

### Playback

Playback opens the item in `mpv` and resumes from your last position. mpv opens borderless and fullscreen, on a black screen from the first frame (on macOS, without the Spaces animation). Jellyview shows a "Now playing" screen with a Stop button while mpv runs.

mpv's own on-screen controller is replaced by Jellyview's (`src/mpv/jellyview-osc.lua`), drawn in Jellyview's colours: title and episode, a seek bar with chapter marks, elapsed and remaining time, when the item will end, and buttons for back 10 s, play/pause, forward 30 s, audio track, subtitles and stop. It appears whenever you seek, pause, the video buffers or the mouse moves, fades out after a few seconds, and stays up while paused, buffering or in a menu; subtitles move up while it is shown.

With the remote or the arrow keys, left/right seek and OK pauses until you press up or down, which moves into the controls; there the arrows move between the seek bar and the buttons. Back closes a menu, otherwise stops. With the mouse, click a button, click or drag the seek bar (it shows the time under the pointer), or click the picture to pause. The audio and subtitle menus list the file's tracks plus the subtitle files stored next to it on the server. "Search for subtitles…" asks the server's subtitle plugin (e.g. Open Subtitles) for more in a chosen language; the chosen file is saved on the server and used right away. This needs the plugin installed and "Allow subtitle management" on for the Jellyfin user. The starting tracks follow the audio and subtitle languages in your Jellyfin profile.

In the player, Esc, Backspace, Q or the mouse back button quit straight back to Jellyview, and Enter pauses. mpv's other default keys still work. Jellyview reports progress to Jellyfin every 10 seconds and on stop, so "Continue watching", resume points and watched marks stay in sync with other clients. When you return, Jellyview comes back to the front and refreshes the page.

Jellyview always asks the server for the original file and never for a transcode, so all decoding
happens on this machine.

Environment variables:

- `JELLYVIEW_PLAYER`: player binary. Default: whichever installed `mpv` can use the most hardware decoders.
- `JELLYVIEW_PLAYER_ARGS`: extra arguments appended to the defaults
- `JELLYVIEW_FULLSCREEN=1`: same as `--fullscreen`

### Hardware decoding on Raspberry Pi

| | HEVC (H.265) | H.264 | VP9, AV1, MPEG-2, VC-1 |
| --- | --- | --- | --- |
| Pi 4 | hardware, up to 4Kp60 10-bit | hardware, up to 1080p 8-bit | software |
| Pi 5 | hardware, up to 4Kp60 10-bit | software (the CPU handles 1080p) | software |

How Jellyview handles this on a Pi:

1. It finds the kernel decoders (`rpi-hevc-dec`/`rpivid`, `bcm2835-codec`) and checks which installed `mpv` can drive them.
2. It runs mpv with `--hwdec=drm,drm-copy` (HEVC) and/or `v4l2m2m` (Pi 4 H.264), plus `--gpu-api=opengl` so mpv imports the decoded frames through EGL. It reads mpv's output and shows which decoder engaged. If a codec that has a hardware decoder ends up decoded in software, it shows an error toast.

**Requirements:**

- The Raspberry Pi kernel. The mainline kernel has no Pi 4 decoder drivers.
- Raspberry Pi's FFmpeg fork. The Pi's HEVC decoder only works through its `v4l2-request` hwaccel, which isn't in mainline FFmpeg or plain nixpkgs.

On NixOS, the jellypi flake in the parent directory provides both, via nixos-raspberrypi, and builds Jellyview against an mpv linked to that FFmpeg (`package.nix` takes the `mpv` to bake in). On Raspberry Pi OS, run `sudo apt install mpv`; Jellyview picks `/usr/bin/mpv` automatically and runs it without the Nix `LD_LIBRARY_PATH`.

Check what was detected:

```sh
jellyview --check-hwdec
```

This prints the board, the kernel decoders, each mpv found and what it supports, the `--hwdec` value, and any warnings.
