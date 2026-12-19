//! Hardware video decoding detection.
//!
//! Raspberry Pi decoders:
//! - Pi 4: H.264 up to 1080p (`bcm2835-codec`, stateful V4L2 M2M -> mpv `v4l2m2m-copy`)
//!   and HEVC up to 4Kp60 (`rpivid`/`rpi-hevc-dec`, stateless V4L2 request API).
//! - Pi 5: HEVC only (`rpi-hevc-dec`, stateless). There is no H.264 hardware.
//! - Neither decodes VP9, AV1, MPEG-2 or VC-1 in hardware.
//!
//! The stateless HEVC decoder needs FFmpeg's `v4l2_request` hwaccel, which mainline
//! FFmpeg (and therefore nixpkgs' mpv) does not have. Raspberry Pi OS ships an mpv
//! built against Raspberry Pi's patched FFmpeg that does, exposed as mpv `--hwdec=drm`.
//!
//! So we check two things: which decoders the kernel exposes, and which of the
//! installed mpv binaries can drive them. The result decides mpv's `--hwdec`
//! argument. Files are always played as-is; codecs without a hardware decoder
//! are decoded in software.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

#[derive(Clone, Debug, Default)]
pub struct DecodeCaps {
    /// Device-tree model, e.g. "Raspberry Pi 5 Model B Rev 1.0".
    pub board: Option<String>,
    /// Kernel exposes the stateless HEVC decoder.
    pub kernel_hevc: bool,
    /// Kernel exposes the stateful H.264 decoder (Pi 4 and older).
    pub kernel_h264: bool,
    /// The player binary we'll launch.
    pub player: PathBuf,
    /// Hardware HEVC usable end to end (kernel + player).
    pub hw_hevc: bool,
    /// Hardware H.264 usable end to end (kernel + player).
    pub hw_h264: bool,
    /// The player can take H.264 frames from the decoder without a copy (`v4l2m2m`,
    /// Raspberry Pi's FFmpeg) instead of only copying them back (`v4l2m2m-copy`).
    pub h264_zero_copy: bool,
    /// Other players that were considered, with what they support.
    pub candidates: Vec<PlayerProbe>,
}

#[derive(Clone, Debug)]
pub struct PlayerProbe {
    pub path: PathBuf,
    pub hevc_request: bool,
    pub h264_m2m: bool,
    pub h264_m2m_zero_copy: bool,
    pub error: Option<String>,
}

impl DecodeCaps {
    pub fn is_raspberry_pi(&self) -> bool {
        self.kernel_hevc
            || self.kernel_h264
            || self
                .board
                .as_deref()
                .is_some_and(|b| b.contains("Raspberry Pi"))
    }

    /// Value for mpv's `--hwdec`.
    pub fn mpv_hwdec(&self) -> String {
        if !self.is_raspberry_pi() {
            return "auto-safe".into();
        }
        let mut methods = Vec::new();
        if self.hw_hevc {
            // Zero-copy DRM PRIME first, then the copy-back variant as a fallback.
            methods.extend(["drm", "drm-copy"]);
        }
        if self.hw_h264 {
            if self.h264_zero_copy {
                methods.push("v4l2m2m");
            }
            methods.push("v4l2m2m-copy");
        }
        if methods.is_empty() {
            "auto-safe".into()
        } else {
            methods.join(",")
        }
    }

    /// Whether this machine decodes `codec` (as mpv names it) in hardware.
    pub fn has_hw_decoder(&self, codec: &str) -> bool {
        if !self.is_raspberry_pi() {
            // mpv's auto-safe picks whatever the desktop GPU supports.
            return true;
        }
        match codec {
            "hevc" => self.hw_hevc,
            "h264" => self.hw_h264,
            _ => false,
        }
    }

