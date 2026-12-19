//! Runs one playback session in mpv on its own thread and reports what happened,
//! including whether mpv really decodes in hardware.
//!
//! The file is always played as-is: the server never transcodes. On a Raspberry Pi,
//! HEVC and (Pi 4) H.264 are decoded by the Pi's own hardware decoders; other codecs
//! fall back to software decoding in mpv.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

use crate::config;
use crate::hwdec::{self, DecodeCaps};
use crate::jellyfin::{Client, Item, PlaybackReport, TICKS_PER_SECOND, UserConfiguration};
use crate::net;

pub enum PlayEvent {
    /// The player started. `pid` lets the UI stop playback.
    Started {
        pid: u32,
    },
    /// mpv picked a video decoder. `hwdec` is None for software decoding.
    Decoder {
        codec: Option<String>,
        hwdec: Option<String>,
        /// This machine has a hardware decoder for `codec`, so software decoding
        /// means something is misconfigured.
        expected_hw: bool,
    },
    Failed(String),
    Finished,
}

pub fn spawn(client: Client, item: Item, from_start: bool) -> UnboundedReceiver<PlayEvent> {
    let (tx, rx) = unbounded();
    std::thread::Builder::new()
        .name("jellyview-player".into())
        .spawn(move || {
            if let Err(err) = run(&client, &item, from_start, &tx) {
                let _ = tx.unbounded_send(PlayEvent::Failed(format!("{err:#}")));
            }
            let _ = tx.unbounded_send(PlayEvent::Finished);
        })
        .expect("failed to spawn player thread");
    rx
}

/// How often playback progress is sent to the server.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(10);
/// mpv status line we ask for: position in seconds and pause state ("yes"/"no").
const STATUS_PREFIX: &str = "JV_POS ";

/// Jellyview's controller runs in the current mpv, so the remote's buttons go to
/// it (see [`remote_key`]) instead of straight to mpv.
static CONTROLLER: AtomicBool = AtomicBool::new(false);

/// Whether the playing mpv runs Jellyview's controller.
pub fn has_controller() -> bool {
    CONTROLLER.load(Ordering::Relaxed)
}

/// Passes a remote button to the controller, e.g. "left" or "select".
pub fn remote_key(key: &str) -> std::io::Result<()> {
    send_command(&["script-message", "jellyview-key", key])
}

/// What the server knows that mpv can't find in the file itself.
#[derive(Default)]
struct ServerInfo {
    /// Subtitle files stored next to the video, as JSON for the controller.
    external_subs: Option<String>,
    preferences: Option<UserConfiguration>,
}

fn server_info(client: &Client, item: &Item) -> ServerInfo {
    let external_subs = match client.media_streams(&item.id) {
        Ok(streams) => {
            let subs: Vec<_> = streams
                .iter()
                .filter(|s| s.kind == "Subtitle" && s.is_external)
                .map(|s| {
                    serde_json::json!({
                        "url": client.subtitle_url(item, s),
                        "title": s.title.clone().or_else(|| s.display_title.clone()).unwrap_or_default(),
                        "lang": s.language.clone().unwrap_or_default(),
                    })
                })
                .collect();
            (!subs.is_empty()).then(|| serde_json::Value::from(subs).to_string())
        }
        Err(err) => {
            log::warn!("could not list {}'s streams: {err:#}", item.name);
            None
        }
    };
    let preferences = client
        .user_configuration()
        .inspect_err(|err| log::warn!("could not read playback preferences: {err:#}"))
        .ok();
    ServerInfo {
        external_subs,
        preferences,
    }
}

/// mpv options for the user's audio and subtitle preferences in Jellyfin.
fn language_args(prefs: &UserConfiguration) -> Vec<String> {
    let lang = |l: &Option<String>| l.as_deref().filter(|l| !l.is_empty()).map(str::to_string);
    let mut args = Vec::new();
    if let Some(audio) = lang(&prefs.audio_language_preference) {
        args.push(format!("--alang={audio}"));
    }
    let subs = lang(&prefs.subtitle_language_preference);
    match prefs.subtitle_mode.as_deref() {
        Some("None") => args.push("--sid=no".into()),
        Some("Always") => {
            args.extend(subs.map(|l| format!("--slang={l}")));
            args.push("--subs-with-matching-audio=yes".into());
            args.push("--subs-fallback=yes".into());
        }
        Some("OnlyForced") => {
            args.push("--subs-fallback=no".into());
            args.push("--subs-fallback-forced=always".into());
        }
        // Subtitles only when the audio isn't in the preferred language.
        Some("Smart") => {
            args.extend(subs.map(|l| format!("--slang={l}")));
            args.push("--subs-with-matching-audio=forced".into());
        }
        // "Default": the file's default and forced flags decide.
        _ => {}
    }
    args
}

