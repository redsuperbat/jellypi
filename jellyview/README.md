<img src="../logo/jellypi-128.png" alt="JellyPi logo" width="64" align="right">

# Jellyview

A Jellyfin client written in Rust with [GPUI](https://gpui.rs). Browse libraries, continue
watching, search, and play through mpv. It always asks the server for the original file, never a
transcode.

## Development

Requires Nix with flakes and direnv; the dev shell provides Rust, mpv and the Linux graphics libraries.

```sh
direnv allow          # or: nix develop
cargo run -- --fullscreen
```

## Usage

| Key | Action |
| --- | --- |
| Esc / Alt+← | Back |
| F5 / Ctrl+R | Refresh |
| Ctrl+Q | Quit |

The session is stored in `~/.config/jellyview/session.json`.

### Search

The search page has an on-screen keyboard in a panel on the left, so the remote or a mouse is
enough: pick letters with the arrows and OK (or click them), and the results on the right update
as you type. Right from the keyboard's last column moves into the results, and Left from their
first column comes back. The remote's number buttons type digits, and a keyboard works too.

### Playback

Playback opens mpv fullscreen and resumes from your last position. Progress is reported to
Jellyfin every 10 seconds and on stop.

mpv's controller is replaced by Jellyview's (`src/mpv/jellyview-osc.lua`): a seek bar, ±10/30 s,
play/pause, audio and subtitle menus, and stop. With the remote or arrow keys, left/right seek, OK
pauses, up/down move into the controls and Back stops. The mouse works too.

"Search for subtitles…" in the subtitle menu asks the server's subtitle plugin (e.g. Open
Subtitles) for more. It needs the plugin installed and "Allow subtitle management" on for the
Jellyfin user.

Environment variables:

- `JELLYVIEW_PLAYER`: mpv binary (default: the installed mpv with the most hardware decoders)
- `JELLYVIEW_PLAYER_ARGS`: extra mpv arguments
- `JELLYVIEW_FULLSCREEN=1`: same as `--fullscreen`

### Hardware decoding on the Raspberry Pi 4

Jellyview finds the kernel decoders (`rpi-hevc-dec` for HEVC, `bcm2835-codec` for H.264) and runs
mpv with the matching `--hwdec`. If a codec that has a hardware decoder ends up decoded in
software, it shows an error. This needs the Raspberry Pi kernel and Raspberry Pi's FFmpeg fork;
the jellypi flake in the parent directory provides both. `jellyview --check-hwdec` prints what was
detected.