    /// Human-readable summary for `--check-hwdec`.
    pub fn report(&self) -> String {
        let yes_no = |b: bool| if b { "yes" } else { "no" };
        let mut out = String::new();
        out.push_str(&format!(
            "Board:                   {}\n",
            self.board.as_deref().unwrap_or("unknown")
        ));
        out.push_str(&format!(
            "Kernel HEVC decoder:     {} (rpi-hevc-dec / rpivid)\n",
            yes_no(self.kernel_hevc)
        ));
        out.push_str(&format!(
            "Kernel H.264 decoder:    {} (bcm2835-codec)\n",
            yes_no(self.kernel_h264)
        ));
        out.push_str("Players:\n");
        for c in &self.candidates {
            let chosen = if c.path == self.player {
                "  <- selected"
            } else {
                ""
            };
            match &c.error {
                Some(err) => out.push_str(&format!("  {}: unusable ({err})\n", c.path.display())),
                None => out.push_str(&format!(
                    "  {}: hevc via v4l2-request={}, h264 via v4l2m2m={} (zero-copy={}){chosen}\n",
                    c.path.display(),
                    yes_no(c.hevc_request),
                    yes_no(c.h264_m2m),
                    yes_no(c.h264_m2m_zero_copy)
                )),
            }
        }
        out.push_str(&format!(
            "Hardware HEVC:           {}\n",
            yes_no(self.hw_hevc)
        ));
        out.push_str(&format!(
            "Hardware H.264:          {}\n",
            yes_no(self.hw_h264)
        ));
        out.push_str(&format!("mpv --hwdec:             {}\n", self.mpv_hwdec()));
        if self.is_raspberry_pi() {
            out.push_str(
                "Other codecs (AV1, VP9, MPEG-2, ...) are decoded in software; the server never transcodes.\n",
            );
            for warning in self.warnings() {
                out.push_str(&format!("WARNING: {warning}\n"));
            }
        }
        out
    }

    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if !self.is_raspberry_pi() {
            return warnings;
        }
        if self.kernel_hevc && !self.hw_hevc {
            warnings.push(
                "The kernel has the HEVC decoder but no installed mpv can use it. It needs \
                 Raspberry Pi's FFmpeg with the v4l2-request hwaccel (mainline FFmpeg and \
                 plain nixpkgs don't have it). On NixOS use the mpv from the jellypi flake; \
                 on Raspberry Pi OS run `sudo apt install mpv`."
                    .into(),
            );
        }
        if self.kernel_h264 && !self.hw_h264 {
            warnings.push("The kernel has the H.264 decoder but mpv lacks v4l2m2m support.".into());
        }
        if !self.kernel_hevc && !self.kernel_h264 {
            warnings.push(
                "No Raspberry Pi video decoder found under /sys/class/video4linux. The \
                 mainline kernel has none: use the Raspberry Pi kernel (linux-rpi) with \
                 `dtoverlay=vc4-kms-v3d` in config.txt."
                    .into(),
            );
        }
        if !self.hw_hevc && !self.hw_h264 {
            warnings.push(
                "No hardware decoding available: everything will be decoded in software.".into(),
            );
        }
        warnings
    }
}

/// Detected once per process; probing spawns mpv, so call it off the UI thread.
pub fn caps() -> &'static DecodeCaps {
    static CAPS: OnceLock<DecodeCaps> = OnceLock::new();
    CAPS.get_or_init(detect)
}

fn detect() -> DecodeCaps {
    let board = std::fs::read_to_string("/proc/device-tree/model")
        .ok()
        .map(|s| s.trim_end_matches('\0').trim().to_string())
        .filter(|s| !s.is_empty());

    let (kernel_hevc, kernel_h264) = kernel_decoders();

    let candidates: Vec<PlayerProbe> = player_candidates().into_iter().map(probe_player).collect();

    // Score each player by the hardware it can drive on this machine.
    let score = |p: &PlayerProbe| {
        if p.error.is_some() {
            return -1;
        }
        (if kernel_hevc && p.hevc_request { 2 } else { 0 })
            + (if kernel_h264 && p.h264_m2m { 1 } else { 0 })
    };
    let best = candidates
        .iter()
        .enumerate()
        .max_by_key(|(ix, p)| (score(p), std::cmp::Reverse(*ix)))
        .map(|(_, p)| p.clone());

    let (player, hw_hevc, hw_h264, h264_zero_copy) = match &best {
        Some(p) if p.error.is_none() => (
            p.path.clone(),
            kernel_hevc && p.hevc_request,
            kernel_h264 && p.h264_m2m,
            p.h264_m2m_zero_copy,
        ),
        _ => (PathBuf::from("mpv"), false, false, false),
    };

    DecodeCaps {
        board,
        kernel_hevc,
        kernel_h264,
        player,
        hw_hevc,
        hw_h264,
        h264_zero_copy,
        candidates,
    }
}

fn kernel_decoders() -> (bool, bool) {
    let mut hevc = false;
    let mut h264 = false;
    if let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") {
        for entry in entries.flatten() {
            let name = std::fs::read_to_string(entry.path().join("name")).unwrap_or_default();
            let name = name.trim();
            if name.contains("rpi-hevc-dec") || name.contains("rpivid") {
                hevc = true;
            }
            if name.contains("bcm2835-codec-decode") {
                h264 = true;
            }
        }
    }
    (hevc, h264)
}

