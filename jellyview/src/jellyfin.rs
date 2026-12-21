//! Minimal blocking Jellyfin REST client.
//!
//! All calls are blocking; the UI runs them on the worker pool in [`crate::net`].

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use ureq::Agent;

const CLIENT_NAME: &str = "Jellyview";
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Jellyfin durations are in 100ns ticks.
pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// A logged-in session, persisted between runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub server: String,
    pub user_id: String,
    pub user_name: String,
    pub token: String,
    pub device_id: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UserData {
    pub played: bool,
    pub played_percentage: Option<f64>,
    pub playback_position_ticks: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Item {
    pub id: String,
    pub name: String,
    #[serde(rename = "Type")]
    pub kind: String,
    pub is_folder: bool,
    pub collection_type: Option<String>,
    pub media_type: Option<String>,
    pub overview: Option<String>,
    pub production_year: Option<i32>,
    pub run_time_ticks: Option<i64>,
    pub series_name: Option<String>,
    pub series_id: Option<String>,
    pub index_number: Option<i32>,
    pub parent_index_number: Option<i32>,
    pub community_rating: Option<f32>,
    pub official_rating: Option<String>,
    pub image_tags: HashMap<String, String>,
    pub backdrop_image_tags: Vec<String>,
    pub parent_backdrop_item_id: Option<String>,
    pub parent_backdrop_image_tags: Vec<String>,
    pub parent_logo_item_id: Option<String>,
    pub parent_logo_image_tag: Option<String>,
    pub parent_thumb_item_id: Option<String>,
    pub parent_thumb_image_tag: Option<String>,
    pub genres: Vec<String>,
    pub user_data: Option<UserData>,
    /// Requested with ITEM_FIELDS; None when a call didn't ask for it.
    pub child_count: Option<i32>,
    /// Only filled by [`Client::media_streams`].
    pub media_streams: Vec<MediaStream>,
}

/// One video, audio or subtitle stream of an item's file, or a subtitle file
/// stored next to it on the server (`is_external`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct MediaStream {
    #[serde(rename = "Type")]
    pub kind: String,
    pub index: i32,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub display_title: Option<String>,
    pub is_external: bool,
    pub is_forced: bool,
}

/// The user's playback preferences from their Jellyfin profile.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UserConfiguration {
    /// ISO 639-2 code, e.g. "eng"; empty or None for no preference.
    pub audio_language_preference: Option<String>,
    pub subtitle_language_preference: Option<String>,
    /// "Default", "Always", "OnlyForced", "None" or "Smart".
    pub subtitle_mode: Option<String>,
}

/// A subtitle file a server plugin (e.g. Open Subtitles) can download.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RemoteSubtitle {
    pub id: String,
    pub name: Option<String>,
    pub provider_name: Option<String>,
    pub format: Option<String>,
    pub download_count: Option<i64>,
    pub is_hash_match: Option<bool>,
    pub hearing_impaired: Option<bool>,
    pub forced: Option<bool>,
    pub machine_translated: Option<bool>,
    pub ai_translated: Option<bool>,
    pub three_letter_iso_language_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserDto {
    #[serde(default)]
    configuration: UserConfiguration,
}

/// The kinds of artwork Jellyfin keeps per item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    /// Poster (films, series) or still (episodes).
    Primary,
    /// Wide background art.
    Backdrop,
    /// Transparent title logo.
    Logo,
    /// 16:9 landscape card art.
    Thumb,
}

impl ImageKind {
    fn api_name(self) -> &'static str {
        match self {
            Self::Primary => "Primary",
            Self::Backdrop => "Backdrop",
            Self::Logo => "Logo",
            Self::Thumb => "Thumb",
        }
    }
}

/// One image on the server: whose it is, which kind, and its cache tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRef {
    pub item_id: String,
    pub kind: ImageKind,
    pub tag: String,
}

/// How large to fetch an image (the server scales it down).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageSize {
    Height(u32),
    Width(u32),
    /// Scaled down to fit within the box, keeping its shape.
    Fit {
        width: u32,
        height: u32,
    },
}

