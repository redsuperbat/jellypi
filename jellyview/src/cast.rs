//! Lets Jellyfin's apps play to Jellyview, the way they play to a Chromecast.
//!
//! Jellyview tells the server which remote commands it takes, then keeps the
//! server's WebSocket open. Over it the server passes on what a Jellyfin app
//! asks this player to do: play these items, pause, seek, change the volume or
//! the tracks, press the remote's arrows. The connection is kept alive, and
//! opened again when it drops (e.g. while the server restarts).

use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde::Deserialize;
use serde_json::Value;
use tungstenite::client::IntoClientRequest as _;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Connector, Message, WebSocket};

use crate::cec::RemoteKey;
use crate::jellyfin::Client;

/// Where played items go: instead of what plays, or into the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayMode {
    Now,
    Next,
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Volume {
    Set(i32),
    Up,
    Down,
    Mute,
    Unmute,
    ToggleMute,
}

/// What a Jellyfin app asked for.
#[derive(Debug, PartialEq)]
pub enum Command {
    Play {
        ids: Vec<String>,
        mode: PlayMode,
        /// For [`PlayMode::Now`]: the item in `ids` to start with.
        start_index: usize,
        position_ticks: Option<i64>,
        audio_index: Option<i32>,
        subtitle_index: Option<i32>,
    },
    Stop,
    Pause,
    Unpause,
    PlayPause,
    NextTrack,
    PreviousTrack,
    Seek(i64),
    Rewind,
    FastForward,
    /// The app's remote buttons: arrows, OK, back and home.
    Key(RemoteKey),
    Message(String),
    Volume(Volume),
    AudioTrack(i32),
    SubtitleTrack(i32),
    /// Show an item's page.
    Show(String),
}

/// The general commands Jellyview takes; Jellyfin's apps offer only these.
const COMMANDS: &[&str] = &[
    "MoveUp",
    "MoveDown",
    "MoveLeft",
    "MoveRight",
    "Select",
    "Back",
    "GoHome",
    "DisplayContent",
    "DisplayMessage",
    "SetVolume",
    "VolumeUp",
    "VolumeDown",
    "Mute",
    "Unmute",
    "ToggleMute",
    "SetAudioStreamIndex",
    "SetSubtitleStreamIndex",
    "PlayState",
    "PlayNext",
];

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Reads wait at most this long, so the thread notices when to send a
/// keep-alive or to stop.
const READ_TIMEOUT: Duration = Duration::from_secs(1);
/// Until the server says how often it wants one (ForceKeepAlive).
const DEFAULT_KEEP_ALIVE: Duration = Duration::from_secs(30);
const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);

/// Starts listening for remote control as `client`'s session. Dropping the
/// receiver stops it.
pub fn spawn(client: Client) -> UnboundedReceiver<Command> {
    let (tx, rx) = unbounded();
    std::thread::Builder::new()
        .name("jellyview-cast".into())
        .spawn(move || {
            let mut delay = RETRY_MIN;
            while !tx.is_closed() {
                let started = Instant::now();
                match listen(&client, &tx) {
                    Ok(()) => return,
                    Err(err) => log::info!("remote control: {err:#}; retrying in {delay:?}"),
                }
                if started.elapsed() > RETRY_MAX {
                    delay = RETRY_MIN; // it was up for a while: a fresh drop
                }
                let until = Instant::now() + delay;
                while Instant::now() < until && !tx.is_closed() {
                    std::thread::sleep(READ_TIMEOUT);
                }
                delay = (delay * 2).min(RETRY_MAX);
            }
        })
        .expect("failed to spawn remote control thread");
    rx
}