fn player_candidates() -> Vec<PathBuf> {
    if let Ok(player) = std::env::var("JELLYVIEW_PLAYER") {
        return vec![find_in_path(&player).unwrap_or_else(|| PathBuf::from(player))];
    }
    let mut out: Vec<PathBuf> = Vec::new();
    // On Raspberry Pi OS the distro mpv is linked against Raspberry Pi's patched
    // FFmpeg, which is the only one that can use the HEVC decoder.
    let known = [
        find_in_path("mpv"),
        Some(PathBuf::from("/usr/bin/mpv")),
        // macOS installs that aren't on a GUI app's PATH.
        Some(PathBuf::from("/opt/homebrew/bin/mpv")),
        Some(PathBuf::from("/usr/local/bin/mpv")),
        Some(PathBuf::from("/Applications/mpv.app/Contents/MacOS/mpv")),
        // The flake's mpv, baked in at build time so the binary works outside the dev shell.
        option_env!("JELLYVIEW_MPV").map(PathBuf::from),
    ];
    for candidate in known.into_iter().flatten() {
        if !candidate.is_file() {
            continue;
        }
        let canonical = candidate.canonicalize().unwrap_or(candidate.clone());
        if !out
            .iter()
            .any(|p| p.canonicalize().unwrap_or(p.clone()) == canonical)
        {
            out.push(candidate);
        }
    }
    if out.is_empty() {
        out.push(PathBuf::from("mpv"));
    }
    out
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return Some(PathBuf::from(name));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// A command for `player` with an environment it can run in.
///
/// The Nix dev shell sets LD_LIBRARY_PATH to Nix libraries; a distro binary such as
/// /usr/bin/mpv would then load the wrong libc/Mesa, so drop it for non-Nix players.
pub fn player_command(player: &Path) -> Command {
    let mut command = Command::new(player);
    let from_nix = player
        .canonicalize()
        .unwrap_or_else(|_| player.to_path_buf())
        .starts_with("/nix/store");
    if !from_nix {
        command.env_remove("LD_LIBRARY_PATH");
    }
    command
}

fn probe_player(path: PathBuf) -> PlayerProbe {
    let output = player_command(&path)
        .args(["--no-config", "--hwdec=help"])
        .output();
    match output {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout);
            let methods = parse_hwdec_help(&text);
            let has = |method: &[&str], codec: &str| {
                methods
                    .iter()
                    .any(|(m, c)| method.contains(&m.as_str()) && c == codec)
            };
            PlayerProbe {
                hevc_request: has(&["drm", "drm-copy"], "hevc"),
                h264_m2m: has(&["v4l2m2m", "v4l2m2m-copy"], "h264"),
                h264_m2m_zero_copy: has(&["v4l2m2m"], "h264"),
                path,
                error: None,
            }
        }
        Err(err) => PlayerProbe {
            path,
            hevc_request: false,
            h264_m2m: false,
            h264_m2m_zero_copy: false,
            error: Some(err.to_string()),
        },
    }
}

/// Parses `mpv --hwdec=help` lines like `  drm (hevc-drm)` or
/// `  v4l2m2m-copy (h264_v4l2m2m-v4l2m2m-copy)` into (method, base codec) pairs.
fn parse_hwdec_help(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let (method, rest) = line.split_once(" (")?;
            let inner = rest.strip_suffix(')')?;
            let decoder = inner.strip_suffix(&format!("-{method}"))?;
            let codec = decoder.split('_').next()?;
            Some((method.to_string(), codec.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hwdec_help() {
        let text = "Valid values (with alternative full names):\n  drm (hevc-drm)\n  drm-copy (hevc-drm-copy)\n  v4l2m2m-copy (h264_v4l2m2m-v4l2m2m-copy)\n  videotoolbox (av1-videotoolbox)\n  auto (yes '')\n  no\n";
        let parsed = parse_hwdec_help(text);
        assert!(parsed.contains(&("drm".into(), "hevc".into())));
        assert!(parsed.contains(&("drm-copy".into(), "hevc".into())));
        assert!(parsed.contains(&("v4l2m2m-copy".into(), "h264".into())));
        assert!(parsed.contains(&("videotoolbox".into(), "av1".into())));
        assert_eq!(parsed.len(), 4);
    }

    fn pi5(player_has_request: bool) -> DecodeCaps {
        DecodeCaps {
            board: Some("Raspberry Pi 5 Model B Rev 1.0".into()),
            kernel_hevc: true,
            hw_hevc: player_has_request,
            ..Default::default()
        }
    }

    #[test]
    fn pi5_with_request_mpv_uses_drm() {
        let caps = pi5(true);
        assert_eq!(caps.mpv_hwdec(), "drm,drm-copy");
        assert!(caps.has_hw_decoder("hevc"));
        assert!(!caps.has_hw_decoder("h264"));
        assert!(!caps.has_hw_decoder("av1"));
        assert!(caps.warnings().is_empty());
    }

    #[test]
    fn pi5_with_mainline_mpv_warns() {
        let caps = pi5(false);
        assert_eq!(caps.mpv_hwdec(), "auto-safe");
        assert!(!caps.has_hw_decoder("hevc"));
        assert!(!caps.warnings().is_empty());
    }

    #[test]
    fn pi4_uses_both_decoders() {
        let caps = DecodeCaps {
            board: Some("Raspberry Pi 4 Model B Rev 1.5".into()),
            kernel_hevc: true,
            kernel_h264: true,
            hw_hevc: true,
            hw_h264: true,
            h264_zero_copy: true,
            ..Default::default()
        };
        assert_eq!(caps.mpv_hwdec(), "drm,drm-copy,v4l2m2m,v4l2m2m-copy");
        assert!(caps.has_hw_decoder("h264"));
        assert!(caps.warnings().is_empty());
    }

    #[test]
    fn desktop_is_unrestricted() {
        let caps = DecodeCaps::default();
        assert!(!caps.is_raspberry_pi());
        assert_eq!(caps.mpv_hwdec(), "auto-safe");
    }
}