impl Item {
    fn own_image(&self, kind: ImageKind) -> Option<ImageRef> {
        let tag = match kind {
            ImageKind::Backdrop => self.backdrop_image_tags.first(),
            _ => self.image_tags.get(kind.api_name()),
        }?;
        Some(ImageRef {
            item_id: self.id.clone(),
            kind,
            tag: tag.clone(),
        })
    }

    fn parent_image(
        &self,
        kind: ImageKind,
        id: &Option<String>,
        tag: Option<&String>,
    ) -> Option<ImageRef> {
        Some(ImageRef {
            item_id: id.clone()?,
            kind,
            tag: tag?.clone(),
        })
    }

    pub fn primary_image(&self) -> Option<ImageRef> {
        self.own_image(ImageKind::Primary)
    }

    /// Background art; episodes and seasons use their series'.
    pub fn backdrop_image(&self) -> Option<ImageRef> {
        self.own_image(ImageKind::Backdrop).or_else(|| {
            self.parent_image(
                ImageKind::Backdrop,
                &self.parent_backdrop_item_id,
                self.parent_backdrop_image_tags.first(),
            )
        })
    }

    /// Title logo; episodes and seasons use their series'.
    pub fn logo_image(&self) -> Option<ImageRef> {
        self.own_image(ImageKind::Logo).or_else(|| {
            self.parent_image(
                ImageKind::Logo,
                &self.parent_logo_item_id,
                self.parent_logo_image_tag.as_ref(),
            )
        })
    }

    /// Landscape art for wide cards: an episode's still, else thumb, else backdrop.
    pub fn landscape_image(&self) -> Option<ImageRef> {
        if (self.kind == "Episode" || self.is_wide())
            && let Some(primary) = self.primary_image()
        {
            return Some(primary);
        }
        self.own_image(ImageKind::Thumb)
            .or_else(|| {
                self.parent_image(
                    ImageKind::Thumb,
                    &self.parent_thumb_item_id,
                    self.parent_thumb_image_tag.as_ref(),
                )
            })
            .or_else(|| self.backdrop_image())
            .or_else(|| self.primary_image())
    }

    /// Something mpv can play directly (as opposed to a folder to browse into).
    pub fn is_playable(&self) -> bool {
        !self.is_folder && matches!(self.media_type.as_deref(), Some("Video") | Some("Audio"))
    }

    pub fn is_audio(&self) -> bool {
        self.media_type.as_deref() == Some("Audio")
    }