fn mpv_args(
    command: &mut Command,
    item: &Item,
    from_start: bool,
    caps: &DecodeCaps,
    info: &ServerInfo,
) {
    let title = match &item.series_name {
        Some(series) => format!("{series} - {}", item.name),
        None => item.name.clone(),
    };
    command.args([
        // Fullscreen, borderless and black from the first frame, so switching
        // from Jellyview to the player looks like one app.
        "--fs",
        "--no-border",
        "--force-window=immediate",
        "--background-color=#000000",
        "--keep-open=no",
        "--cursor-autohide=1000",
        "--osd-duration=2500",
        // One status line per update that we parse for the resume position.
        &format!("--term-status-msg={STATUS_PREFIX}${{=time-pos}} ${{=pause}}"),
    ]);
    if cfg!(target_os = "macos") {
        // Instant fullscreen on the current Space instead of the native animation.
        command.args(["--native-fs=no", "--macos-fs-animation-duration=0"]);
    }
    if let Some(conf) = config::mpv_input_conf() {
        command.arg(format!("--input-conf={}", conf.display()));
    }
    // Jellyview's own controller replaces mpv's OSC and seek bar. It shows the
    // title on start, so mpv's "playing" message is left off too.
    let controller = config::mpv_osc_script();
    CONTROLLER.store(controller.is_some() && cfg!(unix), Ordering::Relaxed);
    if let Some(script) = controller {
        command.args(["--osc=no", "--osd-bar=no"]);
        command.arg(format!("--script={}", script.display()));
        // `-append` takes the value verbatim, so commas in titles are fine.
        command.arg(format!(
            "--script-opts-append=jellyview-title={}",
            item.name
        ));
        if let Some(subtitle) = item.subtitle() {
            command.arg(format!(
                "--script-opts-append=jellyview-subtitle={subtitle}"
            ));
        }
        if let Some(subs) = &info.external_subs {
            command.arg(format!("--script-opts-append=jellyview-subs={subs}"));
        }
    } else {
        command.arg("--osd-playing-msg=${media-title}");
    }
    if let Some(prefs) = &info.preferences {
        command.args(language_args(prefs));
    }
    // Lets Jellyview drive mpv from the TV remote (see `send_command`).
    if cfg!(unix) {
        let socket = ipc_socket();
        let _ = std::fs::remove_file(&socket);
        command.arg(format!("--input-ipc-server={}", socket.display()));
    }
    command.arg(format!("--hwdec={}", caps.mpv_hwdec()));
    if caps.is_raspberry_pi() {
        // Cheaper scaling so the GPU keeps up at 4K.
        command.arg("--profile=fast");
        // The decoders hand mpv DRM PRIME frames in the Pi's SAND layout. Mesa's
        // OpenGL driver imports those directly; its Vulkan driver does not.
        command.arg("--gpu-api=opengl");
    }
    command.arg(format!("--force-media-title={title}"));
    let start = item.resume_position_ticks() / TICKS_PER_SECOND;
    if !from_start && start > 0 {
        command.arg(format!("--start={start}"));
    }
}