/// Registers, then passes the server's commands on until the connection
/// fails (Err) or the receiver is gone (Ok).
fn listen(client: &Client, tx: &UnboundedSender<Command>) -> Result<()> {
    client.post_capabilities(COMMANDS)?;
    let mut socket = connect(&client.socket_url(), &client.authorization())?;
    log::info!("remote control: listening");
    let mut keep_alive = DEFAULT_KEEP_ALIVE;
    let mut last_sent = Instant::now();
    loop {
        if tx.is_closed() {
            let _ = socket.close(None);
            return Ok(());
        }
        if last_sent.elapsed() >= keep_alive {
            socket.send(Message::text(r#"{"MessageType":"KeepAlive"}"#))?;
            last_sent = Instant::now();
        }
        match socket.read() {
            Ok(Message::Text(text)) => match parse(&text) {
                Some(Incoming::KeepAlive(every)) => keep_alive = every,
                Some(Incoming::Command(command)) => {
                    log::info!("remote control: {command:?}");
                    let _ = tx.unbounded_send(command);
                }
                None => {}
            },
            Ok(Message::Close(_)) => bail!("closed by the server"),
            Ok(_) => {} // pings are answered by tungstenite
            Err(tungstenite::Error::Io(err))
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(err) => return Err(err.into()),
        }
    }
}

fn connect(url: &str, authorization: &str) -> Result<WebSocket<MaybeTlsStream<TcpStream>>> {
    let mut request = url.into_client_request()?;
    // Newer servers refuse the token as a query parameter.
    request
        .headers_mut()
        .insert("Authorization", authorization.parse()?);
    let uri = request.uri();
    let tls = uri.scheme_str() == Some("wss");
    let host = uri.host().context("no host in the server address")?;
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let address = (host.trim_matches(['[', ']']), port)
        .to_socket_addrs()?
        .next()
        .with_context(|| format!("{host} has no address"))?;
    let stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
    // Generous for the handshake; shortened once it is done.
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    let connector = if tls {
        Connector::Rustls(Arc::new(tls_config()?))
    } else {
        Connector::Plain
    };
    let (socket, _) = tungstenite::client_tls_with_config(request, stream, None, Some(connector))
        .map_err(|err| anyhow!("WebSocket: {err}"))?;
    let tcp = match socket.get_ref() {
        MaybeTlsStream::Plain(tcp) => tcp,
        MaybeTlsStream::Rustls(tls) => tls.get_ref(),
        _ => bail!("unexpected stream"),
    };
    tcp.set_read_timeout(Some(READ_TIMEOUT))?;
    Ok(socket)
}

/// TLS for servers behind HTTPS, with the same crypto ureq uses.
fn tls_config() -> Result<rustls::ClientConfig> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

#[derive(Debug, PartialEq)]
enum Incoming {
    /// Send a keep-alive this often.
    KeepAlive(Duration),
    Command(Command),
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Envelope {
    message_type: String,
    #[serde(default)]
    data: Value,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct PlayRequest {
    item_ids: Vec<String>,
    start_position_ticks: Option<i64>,
    play_command: String,
    start_index: Option<usize>,
    audio_stream_index: Option<i32>,
    subtitle_stream_index: Option<i32>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct PlaystateRequest {
    command: String,
    seek_position_ticks: Option<i64>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct GeneralCommand {
    name: String,
    /// Values are strings, e.g. {"Volume": "50"}.
    arguments: HashMap<String, Value>,
}

impl GeneralCommand {
    fn argument(&self, name: &str) -> Option<String> {
        match self.arguments.get(name)? {
            Value::String(s) => Some(s.clone()),
            Value::Null => None,
            other => Some(other.to_string()),
        }
    }

    fn number(&self, name: &str) -> Option<i32> {
        self.argument(name)?.trim().parse().ok()
    }
}

fn parse(text: &str) -> Option<Incoming> {
    let envelope: Envelope = serde_json::from_str(text).ok()?;
    let command = match envelope.message_type.as_str() {
        "ForceKeepAlive" => {
            // The server drops sessions silent for this long; send at half.
            let seconds = envelope.data.as_u64().unwrap_or(60).max(10);
            return Some(Incoming::KeepAlive(Duration::from_secs(seconds / 2)));
        }
        "Play" => {
            let play: PlayRequest = serde_json::from_value(envelope.data).ok()?;
            if play.item_ids.is_empty() {
                return None;
            }
            Command::Play {
                mode: match play.play_command.as_str() {
                    "PlayNext" => PlayMode::Next,
                    "PlayLast" => PlayMode::Last,
                    _ => PlayMode::Now,
                },
                start_index: play.start_index.unwrap_or(0).min(play.item_ids.len() - 1),
                ids: play.item_ids,
                position_ticks: play.start_position_ticks.filter(|t| *t > 0),
                audio_index: play.audio_stream_index,
                subtitle_index: play.subtitle_stream_index,
            }
        }
        "Playstate" => {
            let state: PlaystateRequest = serde_json::from_value(envelope.data).ok()?;
            match state.command.as_str() {
                "Stop" => Command::Stop,
                "Pause" => Command::Pause,
                "Unpause" => Command::Unpause,
                "PlayPause" => Command::PlayPause,
                "NextTrack" => Command::NextTrack,
                "PreviousTrack" => Command::PreviousTrack,
                "Seek" => Command::Seek(state.seek_position_ticks?),
                "Rewind" => Command::Rewind,
                "FastForward" => Command::FastForward,
                _ => return None,
            }
        }
        "GeneralCommand" => {
            let general: GeneralCommand = serde_json::from_value(envelope.data).ok()?;
            match general.name.as_str() {
                "MoveUp" => Command::Key(RemoteKey::Up),
                "MoveDown" => Command::Key(RemoteKey::Down),
                "MoveLeft" => Command::Key(RemoteKey::Left),
                "MoveRight" => Command::Key(RemoteKey::Right),
                "Select" => Command::Key(RemoteKey::Select),
                "Back" => Command::Key(RemoteKey::Back),
                "GoHome" => Command::Key(RemoteKey::Home),
                "DisplayContent" => Command::Show(general.argument("ItemId")?),
                "DisplayMessage" => {
                    let text = general.argument("Text").unwrap_or_default();
                    Command::Message(match general.argument("Header") {
                        Some(header) if !header.is_empty() && !text.is_empty() => {
                            format!("{header}: {text}")
                        }
                        Some(header) if !header.is_empty() => header,
                        _ if !text.is_empty() => text,
                        _ => return None,
                    })
                }
                "SetVolume" => {
                    Command::Volume(Volume::Set(general.number("Volume")?.clamp(0, 100)))
                }
                "VolumeUp" => Command::Volume(Volume::Up),
                "VolumeDown" => Command::Volume(Volume::Down),
                "Mute" => Command::Volume(Volume::Mute),
                "Unmute" => Command::Volume(Volume::Unmute),
                "ToggleMute" => Command::Volume(Volume::ToggleMute),
                "SetAudioStreamIndex" => Command::AudioTrack(general.number("Index")?),
                "SetSubtitleStreamIndex" => Command::SubtitleTrack(general.number("Index")?),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(Incoming::Command(command))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(json: &str) -> Option<Command> {
        match parse(json)? {
            Incoming::Command(command) => Some(command),
            Incoming::KeepAlive(_) => None,
        }
    }

    #[test]
    fn parses_play() {
        assert_eq!(
            command(
                r#"{"MessageType":"Play","MessageId":"x","Data":{"ItemIds":["a","b","c"],
                "StartPositionTicks":600000000,"PlayCommand":"PlayNow","StartIndex":1,
                "AudioStreamIndex":2,"SubtitleStreamIndex":null,"ControllingUserId":"u"}}"#
            ),
            Some(Command::Play {
                ids: vec!["a".into(), "b".into(), "c".into()],
                mode: PlayMode::Now,
                start_index: 1,
                position_ticks: Some(600_000_000),
                audio_index: Some(2),
                subtitle_index: None,
            })
        );
        let Some(Command::Play { mode, .. }) =
            command(r#"{"MessageType":"Play","Data":{"ItemIds":["a"],"PlayCommand":"PlayLast"}}"#)
        else {
            panic!("not a play command");
        };
        assert_eq!(mode, PlayMode::Last);
        assert_eq!(
            command(r#"{"MessageType":"Play","Data":{"ItemIds":[]}}"#),
            None
        );
    }

    #[test]
    fn parses_playstate_and_general_commands() {
        assert_eq!(
            command(
                r#"{"MessageType":"Playstate","Data":{"Command":"Seek","SeekPositionTicks":10}}"#
            ),
            Some(Command::Seek(10))
        );
        assert_eq!(
            command(r#"{"MessageType":"Playstate","Data":{"Command":"PlayPause"}}"#),
            Some(Command::PlayPause)
        );
        assert_eq!(
            command(
                r#"{"MessageType":"GeneralCommand","Data":{"Name":"SetVolume","Arguments":{"Volume":"35"}}}"#
            ),
            Some(Command::Volume(Volume::Set(35)))
        );
        assert_eq!(
            command(
                r#"{"MessageType":"GeneralCommand","Data":{"Name":"SetSubtitleStreamIndex","Arguments":{"Index":"-1"}}}"#
            ),
            Some(Command::SubtitleTrack(-1))
        );
        assert_eq!(
            command(
                r#"{"MessageType":"GeneralCommand","Data":{"Name":"DisplayMessage","Arguments":{"Header":"Hi","Text":"there"}}}"#
            ),
            Some(Command::Message("Hi: there".into()))
        );
        assert_eq!(
            command(
                r#"{"MessageType":"GeneralCommand","Data":{"Name":"MoveLeft","Arguments":{}}}"#
            ),
            Some(Command::Key(RemoteKey::Left))
        );
        assert_eq!(
            command(r#"{"MessageType":"UserDataChanged","Data":{}}"#),
            None
        );
    }

    #[test]
    fn keeps_alive_at_half_the_servers_timeout() {
        assert_eq!(
            parse(r#"{"MessageType":"ForceKeepAlive","Data":60}"#),
            Some(Incoming::KeepAlive(Duration::from_secs(30)))
        );
    }
}