    /// Episodes, libraries and loose videos use 16:9 thumbnails; everything else 2:3 posters.
    pub fn is_wide(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "Episode" | "CollectionFolder" | "UserView" | "Video" | "TvChannel"
        ) || (self.kind == "Folder" && self.collection_type.is_some())
    }

    pub fn resume_position_ticks(&self) -> i64 {
        self.user_data
            .as_ref()
            .map(|d| d.playback_position_ticks)
            .unwrap_or(0)
    }

    pub fn progress(&self) -> Option<f32> {
        let data = self.user_data.as_ref()?;
        if data.playback_position_ticks > 0 {
            let total = self.run_time_ticks.filter(|t| *t > 0)?;
            Some((data.playback_position_ticks as f64 / total as f64).clamp(0.0, 1.0) as f32)
        } else {
            None
        }
    }

    /// The two lines under a card: the series and "S1:E3 · Title" for episodes,
    /// otherwise the name and the year.
    pub fn card_lines(&self) -> (String, Option<String>) {
        if self.kind == "Episode"
            && let Some(series) = &self.series_name
        {
            let episode = match (self.parent_index_number, self.index_number) {
                (Some(s), Some(e)) => format!("S{s}:E{e} · {}", self.name),
                _ => self.name.clone(),
            };
            return (series.clone(), Some(episode));
        }
        (self.name.clone(), self.subtitle())
    }

    /// Secondary line shown under a card: "S1:E3 · Series" for episodes, the year for films.
    pub fn subtitle(&self) -> Option<String> {
        match self.kind.as_str() {
            "Episode" => {
                let mut parts = Vec::new();
                if let (Some(s), Some(e)) = (self.parent_index_number, self.index_number) {
                    parts.push(format!("S{s}:E{e}"));
                }
                if let Some(series) = &self.series_name {
                    parts.push(series.clone());
                }
                (!parts.is_empty()).then(|| parts.join(" · "))
            }
            _ => self.production_year.map(|y| y.to_string()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ItemsResponse {
    items: Vec<Item>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AuthResponse {
    user: AuthUser,
    access_token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AuthUser {
    id: String,
    name: String,
}

#[derive(Clone, Debug)]
pub struct PlaybackReport {
    pub item_id: String,
    pub position_ticks: i64,
    pub paused: bool,
    /// mpv's volume, 0 to 100.
    pub volume: i32,
    pub muted: bool,
    /// The playing item, then what plays after it.
    pub queue: Vec<String>,
}

/// Fields requested for every item listing.
const ITEM_FIELDS: &str = "Overview,Genres,PrimaryImageAspectRatio,MediaSourceCount,ChildCount";
/// Artwork requested for every item listing (one of each).
const IMAGE_TYPES: &str = "Primary,Backdrop,Logo,Thumb";

#[derive(Clone)]
pub struct Client {
    agent: Agent,
    pub session: Session,
}

fn agent() -> Agent {
    Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(60)))
        .user_agent(format!("{CLIENT_NAME}/{CLIENT_VERSION}"))
        .build()
        .into()
}

/// The name Jellyfin's apps show for this player: the machine's hostname.
fn device_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|name| name.trim().replace('"', ""))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| std::env::consts::OS.to_string())
}

fn auth_header(device_id: &str, token: Option<&str>) -> String {
    let device = device_name();
    let mut header = format!(
        r#"MediaBrowser Client="{CLIENT_NAME}", Device="{device}", DeviceId="{device_id}", Version="{CLIENT_VERSION}""#
    );
    if let Some(token) = token {
        header.push_str(&format!(r#", Token="{token}""#));
    }
    header
}

/// Drops plain folders the server found nothing playable in (e.g. a movie
/// folder whose video was deleted or is still an archive): opening one would
/// only show an empty page.
fn without_empty_folders(mut items: Vec<Item>) -> Vec<Item> {
    items.retain(|item| !(item.kind == "Folder" && item.child_count == Some(0)));
    items
}

/// Subtitle search and download errors, worded for the TV.
fn subtitle_error(err: ureq::Error) -> anyhow::Error {
    match err {
        ureq::Error::StatusCode(401 | 403) => anyhow::anyhow!(
            "Not allowed: enable \"Allow subtitle management\" for this user in Jellyfin"
        ),
        ureq::Error::StatusCode(404) => {
            anyhow::anyhow!("No subtitle plugin on the server, e.g. Open Subtitles")
        }
        ureq::Error::StatusCode(code) => anyhow::anyhow!("The server answered {code}"),
        other => anyhow::Error::new(other).context("Could not reach the server"),
    }
}

/// Accepts "jellyfin.local:8096", "http://host/jellyfin/" etc.
pub fn normalize_server_url(input: &str) -> Result<String> {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("Enter a server address");
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("http://{trimmed}"))
    }
}

/// Logs in with a username and password and returns a new session.
pub fn authenticate(
    server: &str,
    username: &str,
    password: &str,
    device_id: &str,
) -> Result<Session> {
    let server = normalize_server_url(server)?;
    let response = agent()
        .post(format!("{server}/Users/AuthenticateByName"))
        .header("Authorization", auth_header(device_id, None))
        .send_json(serde_json::json!({ "Username": username, "Pw": password }))
        .map_err(|err| match err {
            ureq::Error::StatusCode(401) => anyhow::anyhow!("Wrong username or password"),
            other => anyhow::Error::new(other).context(format!("Could not reach {server}")),
        })?;
    session_from(response, server, device_id)
}