fn run(
    client: &Client,
    item: &Item,
    from_start: bool,
    tx: &UnboundedSender<PlayEvent>,
) -> anyhow::Result<()> {
    let caps = hwdec::caps();
    let url = client.stream_url(item);
    log::info!("playing {} (direct play)", item.name);

    let player = caps.player.clone();
    let is_mpv = player
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("mpv"));

    let mut command = hwdec::player_command(&player);
    if is_mpv {
        let info = server_info(client, item);
        mpv_args(&mut command, item, from_start, caps, &info);
    }
    if let Ok(extra) = std::env::var("JELLYVIEW_PLAYER_ARGS") {
        command.args(extra.split_whitespace());
    }
    command
        .arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().map_err(|err| {
        anyhow::anyhow!(
            "Could not start {}: {err}. Install mpv or set JELLYVIEW_PLAYER.",
            player.display()
        )
    })?;
    let _ = tx.unbounded_send(PlayEvent::Started { pid: child.id() });

    let mut report = PlaybackReport {
        item_id: item.id.clone(),
        position_ticks: if from_start {
            0
        } else {
            item.resume_position_ticks()
        },
        paused: false,
    };
    send_report(client, "", &report);

    // Drain stderr so mpv never blocks on a full pipe.
    if let Some(stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                log::debug!("mpv: {line}");
            }
        });
    }

    let mut last_progress = Instant::now();
    if let Some(stdout) = child.stdout.take() {
        let mut codec = None;
        let mut reported = false;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let line = line.trim();
            if let Some(status) = line.strip_prefix(STATUS_PREFIX) {
                let mut fields = status.split_whitespace();
                if let Some(secs) = fields.next().and_then(|p| p.parse::<f64>().ok()) {
                    report.position_ticks = (secs * TICKS_PER_SECOND as f64) as i64;
                }
                let paused = fields.next() == Some("yes");
                // Report pause/unpause right away, otherwise every PROGRESS_INTERVAL.
                if paused != report.paused || last_progress.elapsed() >= PROGRESS_INTERVAL {
                    report.paused = paused;
                    last_progress = Instant::now();
                    send_report(client, "/Progress", &report);
                }
                continue;
            }
            log::debug!("mpv: {line}");
            if let Some(c) = parse_video_codec(line) {
                codec = Some(c);
            } else if let Some(hw) = line
                .strip_prefix("Using hardware decoding (")
                .and_then(|rest| rest.split(')').next())
            {
                if !reported {
                    reported = true;
                    log::info!("mpv hardware decoding via {hw}");
                    let _ = tx.unbounded_send(PlayEvent::Decoder {
                        codec: codec.clone(),
                        hwdec: Some(hw.to_string()),
                        expected_hw: true,
                    });
                }
            } else if line.starts_with("VO:") && !reported {
                // The video output opened without a hardware decoder having been announced.
                reported = true;
                log::warn!("mpv is decoding {codec:?} in software");
                let _ = tx.unbounded_send(PlayEvent::Decoder {
                    codec: codec.clone(),
                    hwdec: None,
                    expected_hw: codec.as_deref().is_some_and(|c| caps.has_hw_decoder(c)),
                });
            }
        }
    }

    let status = child.wait()?;
    CONTROLLER.store(false, Ordering::Relaxed);
    // Saves the resume point, or marks the item played near the end.
    client.report_playback("/Stopped", &report);
    if !status.success() {
        log::warn!("player exited with {status}");
    }
    Ok(())
}

/// mpv's JSON IPC socket for the running player.
fn ipc_socket() -> PathBuf {
    dirs::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("jellyview-mpv-{}.sock", std::process::id()))
}

/// Sends one command to the running mpv, e.g. `["seek", "10"]`.
#[cfg(unix)]
pub fn send_command(args: &[&str]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut stream = std::os::unix::net::UnixStream::connect(ipc_socket())?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    let line = serde_json::json!({ "command": args }).to_string();
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\n")
}

#[cfg(not(unix))]
pub fn send_command(_args: &[&str]) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Fire-and-forget so a slow server never stalls reading mpv's output.
fn send_report(client: &Client, event: &'static str, report: &PlaybackReport) {
    let (client, report) = (client.clone(), report.clone());
    drop(net::run(move || client.report_playback(event, &report)));
}

/// `● Video  --vid=1  (hevc 1280x720 24 fps)` → `hevc`
fn parse_video_codec(line: &str) -> Option<String> {
    if !line.contains("Video") || !line.contains("--vid=") {
        return None;
    }
    let inner = line.rsplit_once('(')?.1;
    inner.split_whitespace().next().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::{language_args, parse_video_codec};
    use crate::jellyfin::UserConfiguration;

    fn prefs(mode: &str) -> UserConfiguration {
        UserConfiguration {
            audio_language_preference: Some("eng".into()),
            subtitle_language_preference: Some("swe".into()),
            subtitle_mode: Some(mode.into()),
        }
    }

    #[test]
    fn maps_jellyfin_subtitle_modes() {
        assert_eq!(language_args(&prefs("None")), ["--alang=eng", "--sid=no"]);
        assert_eq!(
            language_args(&prefs("Smart")),
            [
                "--alang=eng",
                "--slang=swe",
                "--subs-with-matching-audio=forced"
            ]
        );
        assert_eq!(language_args(&prefs("Default")), ["--alang=eng"]);
        assert!(language_args(&UserConfiguration::default()).is_empty());
    }

    #[test]
    fn parses_mpv_video_line() {
        assert_eq!(
            parse_video_codec("● Video  --vid=1  (hevc 1280x720 24 fps)").as_deref(),
            Some("hevc")
        );
        assert_eq!(
            parse_video_codec(" (+) Video --vid=1 (*) 'Main' (h264 1920x1080 23.976fps)")
                .as_deref(),
            Some("h264")
        );
        assert_eq!(
            parse_video_codec("● Audio  --aid=1  (aac 2ch 48000 Hz)"),
            None
        );
    }
}
