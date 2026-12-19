//! Session persistence and on-disk image cache location.

use std::path::PathBuf;

use anyhow::Result;

use crate::jellyfin::Session;

fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("jellyview")
}

fn session_path() -> PathBuf {
    config_dir().join("session.json")
}

pub fn image_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("jellyview")
        .join("images")
}

pub fn load_session() -> Option<Session> {
    let text = std::fs::read_to_string(session_path()).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save_session(session: &Session) -> Result<()> {
    std::fs::create_dir_all(config_dir())?;
    let path = session_path();
    std::fs::write(&path, serde_json::to_vec_pretty(session)?)?;
    // The file holds an access token.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn clear_session() {
    let _ = std::fs::remove_file(session_path());
}

/// A stable per-install id Jellyfin uses to tell devices apart.
pub fn device_id() -> String {
    let path = config_dir().join("device_id");
    if let Ok(id) = std::fs::read_to_string(&path) {
        let id = id.trim();
        if !id.is_empty() {
            return id.to_string();
        }
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let _ = std::fs::create_dir_all(config_dir());
    let _ = std::fs::write(&path, &id);
    id
}

/// Key bindings layered over mpv's defaults so leaving the player returns straight
/// to Jellyview (mpv's own Esc only leaves fullscreen).
pub fn mpv_input_conf() -> Option<PathBuf> {
    const BINDINGS: &str = "\
# Written by Jellyview on every playback; edits are overwritten.
ESC quit
BS quit
q quit
MBTN_BACK quit
ENTER cycle pause
MBTN_LEFT_DBL ignore
";
    write_config_file("mpv-input.conf", BINDINGS)
}

/// Jellyview's on-screen controller for mpv, which replaces mpv's own OSC.
pub fn mpv_osc_script() -> Option<PathBuf> {
    const SCRIPT: &str = include_str!("mpv/jellyview-osc.lua");
    write_config_file("jellyview-osc.lua", SCRIPT)
}

/// Writes a file Jellyview owns into its config directory, replacing what is there.
fn write_config_file(name: &str, contents: &str) -> Option<PathBuf> {
    let path = config_dir().join(name);
    std::fs::create_dir_all(config_dir()).ok()?;
    std::fs::write(&path, contents).ok()?;
    Some(path)
}