fn session_from(
    mut response: ureq::http::Response<ureq::Body>,
    server: String,
    device_id: &str,
) -> Result<Session> {
    let auth: AuthResponse = response
        .body_mut()
        .read_json()
        .context("Unexpected response from server; is this a Jellyfin server?")?;
    Ok(Session {
        server,
        user_id: auth.user.id,
        user_name: auth.user.name,
        token: auth.access_token,
        device_id: device_id.to_string(),
    })
}

/// What a server says about itself without signing in.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ServerInfo {
    pub server_name: String,
    pub id: String,
}

/// Checks that `server` is a Jellyfin server that answers, with a short timeout.
pub fn server_info(server: &str) -> Result<ServerInfo> {
    let agent: Agent = Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .user_agent(format!("{CLIENT_NAME}/{CLIENT_VERSION}"))
        .build()
        .into();
    agent
        .get(format!("{server}/System/Info/Public"))
        .call()
        .with_context(|| format!("Could not reach {server}"))?
        .body_mut()
        .read_json()
        .context("Unexpected response from server; is this a Jellyfin server?")
}

/// A Quick Connect request: the code the user approves, and the secret that
/// then signs this device in.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct QuickConnect {
    pub code: String,
    pub secret: String,
    pub authenticated: bool,
}

/// Whether the server has Quick Connect turned on (Dashboard -> General).
pub fn quick_connect_enabled(server: &str) -> Result<bool> {
    Ok(agent()
        .get(format!("{server}/QuickConnect/Enabled"))
        .call()?
        .body_mut()
        .read_json()?)
}

/// Starts a Quick Connect request; show its code to the user.
pub fn quick_connect_start(server: &str, device_id: &str) -> Result<QuickConnect> {
    Ok(agent()
        .post(format!("{server}/QuickConnect/Initiate"))
        .header("Authorization", auth_header(device_id, None))
        .send_empty()?
        .body_mut()
        .read_json()?)
}

/// Whether the user has approved the request yet.
pub fn quick_connect_approved(server: &str, device_id: &str, secret: &str) -> Result<bool> {
    let state: QuickConnect = agent()
        .get(format!("{server}/QuickConnect/Connect"))
        .query("Secret", secret)
        .header("Authorization", auth_header(device_id, None))
        .call()?
        .body_mut()
        .read_json()?;
    Ok(state.authenticated)
}

/// Signs in with an approved Quick Connect request.
pub fn authenticate_quick_connect(server: &str, device_id: &str, secret: &str) -> Result<Session> {
    let response = agent()
        .post(format!("{server}/Users/AuthenticateWithQuickConnect"))
        .header("Authorization", auth_header(device_id, None))
        .send_json(serde_json::json!({ "Secret": secret }))?;
    session_from(response, server.to_string(), device_id)
}

/// A server that answered on the local network.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FoundServer {
    pub id: String,
    pub name: String,
    pub address: String,
}

/// Asks the local network for Jellyfin servers: they answer a UDP broadcast on
/// port 7359. Servers in a container without host networking don't.
pub fn discover(wait: Duration) -> Result<Vec<FoundServer>> {
    use std::net::UdpSocket;
    use std::time::Instant;

    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_broadcast(true)?;
    socket.send_to(b"who is JellyfinServer?", "255.255.255.255:7359")?;
    let deadline = Instant::now() + wait;
    let mut found: Vec<FoundServer> = Vec::new();
    let mut buf = [0u8; 2048];
    while let Some(left) = deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
    {
        socket.set_read_timeout(Some(left))?;
        let Ok((len, _)) = socket.recv_from(&mut buf) else {
            break;
        };
        if let Ok(server) = serde_json::from_slice::<FoundServer>(&buf[..len])
            && !found.iter().any(|f| f.id == server.id)
        {
            found.push(server);
        }
    }
    Ok(found)
}

