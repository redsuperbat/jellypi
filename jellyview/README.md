<img src="../logo/jellypi-mark-256.png" alt="JellyPi logo" width="48" align="right">

# Jellyview

A Jellyfin client written in Rust with [GPUI](https://gpui.rs) that plays through mpv, always
from the original file.

When an episode plays to the end, the next one starts after a 10-second countdown. Jellyfin's
apps list Jellyview as a player to play to and can control it, as with a Chromecast.

## Development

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

- `JELLYVIEW_PLAYER`: mpv binary (default: the installed mpv with the most hardware decoders)
- `JELLYVIEW_PLAYER_ARGS`: extra mpv arguments
- `JELLYVIEW_SCREENSAVER`: minutes idle before the backdrop screensaver (default 5, `0`/`off` disables)
- `jellyview --check-hwdec`: shows which hardware decoders were found