impl Client {
    pub fn new(session: Session) -> Self {
        Self {
            agent: agent(),
            session,
        }
    }

    fn get_items(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<Item>> {
        let s = &self.session;
        let mut request = self
            .agent
            .get(format!("{}{path}", s.server))
            .header("Authorization", auth_header(&s.device_id, Some(&s.token)));
        for (key, value) in query {
            request = request.query(*key, *value);
        }
        let mut response = request
            .call()
            .with_context(|| format!("GET {path} failed"))?;
        let body: ItemsResponse = response.body_mut().read_json()?;
        Ok(without_empty_folders(body.items))
    }

    /// Like `get_items`, for endpoints that return a bare JSON array.
    fn get_item_list(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<Item>> {
        let s = &self.session;
        let mut request = self
            .agent
            .get(format!("{}{path}", s.server))
            .header("Authorization", auth_header(&s.device_id, Some(&s.token)));
        for (key, value) in query {
            request = request.query(*key, *value);
        }
        let mut response = request
            .call()
            .with_context(|| format!("GET {path} failed"))?;
        Ok(without_empty_folders(response.body_mut().read_json()?))
    }

    /// The next unwatched episode of each series in progress.
    pub fn next_up(&self) -> Result<Vec<Item>> {
        self.get_items(
            "/Shows/NextUp",
            &[
                ("userId", &self.session.user_id),
                ("limit", "24"),
                ("fields", ITEM_FIELDS),
                ("enableImageTypes", IMAGE_TYPES),
                ("imageTypeLimit", "1"),
                ("enableResumable", "false"),
            ],
        )
    }

    /// Recently added items in a library (new episodes grouped by series).
    pub fn latest(&self, parent_id: &str) -> Result<Vec<Item>> {
        self.get_item_list(
            "/Items/Latest",
            &[
                ("userId", &self.session.user_id),
                ("parentId", parent_id),
                ("limit", "24"),
                ("fields", ITEM_FIELDS),
                ("enableImageTypes", IMAGE_TYPES),
                ("imageTypeLimit", "1"),
            ],
        )
    }

    /// The user's libraries (Movies, Shows, Music, ...).
    pub fn views(&self) -> Result<Vec<Item>> {
        self.get_items("/UserViews", &[("userId", &self.session.user_id)])
    }

    /// Partially watched items.
    pub fn resume(&self) -> Result<Vec<Item>> {
        self.get_items(
            "/UserItems/Resume",
            &[
                ("userId", &self.session.user_id),
                ("limit", "24"),
                ("fields", ITEM_FIELDS),
                ("mediaTypes", "Video"),
                ("enableImageTypes", IMAGE_TYPES),
            ],
        )
    }

    /// Children of a library, series, season, box set or folder.
    pub fn children(&self, parent_id: &str) -> Result<Vec<Item>> {
        self.get_items(
            "/Items",
            &[
                ("userId", &self.session.user_id),
                ("parentId", parent_id),
                ("sortBy", "ParentIndexNumber,IndexNumber,SortName"),
                ("sortOrder", "Ascending"),
                ("fields", ITEM_FIELDS),
                ("enableImageTypes", IMAGE_TYPES),
                ("imageTypeLimit", "1"),
            ],
        )
    }

    /// Random movies and shows that have background art, for the screensaver.
    pub fn random_backdrops(&self) -> Result<Vec<Item>> {
        self.get_items(
            "/Items",
            &[
                ("userId", &self.session.user_id),
                ("recursive", "true"),
                ("includeItemTypes", "Movie,Series"),
                ("imageTypes", "Backdrop"),
                ("sortBy", "Random"),
                ("limit", "50"),
                ("enableImageTypes", "Backdrop,Logo"),
                ("imageTypeLimit", "1"),
            ],
        )
    }

    pub fn search(&self, term: &str) -> Result<Vec<Item>> {
        self.get_items(
            "/Items",
            &[
                ("userId", &self.session.user_id),
                ("searchTerm", term),
                ("recursive", "true"),
                ("limit", "60"),
                ("includeItemTypes", "Movie,Series"),
                ("fields", ITEM_FIELDS),
                ("enableImageTypes", IMAGE_TYPES),
            ],
        )
    }

    /// Downloads an image (scaled server-side) to `dest`. Logos stay PNG to keep
    /// their transparency; everything else comes as JPEG.
    pub fn download_image(&self, image: &ImageRef, size: ImageSize, dest: &Path) -> Result<()> {
        let size = match size {
            ImageSize::Height(h) => format!("fillHeight={h}"),
            ImageSize::Width(w) => format!("fillWidth={w}"),
            ImageSize::Fit { width, height } => format!("maxWidth={width}&maxHeight={height}"),
        };
        let format = match image.kind {
            ImageKind::Logo => "Png",
            _ => "Jpg",
        };
        let url = format!(
            "{}/Items/{}/Images/{}?{size}&quality=85&format={format}&tag={}",
            self.session.server,
            image.item_id,
            image.kind.api_name(),
            image.tag,
        );
        let mut response = self.agent.get(&url).call()?;
        let bytes = response
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_vec()?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Write atomically so a half-downloaded file is never decoded.
        let tmp = dest.with_extension("part");
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, dest)?;
        Ok(())
    }

    /// The original file, streamed as-is. The player decodes it; the server never
    /// transcodes.
    pub fn stream_url(&self, item: &Item) -> String {
        let s = &self.session;
        let kind = if item.is_audio() { "Audio" } else { "Videos" };
        let id = urlencoding::encode(&item.id);
        format!(
            "{}/{kind}/{id}/stream?static=true&mediaSourceId={id}&api_key={}",
            s.server,
            urlencoding::encode(&s.token)
        )
    }

    /// The streams in an item's file plus the server's external subtitle files.
    pub fn media_streams(&self, id: &str) -> Result<Vec<MediaStream>> {
        let items = self.get_items(
            "/Items",
            &[
                ("userId", &self.session.user_id),
                ("ids", id),
                ("fields", "MediaStreams"),
            ],
        )?;
        Ok(items
            .into_iter()
            .next()
            .map(|i| i.media_streams)
            .unwrap_or_default())
    }

    /// An external subtitle file in its own format, for the player to load.
    pub fn subtitle_url(&self, item: &Item, stream: &MediaStream) -> String {
        let s = &self.session;
        let format = match stream.codec.as_deref().unwrap_or("srt") {
            "subrip" => "srt",
            "webvtt" => "vtt",
            "pgssub" => "sup",
            other => other,
        };
        let id = urlencoding::encode(&item.id);
        format!(
            "{}/Videos/{id}/{id}/Subtitles/{}/Stream.{format}?api_key={}",
            s.server,
            stream.index,
            urlencoding::encode(&s.token)
        )
    }

    /// The user's playback preferences (audio and subtitle languages).
    pub fn user_configuration(&self) -> Result<UserConfiguration> {
        let s = &self.session;
        let path = format!("/Users/{}", s.user_id);
        let mut response = self
            .agent
            .get(format!("{}{path}", s.server))
            .header("Authorization", auth_header(&s.device_id, Some(&s.token)))
            .call()
            .with_context(|| format!("GET {path} failed"))?;
        let user: UserDto = response.body_mut().read_json()?;
        Ok(user.configuration)
    }

    /// Asks the server's subtitle plugins for `item`'s subtitles in `language`
    /// (ISO 639-2, e.g. "swe").
    pub fn search_subtitles(&self, item_id: &str, language: &str) -> Result<Vec<RemoteSubtitle>> {
        let s = &self.session;
        let path = format!(
            "/Items/{}/RemoteSearch/Subtitles/{}",
            urlencoding::encode(item_id),
            urlencoding::encode(language)
        );
        let mut response = self
            .agent
            .get(format!("{}{path}", s.server))
            .header("Authorization", auth_header(&s.device_id, Some(&s.token)))
            .call()
            .map_err(subtitle_error)?;
        Ok(response.body_mut().read_json()?)
    }

    /// Has the server download a search result and store it with the item, then
    /// returns the file itself so playback can use it right away.
    pub fn download_subtitle(&self, item_id: &str, subtitle_id: &str) -> Result<Vec<u8>> {
        let s = &self.session;
        let auth = auth_header(&s.device_id, Some(&s.token));
        let id = urlencoding::encode(subtitle_id);
        self.agent
            .post(format!(
                "{}/Items/{}/RemoteSearch/Subtitles/{id}",
                s.server,
                urlencoding::encode(item_id)
            ))
            .header("Authorization", &auth)
            .send_empty()
            .map_err(subtitle_error)?;
        let mut response = self
            .agent
            .get(format!("{}/Providers/Subtitles/Subtitles/{id}", s.server))
            .header("Authorization", &auth)
            .call()
            .map_err(subtitle_error)?;
        Ok(response
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_vec()?)
    }

    /// Fetches one item fresh (e.g. to update its resume position after playback).
    pub fn item(&self, id: &str) -> Result<Vec<Item>> {
        self.get_items(
            "/Items",
            &[
                ("userId", &self.session.user_id),
                ("ids", id),
                ("fields", ITEM_FIELDS),
                ("enableImageTypes", IMAGE_TYPES),
            ],
        )
    }

    /// Items by id, in the order given (the server returns them in its own).
    pub fn items(&self, ids: &[String]) -> Result<Vec<Item>> {
        let joined = ids.join(",");
        let mut items = self.get_items(
            "/Items",
            &[
                ("userId", &self.session.user_id),
                ("ids", &joined),
                ("fields", ITEM_FIELDS),
                ("enableImageTypes", IMAGE_TYPES),
            ],
        )?;
        items.sort_by_key(|item| ids.iter().position(|id| *id == item.id));
        Ok(items)
    }

    /// The episode after `episode` in its series, across seasons; None after the
    /// last one.
    pub fn next_episode(&self, episode: &Item) -> Result<Option<Item>> {
        let Some(series) = &episode.series_id else {
            return Ok(None);
        };
        let episodes = self.get_items(
            &format!("/Shows/{series}/Episodes"),
            &[
                ("userId", &self.session.user_id),
                ("startItemId", &episode.id),
                ("isMissing", "false"),
                ("limit", "2"),
                ("fields", ITEM_FIELDS),
                ("enableImageTypes", IMAGE_TYPES),
            ],
        )?;
        Ok(episodes.into_iter().find(|e| e.id != episode.id))
    }

    /// Where the item's credits start, in seconds, if the server knows (its
    /// "Outro" media segment, e.g. from the Intro Skipper plugin).
    pub fn credits_start(&self, id: &str) -> Result<Option<f64>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Segment {
            start_ticks: i64,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Segments {
            #[serde(default)]
            items: Vec<Segment>,
        }
        let s = &self.session;
        let segments: Segments = self
            .agent
            .get(format!("{}/MediaSegments/{id}", s.server))
            .query("includeSegmentTypes", "Outro")
            .header("Authorization", auth_header(&s.device_id, Some(&s.token)))
            .call()?
            .body_mut()
            .read_json()?;
        Ok(segments
            .items
            .iter()
            .map(|segment| segment.start_ticks as f64 / TICKS_PER_SECOND as f64)
            .reduce(f64::min))
    }

    /// Marks the item watched.
    pub fn mark_played(&self, id: &str) -> Result<()> {
        let s = &self.session;
        let post = |path: String| {
            self.agent
                .post(format!("{}{path}", s.server))
                .header("Authorization", auth_header(&s.device_id, Some(&s.token)))
                .send_empty()
        };
        match post(format!("/UserPlayedItems/{id}?userId={}", s.user_id)) {
            // Servers before 10.9 only know the older path.
            Err(ureq::Error::StatusCode(404)) => {
                post(format!("/Users/{}/PlayedItems/{id}", s.user_id))?;
            }
            other => {
                other?;
            }
        }
        Ok(())
    }

    /// Tells the server this session can be controlled remotely: Jellyfin's
    /// apps then list it as a player to play to (see [`crate::cast`]).
    pub fn post_capabilities(&self, commands: &[&str]) -> Result<()> {
        let s = &self.session;
        self.agent
            .post(format!("{}/Sessions/Capabilities/Full", s.server))
            .header("Authorization", auth_header(&s.device_id, Some(&s.token)))
            .send_json(serde_json::json!({
                "PlayableMediaTypes": ["Video", "Audio"],
                "SupportedCommands": commands,
                "SupportsMediaControl": true,
            }))
            .context("posting capabilities failed")?;
        Ok(())
    }

    /// The server's WebSocket for this session's remote control messages.
    pub fn socket_url(&self) -> String {
        let s = &self.session;
        let base = match s.server.split_once("://") {
            Some(("https", rest)) => format!("wss://{rest}"),
            Some((_, rest)) => format!("ws://{rest}"),
            None => format!("ws://{}", s.server),
        };
        format!(
            "{base}/socket?deviceId={}",
            urlencoding::encode(&s.device_id)
        )
    }

    /// The Authorization header that signs requests in as this session.
    pub fn authorization(&self) -> String {
        auth_header(&self.session.device_id, Some(&self.session.token))
    }

    /// Reports playback state so resume points and "played" marks stay in sync.
    /// `event` is "" (started), "/Progress" or "/Stopped".
    pub fn report_playback(&self, event: &str, report: &PlaybackReport) {
        let s = &self.session;
        let body = serde_json::json!({
            "ItemId": report.item_id,
            "MediaSourceId": report.item_id,
            "PositionTicks": report.position_ticks,
            "PlayMethod": "DirectPlay",
            "CanSeek": true,
            "IsPaused": report.paused,
            "VolumeLevel": report.volume,
            "IsMuted": report.muted,
            // What Jellyfin's apps show as this player's queue.
            "NowPlayingQueue": report.queue.iter().map(|id| {
                serde_json::json!({ "Id": id, "PlaylistItemId": id })
            }).collect::<Vec<_>>(),
        });
        let result = self
            .agent
            .post(format!("{}/Sessions/Playing{event}", s.server))
            .header("Authorization", auth_header(&s.device_id, Some(&s.token)))
            .send_json(body);
        if let Err(err) = result {
            log::warn!("playback report {event:?} failed: {err}");
        }
    }

    /// Best-effort: tells the server the session token is no longer needed.
    pub fn logout(&self) {
        let s = &self.session;
        let _ = self
            .agent
            .post(format!("{}/Sessions/Logout", s.server))
            .header("Authorization", auth_header(&s.device_id, Some(&s.token)))
            .send_empty();
    }
}

/// True when the server rejected our access token.
pub fn is_unauthorized(err: &anyhow::Error) -> bool {
    err.chain().any(|e| {
        matches!(
            e.downcast_ref::<ureq::Error>(),
            Some(ureq::Error::StatusCode(401))
        )
    })
}

#[cfg(test)]
mod empty_folder_tests {
    use super::{Item, without_empty_folders};

    fn item(kind: &str, child_count: Option<i32>) -> Item {
        Item {
            kind: kind.into(),
            child_count,
            ..Item::default()
        }
    }

    #[test]
    fn hides_only_known_empty_plain_folders() {
        let kept = without_empty_folders(vec![
            item("Folder", Some(0)),
            item("Folder", Some(2)),
            item("Folder", None),
            item("Series", Some(0)),
            item("Movie", None),
        ]);
        let kinds: Vec<_> = kept
            .iter()
            .map(|i| (i.kind.as_str(), i.child_count))
            .collect();
        assert_eq!(
            kinds,
            [
                ("Folder", Some(2)),
                ("Folder", None),
                ("Series", Some(0)),
                ("Movie", None)
            ]
        );
    }
}
