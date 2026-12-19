//! The root view: login, home, library browsing, details and playback.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use futures::StreamExt as _;
use gpui::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight, KeyBinding,
    KeyDownEvent, ObjectFit, ScrollHandle, ScrollStrategy, SharedString, Subscription,
    UniformListScrollHandle, Window, actions, div, img, prelude::*, px, relative, rgb, rgba,
    uniform_list,
};

use crate::cec::{self, RemoteKey};
use crate::config;
use crate::hwdec;
use crate::image_cache::lru_image_cache;
use crate::jellyfin::{self, Client, Item, TICKS_PER_SECOND};
use crate::net;
use crate::player::{self, PlayEvent};
use crate::text_field::{FieldEvent, TextField};
use crate::theme::*;

actions!(jellyview, [Quit, Back, Refresh]);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.bind_keys([
        KeyBinding::new("escape", Back, None),
        KeyBinding::new("alt-left", Back, None),
        KeyBinding::new("f5", Refresh, None),
        KeyBinding::new("ctrl-r", Refresh, None),
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
}

/// Decoded posters kept in memory; older ones are re-read from the disk cache.
const IMAGE_CACHE_ITEMS: usize = 160;
/// Server-side scaling target for downloaded images (2x the card height for HiDPI).
const POSTER_FETCH_HEIGHT: u32 = 450;
const WIDE_FETCH_HEIGHT: u32 = 270;

enum Loadable<T> {
    Loading,
    Loaded(T),
    Failed(SharedString),
}

impl<T> Loadable<T> {
    fn from_result(result: anyhow::Result<T>) -> Self {
        match result {
            Ok(value) => Loadable::Loaded(value),
            Err(err) => Loadable::Failed(format!("{err:#}").into()),
        }
    }
}

/// A blocking request that loads a page's items.
type Fetch = Box<dyn FnOnce(&Client) -> anyhow::Result<Vec<Item>> + Send>;

enum PageKind {
    Folder(Item),
    Detail(Item),
    Search(String),
}

struct Page {
    id: usize,
    kind: PageKind,
    items: Loadable<Arc<Vec<Item>>>,
    /// The remote's highlight: index into the page's targets (see `nav_rows`).
    selected: usize,
    scroll: UniformListScrollHandle,
}

impl Page {
    fn title(&self) -> SharedString {
        match &self.kind {
            PageKind::Folder(item) | PageKind::Detail(item) => item.name.clone().into(),
            PageKind::Search(term) => format!("Search: {term}").into(),
        }
    }
}

/// The item currently playing in the external player.
struct NowPlaying {
    title: SharedString,
    decoder: Option<SharedString>,
    pid: Option<u32>,
}

enum ImageState {
    Loading,
    Ready(PathBuf),
    Failed,
}

pub struct JellyView {
    focus_handle: FocusHandle,
    client: Option<Client>,

    server_field: Entity<TextField>,
    user_field: Entity<TextField>,
    pass_field: Entity<TextField>,
    search_field: Entity<TextField>,
    login_error: Option<SharedString>,
    logging_in: bool,

    views: Loadable<Arc<Vec<Item>>>,
    resume: Loadable<Arc<Vec<Item>>>,
    stack: Vec<Page>,
    next_page_id: usize,

    images: HashMap<String, ImageState>,
    image_dir: PathBuf,
    toast: Option<(SharedString, bool)>,
    toast_generation: usize,
    now_playing: Option<NowPlaying>,

    /// Show the remote's highlight; set by the first arrow key.
    remote_active: bool,
    home_selected: usize,
    home_scroll: ScrollHandle,
    resume_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

/// A direction the remote's highlight moves in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl JellyView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = config::load_session();
        let server_text = saved.as_ref().map(|s| s.server.clone()).unwrap_or_default();
        let user_text = saved
            .as_ref()
            .map(|s| s.user_name.clone())
            .unwrap_or_default();

        let server_field = cx.new(|cx| {
            TextField::new("Server, e.g. http://192.168.1.10:8096", cx).with_text(server_text)
        });
        let user_field = cx.new(|cx| TextField::new("Username", cx).with_text(user_text));
        let pass_field = cx.new(|cx| TextField::new("Password", cx).masked());
        let search_field = cx.new(|cx| TextField::new("Search…", cx));

        let mut subscriptions = Vec::new();
        for field in [&server_field, &user_field, &pass_field] {
            subscriptions.push(cx.subscribe_in(field, window, Self::on_login_field_event));
        }
        subscriptions.push(cx.subscribe_in(
            &search_field,
            window,
            |this, field, event: &FieldEvent, window, cx| {
                if let FieldEvent::Submit = event {
                    let term = field.read(cx).text().trim().to_string();
                    if !term.is_empty() {
                        this.open_search(term, window, cx);
                    }
                }
            },
        ));

        let focus_handle = cx.focus_handle();
        let mut this = Self {
            focus_handle: focus_handle.clone(),
            client: None,
            server_field,
            user_field,
            pass_field,
            search_field,
            login_error: None,
            logging_in: false,
            views: Loadable::Loading,
            resume: Loadable::Loading,
            stack: Vec::new(),
            next_page_id: 0,
            images: HashMap::new(),
            image_dir: config::image_cache_dir(),
            toast: None,
            toast_generation: 0,
            now_playing: None,
            remote_active: false,
            home_selected: 0,
            home_scroll: ScrollHandle::new(),
            resume_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        Self::check_hardware_decoding(cx);
        Self::listen_to_tv_remote(window, cx);

        if let Some(session) = saved {
            this.client = Some(Client::new(session));
            this.load_home(window, cx);
            window.focus(&focus_handle, cx);
        } else {
            this.focus_first_empty_login_field(window, cx);
        }
        this
    }

    // ---------------------------------------------------------------- login

    fn on_login_field_event(
        &mut self,
        field: &Entity<TextField>,
        event: &FieldEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FieldEvent::Submit => self.submit_login(window, cx),
            FieldEvent::FocusNext { backwards } => {
                let fields = [&self.server_field, &self.user_field, &self.pass_field];
                let ix = fields.iter().position(|f| *f == field).unwrap_or(0);
                let next = if *backwards {
                    ix + fields.len() - 1
                } else {
                    ix + 1
                } % fields.len();
                window.focus(&fields[next].focus_handle(cx), cx);
            }
            FieldEvent::Changed => {
                if self.login_error.take().is_some() {
                    cx.notify();
                }
            }
        }
    }

    fn focus_first_empty_login_field(&self, window: &mut Window, cx: &mut App) {
        let target = [&self.server_field, &self.user_field, &self.pass_field]
            .into_iter()
            .find(|f| f.read(cx).text().is_empty())
            .unwrap_or(&self.pass_field);
        window.focus(&target.focus_handle(cx), cx);
    }

    fn submit_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.logging_in {
            return;
        }
        let server = self.server_field.read(cx).text().to_string();
        let user = self.user_field.read(cx).text().trim().to_string();
        let pass = self.pass_field.read(cx).text().to_string();
        if user.is_empty() {
            self.login_error = Some("Enter a username".into());
            cx.notify();
            return;
        }

        self.logging_in = true;
        self.login_error = None;
        cx.notify();

        let device_id = config::device_id();
        let rx = net::run(move || jellyfin::authenticate(&server, &user, &pass, &device_id));
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("login cancelled")));
            this.update_in(cx, |this, window, cx| {
                this.logging_in = false;
                match result {
                    Ok(session) => {
                        if let Err(err) = config::save_session(&session) {
                            log::warn!("could not save session: {err:#}");
                        }
                        this.pass_field.update(cx, |f, cx| f.clear(cx));
                        this.client = Some(Client::new(session));
                        this.stack.clear();
                        this.load_home(window, cx);
                        window.focus(&this.focus_handle, cx);
                    }
                    Err(err) => this.login_error = Some(format!("{err:#}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn logout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(client) = self.client.take() {
            drop(net::run(move || client.logout()));
        }
        config::clear_session();
        self.stack.clear();
        self.views = Loadable::Loading;
        self.resume = Loadable::Loading;
        self.images.clear();
        self.search_field.update(cx, |f, cx| f.clear(cx));
        self.focus_first_empty_login_field(window, cx);
        cx.notify();
    }

    /// Called when the server rejects our token.
    fn session_expired(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.logout(window, cx);
        self.login_error = Some("Session expired, please sign in again".into());
    }

    // ------------------------------------------------------------- loading

    fn load_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let views_rx = net::run({
            let client = client.clone();
            move || client.views()
        });
        let resume_rx = net::run(move || client.resume());

        cx.spawn_in(window, async move |this, cx| {
            let views = views_rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update_in(cx, |this, window, cx| {
                if let Err(err) = &views
                    && jellyfin::is_unauthorized(err)
                {
                    this.session_expired(window, cx);
                    return;
                }
                this.views = Loadable::from_result(views.map(Arc::new));
                cx.notify();
            })
            .ok();
            let resume = resume_rx
                .await
                .unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update(cx, |this, cx| {
                this.resume = Loadable::from_result(resume.map(Arc::new));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn push_page(&mut self, kind: PageKind, fetch: Option<Fetch>, cx: &mut Context<Self>) {
        let id = self.next_page_id;
        self.next_page_id += 1;
        let items = if fetch.is_some() {
            Loadable::Loading
        } else {
            Loadable::Loaded(Arc::new(Vec::new()))
        };
        self.stack.push(Page {
            id,
            kind,
            items,
            selected: 0,
            scroll: UniformListScrollHandle::new(),
        });
        if let Some(fetch) = fetch {
            self.load_page(id, fetch, cx);
        }
        cx.notify();
    }

    fn load_page(&mut self, page_id: usize, fetch: Fetch, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let rx = net::run(move || fetch(&client));
        cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update(cx, |this, cx| {
                if let Some(page) = this.stack.iter_mut().find(|p| p.id == page_id) {
                    if let (PageKind::Detail(item), Ok(fresh)) = (&mut page.kind, &result)
                        && let Some(fresh) = fresh.first()
                    {
                        *item = fresh.clone();
                    }
                    page.items = Loadable::from_result(result.map(Arc::new));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn fetch_for(kind: &PageKind) -> Option<Fetch> {
        match kind {
            PageKind::Folder(item) => {
                let id = item.id.clone();
                Some(Box::new(move |c: &Client| c.children(&id)))
            }
            PageKind::Search(term) => {
                let term = term.clone();
                Some(Box::new(move |c: &Client| c.search(&term)))
            }
            PageKind::Detail(item) => {
                let id = item.id.clone();
                Some(Box::new(move |c: &Client| c.item(&id)))
            }
        }
    }

    fn open(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let kind = if item.is_folder {
            PageKind::Folder(item)
        } else {
            PageKind::Detail(item)
        };
        let fetch = Self::fetch_for(&kind);
        self.push_page(kind, fetch, cx);
        window.focus(&self.focus_handle, cx);
    }

    fn open_search(&mut self, term: String, window: &mut Window, cx: &mut Context<Self>) {
        // Replace an existing search page instead of stacking them.
        if matches!(
            self.stack.last().map(|p| &p.kind),
            Some(PageKind::Search(_))
        ) {
            self.stack.pop();
        }
        let kind = PageKind::Search(term);
        let fetch = Self::fetch_for(&kind);
        self.push_page(kind, fetch, cx);
        window.focus(&self.focus_handle, cx);
    }

    fn go_back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        if self.stack.pop().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn go_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stack.clear();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn refresh(&mut self, _: &Refresh, window: &mut Window, cx: &mut Context<Self>) {
        if self.client.is_none() {
            return;
        }
        match self.stack.last_mut() {
            None => {
                self.views = Loadable::Loading;
                self.resume = Loadable::Loading;
                self.load_home(window, cx);
            }
            Some(page) => {
                if let Some(fetch) = Self::fetch_for(&page.kind) {
                    page.items = Loadable::Loading;
                    let id = page.id;
                    self.load_page(id, fetch, cx);
                }
            }
        }
        cx.notify();
    }

    // -------------------------------------------------------------- remote

    /// Feeds TV remote buttons (HDMI-CEC) into `on_remote`.
    fn listen_to_tv_remote(window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut keys) = cec::spawn() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            while let Some(key) = keys.next().await {
                let alive = this
                    .update_in(cx, |this, window, cx| this.on_remote(key, window, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// Arrow keys and Enter on a keyboard work like the remote.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.platform || modifiers.alt || modifiers.shift {
            return;
        }
        let key = match event.keystroke.key.as_str() {
            "up" => RemoteKey::Up,
            "down" => RemoteKey::Down,
            "left" => RemoteKey::Left,
            "right" => RemoteKey::Right,
            "enter" => RemoteKey::Select,
            _ => return,
        };
        if self.client.is_some() && self.now_playing.is_none() {
            self.on_remote(key, window, cx);
            cx.stop_propagation();
        }
    }

    fn on_remote(&mut self, key: RemoteKey, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("remote: {key:?}");
        if self.now_playing.is_some() {
            self.control_player(key, cx);
            return;
        }
        if self.client.is_none() {
            return; // signing in needs a keyboard
        }
        let direction = match key {
            RemoteKey::Up => Some(Direction::Up),
            RemoteKey::Down => Some(Direction::Down),
            RemoteKey::Left => Some(Direction::Left),
            RemoteKey::Right => Some(Direction::Right),
            _ => None,
        };
        match key {
            RemoteKey::Back | RemoteKey::Stop => self.go_back(&Back, window, cx),
            RemoteKey::Home => self.go_home(window, cx),
            RemoteKey::Select | RemoteKey::Play | RemoteKey::PlayPause => {
                if self.remote_active {
                    self.activate_selected(window, cx);
                } else {
                    self.show_highlight(window, cx);
                }
            }
            _ => {}
        }
        if let Some(direction) = direction {
            if self.remote_active {
                self.move_selection(direction, window, cx);
            } else {
                // The first press only shows where the highlight is.
                self.show_highlight(window, cx);
            }
        }
    }

    fn show_highlight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remote_active = true;
        window.focus(&self.focus_handle, cx);
        let selected = self.selected();
        self.select(selected, window, cx);
    }

    /// While mpv plays, the remote controls it over mpv's IPC socket.
    fn control_player(&mut self, key: RemoteKey, cx: &mut Context<Self>) {
        let command: &[&str] = match key {
            RemoteKey::Select | RemoteKey::PlayPause => &["cycle", "pause"],
            RemoteKey::Play => &["set", "pause", "no"],
            RemoteKey::Pause => &["set", "pause", "yes"],
            RemoteKey::Left | RemoteKey::Rewind => &["seek", "-10"],
            RemoteKey::Right | RemoteKey::FastForward => &["seek", "30"],
            RemoteKey::Up => &["seek", "60"],
            RemoteKey::Down => &["seek", "-60"],
            RemoteKey::Back | RemoteKey::Stop | RemoteKey::Home => {
                self.stop_playback(cx);
                return;
            }
        };
        if let Err(err) = player::send_command(command) {
            log::warn!("could not send {command:?} to mpv: {err}");
        }
    }

    /// The selectable targets on the current screen, as row lengths in reading
    /// order. A target's index counts across rows.
    fn nav_rows(&self, window: &Window) -> Vec<usize> {
        let width = window.viewport_size().width.as_f32();
        match self.stack.last() {
            None => {
                let mut rows = Vec::new();
                if let Loadable::Loaded(resume) = &self.resume
                    && !resume.is_empty()
                {
                    rows.push(resume.len());
                }
                if let Loadable::Loaded(views) = &self.views {
                    rows.extend(grid_rows(views.len(), grid_columns(views, width)));
                }
                rows
            }
            Some(Page {
                kind: PageKind::Detail(item),
                ..
            }) => {
                if !item.is_playable() {
                    Vec::new()
                } else if item.resume_position_ticks() / TICKS_PER_SECOND > 0 {
                    vec![2] // Resume, Play from start
                } else {
                    vec![1]
                }
            }
            Some(page) => match &page.items {
                Loadable::Loaded(items) => {
                    grid_rows(items.len(), grid_columns(items, width)).collect()
                }
                _ => Vec::new(),
            },
        }
    }

    fn selected(&self) -> usize {
        match self.stack.last() {
            None => self.home_selected,
            Some(page) => page.selected,
        }
    }

    fn move_selection(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.nav_rows(window);
        let next = step(&rows, self.selected(), direction);
        self.select(next, window, cx);
    }

    /// Highlights target `index` (clamped to the screen) and scrolls it into view.
    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.nav_rows(window);
        let total: usize = rows.iter().sum();
        let index = index.min(total.saturating_sub(1));
        let row = row_of(&rows, index).map_or(0, |(row, _)| row);
        match self.stack.last_mut() {
            None => {
                self.home_selected = index;
                // Children of the home page: [title, resume row, title, libraries],
                // or [title, libraries] when there is nothing to resume.
                let resume_len = self.resume_len();
                if index < resume_len {
                    self.home_scroll.scroll_to_item(0);
                    self.resume_scroll.scroll_to_item(index);
                } else {
                    self.home_scroll
                        .scroll_to_item(if resume_len > 0 { 3 } else { 1 });
                }
            }
            Some(page) => {
                page.selected = index;
                page.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            }
        }
        cx.notify();
    }

    fn resume_len(&self) -> usize {
        match &self.resume {
            Loadable::Loaded(items) => items.len(),
            _ => 0,
        }
    }

    fn activate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.selected();
        let target = match self.stack.last() {
            None => {
                let resume_len = self.resume_len();
                match (&self.resume, &self.views) {
                    (Loadable::Loaded(resume), _) if index < resume_len => {
                        resume.get(index).cloned()
                    }
                    (_, Loadable::Loaded(views)) => views.get(index - resume_len).cloned(),
                    _ => None,
                }
            }
            Some(Page {
                kind: PageKind::Detail(item),
                ..
            }) => {
                if item.is_playable() {
                    let item = item.clone();
                    self.play(&item, index == 1, window, cx);
                }
                return;
            }
            Some(page) => match &page.items {
                Loadable::Loaded(items) => items.get(index).cloned(),
                _ => None,
            },
        };
        if let Some(item) = target {
            self.open(item, window, cx);
        }
    }

    // -------------------------------------------------------------- images

    /// Returns the cached poster for `item`, starting a download if needed.
    fn image_path(&mut self, item: &Item, cx: &mut Context<Self>) -> Option<PathBuf> {
        let tag = item.primary_image_tag()?;
        let height = if item.is_wide() {
            WIDE_FETCH_HEIGHT
        } else {
            POSTER_FETCH_HEIGHT
        };
        let key = format!("{}-{tag}-{height}", item.id);
        match self.images.get(&key) {
            Some(ImageState::Ready(path)) => return Some(path.clone()),
            Some(ImageState::Loading | ImageState::Failed) => return None,
            None => {}
        }

        let path = self.image_dir.join(format!("{key}.jpg"));
        if path.is_file() {
            self.images.insert(key, ImageState::Ready(path.clone()));
            return Some(path);
        }

        let client = self.client.clone()?;
        self.images.insert(key.clone(), ImageState::Loading);
        let (id, tag) = (item.id.clone(), tag.to_string());
        let rx = net::run(move || {
            client
                .download_primary_image(&id, &tag, height, &path)
                .map(|()| path)
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update(cx, |this, cx| {
                let state = match result {
                    Ok(path) => ImageState::Ready(path),
                    Err(err) => {
                        log::debug!("image {key} failed: {err:#}");
                        ImageState::Failed
                    }
                };
                this.images.insert(key, state);
                cx.notify();
            })
            .ok();
        })
        .detach();
        None
    }

    // ------------------------------------------------------------ playback

    fn play(&mut self, item: &Item, from_start: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.now_playing.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let title = item.name.clone();
        self.now_playing = Some(NowPlaying {
            title: title.clone().into(),
            decoder: None,
            pid: None,
        });
        cx.notify();
        let mut events = player::spawn(client, item.clone(), from_start);
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let alive = this
                    .update_in(cx, |this, window, cx| {
                        this.on_play_event(&title, event, window, cx)
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_play_event(
        &mut self,
        title: &str,
        event: PlayEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PlayEvent::Started { pid } => {
                if let Some(np) = &mut self.now_playing {
                    np.pid = Some(pid);
                }
            }
            PlayEvent::Decoder {
                codec,
                hwdec,
                expected_hw,
            } => {
                let codec = codec.unwrap_or_else(|| "video".into());
                let text = match &hwdec {
                    Some(hw) => format!("Hardware decoding {codec} via {hw}"),
                    None => format!("Software decoding {codec}"),
                };
                log::info!("{title}: {text}");
                if let Some(np) = &mut self.now_playing {
                    np.decoder = Some(text.into());
                }
                if hwdec.is_none() && expected_hw {
                    self.show_toast(
                        format!(
                            "“{title}”: {codec} is being decoded in software. Run `jellyview --check-hwdec`."
                        ),
                        true,
                        cx,
                    );
                }
            }
            PlayEvent::Failed(message) => self.show_toast(message, true, cx),
            PlayEvent::Finished => {
                self.now_playing = None;
                // Come back to the front and pick up the new resume position.
                cx.activate(true);
                window.activate_window();
                window.focus(&self.focus_handle, cx);
                self.reload_after_playback(window, cx);
            }
        }
        cx.notify();
    }

    /// Reloads the visible page in place (no loading state) after playback.
    fn reload_after_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Give the server a moment to store the stop report.
        let timer = cx.background_executor().timer(Duration::from_millis(500));
        cx.spawn_in(window, async move |this, cx| {
            timer.await;
            this.update_in(cx, |this, window, cx| match this.stack.last() {
                None => this.load_home(window, cx),
                Some(page) => {
                    if let Some(fetch) = Self::fetch_for(&page.kind) {
                        let id = page.id;
                        this.load_page(id, fetch, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn stop_playback(&mut self, cx: &mut Context<Self>) {
        let Some(pid) = self.now_playing.as_ref().and_then(|np| np.pid) else {
            return;
        };
        if player::send_command(&["quit"]).is_ok() {
            return;
        }
        // mpv saves nothing on SIGTERM that we need; the player thread reports the
        // last known position when the process exits.
        if let Err(err) = std::process::Command::new("kill")
            .arg(pid.to_string())
            .status()
        {
            self.show_toast(format!("Could not stop the player: {err}"), true, cx);
        }
    }

    fn render_now_playing(&self, np: &NowPlaying, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("now-playing")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x000000e6))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(TEXT_DIM))
                    .child("Now playing"),
            )
            .child(
                div()
                    .text_3xl()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(TEXT))
                    .child(np.title.clone()),
            )
            .when_some(np.decoder.clone(), |this, decoder| {
                this.child(div().text_sm().text_color(rgb(TEXT_DIM)).child(decoder))
            })
            .child(
                div()
                    .mt_4()
                    .text_sm()
                    .text_color(rgb(TEXT_DIM))
                    .child("Press Back on the remote, or Esc in the player, to come back here."),
            )
            .child(
                button("stop-playback", "Stop playback", false)
                    .mt_2()
                    .on_click(cx.listener(|this, _, _, cx| this.stop_playback(cx))),
            )
    }

    /// Detects hardware decoders in the background and warns if the Pi can't use them.
    fn check_hardware_decoding(cx: &mut Context<Self>) {
        let rx = net::run(|| hwdec::caps().warnings());
        cx.spawn(async move |this, cx| {
            let Ok(warnings) = rx.await else { return };
            if let Some(warning) = warnings.into_iter().next() {
                this.update(cx, |this, cx| this.show_toast(warning, true, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn show_toast(&mut self, message: String, is_error: bool, cx: &mut Context<Self>) {
        self.toast = Some((message.into(), is_error));
        self.toast_generation += 1;
        let generation = self.toast_generation;
        let secs = if is_error { 12 } else { 5 };
        let timer = cx.background_executor().timer(Duration::from_secs(secs));
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                if this.toast_generation == generation {
                    this.toast = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ----------------------------------------------------------- rendering

    fn render_login(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let label = |text: &'static str| div().text_sm().text_color(rgb(TEXT_DIM)).child(text);
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(400.))
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .rounded_lg()
                    .bg(rgb(HEADER_BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child("Jellyview"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(TEXT_DIM))
                            .mb_2()
                            .child("Sign in to your Jellyfin server"),
                    )
                    .child(label("Server"))
                    .child(self.server_field.clone())
                    .child(label("Username"))
                    .child(self.user_field.clone())
                    .child(label("Password"))
                    .child(self.pass_field.clone())
                    .when_some(self.login_error.clone(), |this, err| {
                        this.child(div().text_sm().text_color(rgb(DANGER)).child(err))
                    })
                    .child(
                        button(
                            "login",
                            if self.logging_in {
                                "Signing in…"
                            } else {
                                "Sign in"
                            },
                            true,
                        )
                        .mt_2()
                        .on_click(cx.listener(|this, _, window, cx| this.submit_login(window, cx))),
                    ),
            )
    }

    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let user = self
            .client
            .as_ref()
            .map(|c| c.session.user_name.clone())
            .unwrap_or_default();
        let at_home = self.stack.is_empty();
        div()
            .flex_none()
            .h(px(56.))
            .px(px(PAGE_PAD))
            .flex()
            .items_center()
            .gap_3()
            .bg(rgb(HEADER_BG))
            .border_b_1()
            .border_color(rgb(BORDER))
            .when(!at_home, |this| {
                this.child(
                    button("back", "← Back", false).on_click(
                        cx.listener(|this, _, window, cx| this.go_back(&Back, window, cx)),
                    ),
                )
            })
            .child(
                div()
                    .id("home-link")
                    .cursor_pointer()
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(TEXT))
                    .child("Jellyview")
                    .on_click(cx.listener(|this, _, window, cx| this.go_home(window, cx))),
            )
            .when_some(self.stack.last().map(Page::title), |this, title| {
                this.child(div().text_color(rgb(TEXT_DIM)).child("/"))
                    .child(
                        div()
                            .min_w_0()
                            .flex_shrink(1.)
                            .truncate()
                            .text_color(rgb(TEXT))
                            .child(title),
                    )
            })
            .child(div().flex_1())
            .child(
                div()
                    .w(px(240.))
                    .flex_none()
                    .child(self.search_field.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .text_color(rgb(TEXT_DIM))
                    .child(user),
            )
            .child(
                button("logout", "Sign out", false)
                    .on_click(cx.listener(|this, _, window, cx| this.logout(window, cx))),
            )
    }

    fn render_card(&mut self, item: &Item, selected: bool, cx: &mut Context<Self>) -> AnyElement {
        let wide = item.is_wide();
        let (w, h) = if wide {
            (WIDE_W, WIDE_H)
        } else {
            (POSTER_W, POSTER_H)
        };
        let image = self.image_path(item, cx);
        let played = item.user_data.as_ref().is_some_and(|d| d.played);
        let initial: SharedString = item
            .name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
            .into();
        let target = item.clone();

        div()
            .id(ElementId::Name(format!("card-{}", item.id).into()))
            .w(px(w))
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .cursor_pointer()
            .group("card")
            .on_click(cx.listener(move |this, _, window, cx| this.open(target.clone(), window, cx)))
            .child(
                div()
                    .relative()
                    .w(px(w))
                    .h(px(h))
                    .rounded_md()
                    .overflow_hidden()
                    .bg(rgb(CARD_BG))
                    .border_2()
                    .border_color(if selected {
                        rgb(TEXT)
                    } else {
                        rgba(0x00000000)
                    })
                    .group_hover("card", |s| s.border_color(rgb(ACCENT)))
                    .child(match image {
                        Some(path) => img(path)
                            .size_full()
                            .object_fit(ObjectFit::Cover)
                            .into_any_element(),
                        None => div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_3xl()
                            .text_color(rgb(TEXT_DIM))
                            .child(initial)
                            .into_any_element(),
                    })
                    .when(played, |this| {
                        this.child(
                            div()
                                .absolute()
                                .top_1()
                                .right_1()
                                .size(px(22.))
                                .rounded_full()
                                .bg(rgb(SUCCESS))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .text_color(rgb(0x000000))
                                .child("✓"),
                        )
                    })
                    .when_some(item.progress(), |this, progress| {
                        this.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .w_full()
                                .h(px(4.))
                                .bg(rgba(0x00000099))
                                .child(div().h_full().w(relative(progress)).bg(rgb(ACCENT))),
                        )
                    }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(TEXT))
                    .when(selected, |this| this.font_weight(FontWeight::BOLD))
                    .truncate()
                    .child(item.name.clone()),
            )
            .when_some(item.subtitle(), |this, subtitle| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_DIM))
                        .truncate()
                        .child(subtitle),
                )
            })
            .into_any_element()
    }

    fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.remote_active.then_some(self.home_selected);
        let resume_len = self.resume_len();
        let views =
            match &self.views {
                Loadable::Loading => status("Loading libraries…").into_any_element(),
                Loadable::Failed(err) => error_status(err.clone()).into_any_element(),
                Loadable::Loaded(views) if views.is_empty() => {
                    status("No libraries are shared with this user.").into_any_element()
                }
                Loadable::Loaded(views) => {
                    let views = views.clone();
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(GRID_GAP))
                        .children(views.iter().enumerate().map(|(i, v)| {
                            self.render_card(v, selected == Some(resume_len + i), cx)
                        }))
                        .into_any_element()
                }
            };
        let resume = match &self.resume {
            Loadable::Loaded(items) if !items.is_empty() => {
                let items = items.clone();
                Some(
                    div()
                        .id("resume-row")
                        .overflow_x_scroll()
                        .track_scroll(&self.resume_scroll)
                        .flex()
                        .gap(px(GRID_GAP))
                        .pb_2()
                        .children(
                            items
                                .iter()
                                .enumerate()
                                .map(|(ix, i)| self.render_card(i, selected == Some(ix), cx)),
                        ),
                )
            }
            _ => None,
        };

        div()
            .id("home")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.home_scroll)
            .p(px(PAGE_PAD))
            .flex()
            .flex_col()
            .gap_4()
            .when_some(resume, |this, row| {
                this.child(section_title("Continue watching")).child(row)
            })
            .child(section_title("Libraries"))
            .child(views)
            .into_any_element()
    }

    fn render_grid(
        &mut self,
        page_id: usize,
        items: Arc<Vec<Item>>,
        selected: Option<usize>,
        scroll: UniformListScrollHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if items.is_empty() {
            return div()
                .p(px(PAGE_PAD))
                .child(status("Nothing here."))
                .into_any_element();
        }
        let columns = grid_columns(&items, window.viewport_size().width.as_f32());
        let rows = items.len().div_ceil(columns);

        uniform_list(
            ElementId::Name(format!("grid-{page_id}").into()),
            rows,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                range
                    .map(|row| {
                        let start = row * columns;
                        let end = (start + columns).min(items.len());
                        div()
                            .px(px(PAGE_PAD))
                            .pt(px(if row == 0 { PAGE_PAD } else { 0. }))
                            .pb(px(GRID_GAP + 8.))
                            .flex()
                            .gap(px(GRID_GAP))
                            .children(
                                (start..end).map(|ix| {
                                    this.render_card(&items[ix], selected == Some(ix), cx)
                                }),
                            )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&scroll)
        .size_full()
        .into_any_element()
    }

    fn render_detail(&mut self, item: Item, cx: &mut Context<Self>) -> AnyElement {
        let image = self.image_path(&item, cx);
        let wide = item.is_wide();
        let (w, h) = if wide { (480., 270.) } else { (300., 450.) };

        let mut meta = Vec::new();
        if let Some(year) = item.production_year {
            meta.push(year.to_string());
        }
        if let Some(ticks) = item.run_time_ticks {
            let minutes = ticks / TICKS_PER_SECOND / 60;
            if minutes > 0 {
                meta.push(format!("{}h {:02}m", minutes / 60, minutes % 60));
            }
        }
        if let Some(rating) = &item.official_rating {
            meta.push(rating.clone());
        }
        if let Some(score) = item.community_rating {
            meta.push(format!("★ {score:.1}"));
        }
        let resume_secs = item.resume_position_ticks() / TICKS_PER_SECOND;

        let play_item = item.clone();
        let restart_item = item.clone();
        let selected = self
            .stack
            .last()
            .filter(|_| self.remote_active)
            .map(|page| page.selected);

        div()
            .id("detail")
            .size_full()
            .overflow_y_scroll()
            .p(px(PAGE_PAD))
            .flex()
            .gap_8()
            .child(
                div()
                    .flex_none()
                    .w(px(w))
                    .h(px(h))
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(rgb(CARD_BG))
                    .when_some(image, |this, path| {
                        this.child(img(path).size_full().object_fit(ObjectFit::Cover))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_3xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(item.name.clone()),
                    )
                    .when_some(
                        item.subtitle().filter(|_| item.kind == "Episode"),
                        |this, s| this.child(div().text_color(rgb(TEXT_DIM)).child(s)),
                    )
                    .when(!meta.is_empty(), |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(rgb(TEXT_DIM))
                                .child(meta.join("  ·  ")),
                        )
                    })
                    .when(item.is_playable(), |this| {
                        this.child(
                            div()
                                .flex()
                                .gap_3()
                                .my_2()
                                .child(
                                    button(
                                        "play",
                                        if resume_secs > 0 {
                                            format!("▶ Resume from {}", format_time(resume_secs))
                                        } else {
                                            "▶ Play".to_string()
                                        },
                                        true,
                                    )
                                    .when(selected == Some(0), |b| b.border_color(rgb(TEXT)))
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.play(&play_item, false, window, cx)
                                        },
                                    )),
                                )
                                .when(resume_secs > 0, |this| {
                                    this.child(
                                        button("restart", "Play from start", false)
                                            .when(selected == Some(1), |b| {
                                                b.border_color(rgb(TEXT))
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.play(&restart_item, true, window, cx)
                                            })),
                                    )
                                }),
                        )
                    })
                    .when_some(item.overview.clone(), |this, overview| {
                        this.child(
                            div()
                                .max_w(px(760.))
                                .text_color(rgb(TEXT))
                                .line_height(relative(1.5))
                                .child(overview),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.stack.last() else {
            return self.render_home(cx);
        };
        let page_id = page.id;
        if let PageKind::Detail(item) = &page.kind {
            let item = item.clone();
            return self.render_detail(item, cx);
        }
        match &page.items {
            Loadable::Loading => div()
                .p(px(PAGE_PAD))
                .child(status("Loading…"))
                .into_any_element(),
            Loadable::Failed(err) => div()
                .p(px(PAGE_PAD))
                .child(error_status(err.clone()))
                .into_any_element(),
            Loadable::Loaded(items) => {
                let items = items.clone();
                let selected = self.remote_active.then_some(page.selected);
                let scroll = page.scroll.clone();
                self.render_grid(page_id, items, selected, scroll, window, cx)
            }
        }
    }
}

impl Render for JellyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let logged_in = self.client.is_some();
        div()
            .id("root")
            .track_focus(&self.focus_handle)
            .key_context("JellyView")
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::refresh))
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_base()
            .map(|this| {
                if logged_in {
                    let header = self.render_header(cx).into_any_element();
                    let page = self.render_page(window, cx);
                    this.child(header).child(
                        image_cache_root().child(div().flex_1().min_h_0().size_full().child(page)),
                    )
                } else {
                    this.child(self.render_login(cx))
                }
            })
            .when_some(
                self.now_playing
                    .as_ref()
                    .map(|np| self.render_now_playing(np, cx).into_any_element()),
                |this, overlay| this.child(overlay),
            )
            .when_some(self.toast.clone(), |this, (message, is_error)| {
                this.child(
                    div()
                        .absolute()
                        .bottom_4()
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .max_w(px(640.))
                                .px_4()
                                .py_2()
                                .rounded_md()
                                .bg(rgb(if is_error { DANGER } else { HEADER_BG }))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .text_sm()
                                .child(message),
                        ),
                )
            })
    }
}

fn image_cache_root() -> gpui::ImageCacheElement {
    gpui::image_cache(lru_image_cache("posters", IMAGE_CACHE_ITEMS))
        .flex_1()
        .min_h_0()
        .w_full()
}

fn button(
    id: &'static str,
    label: impl Into<SharedString>,
    primary: bool,
) -> gpui::Stateful<gpui::Div> {
    let (bg, hover) = if primary {
        (ACCENT, ACCENT_HOVER)
    } else {
        (CARD_BG, BORDER)
    };
    div()
        .id(id)
        .flex_none()
        .px_4()
        .py_2()
        .rounded_md()
        .border_2()
        .border_color(rgba(0x00000000))
        .bg(rgb(bg))
        .hover(move |s| s.bg(rgb(hover)))
        .cursor_pointer()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT))
        .flex()
        .justify_center()
        .child(label.into())
}

fn section_title(text: &'static str) -> impl IntoElement {
    div()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT))
        .child(text)
}

fn status(text: &'static str) -> impl IntoElement {
    div().text_color(rgb(TEXT_DIM)).child(text)
}

fn error_status(text: SharedString) -> impl IntoElement {
    div().text_color(rgb(DANGER)).child(text).child(
        div()
            .text_sm()
            .text_color(rgb(TEXT_DIM))
            .child("Press F5 to retry."),
    )
}

fn format_time(total_secs: i64) -> String {
    let (h, m, s) = (total_secs / 3600, (total_secs / 60) % 60, total_secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Columns of a card grid, sized for the widest card shape present.
fn grid_columns(items: &[Item], viewport_width: f32) -> usize {
    let card_w = if items.iter().any(Item::is_wide) {
        WIDE_W
    } else {
        POSTER_W
    };
    let available = viewport_width - 2. * PAGE_PAD;
    (((available + GRID_GAP) / (card_w + GRID_GAP)).floor() as usize).max(1)
}

/// Row lengths of `count` cards laid out in `columns` columns.
fn grid_rows(count: usize, columns: usize) -> impl Iterator<Item = usize> {
    (0..count.div_ceil(columns)).map(move |row| columns.min(count - row * columns))
}

/// The (row, column) of target `index`.
fn row_of(rows: &[usize], index: usize) -> Option<(usize, usize)> {
    let mut start = 0;
    for (row, &len) in rows.iter().enumerate() {
        if index < start + len {
            return Some((row, index - start));
        }
        start += len;
    }
    None
}

/// Where the highlight goes from `index` in `direction`. It stops at the edges;
/// moving between rows keeps the column where the next row is long enough.
fn step(rows: &[usize], index: usize, direction: Direction) -> usize {
    let total: usize = rows.iter().sum();
    if total == 0 {
        return 0;
    }
    let index = index.min(total - 1);
    let Some((row, col)) = row_of(rows, index) else {
        return index;
    };
    let row_start = |r: usize| rows[..r].iter().sum::<usize>();
    match direction {
        Direction::Left if col > 0 => index - 1,
        Direction::Right if col + 1 < rows[row] => index + 1,
        Direction::Up if row > 0 => row_start(row - 1) + col.min(rows[row - 1] - 1),
        Direction::Down if row + 1 < rows.len() => row_start(row + 1) + col.min(rows[row + 1] - 1),
        _ => index,
    }
}

#[cfg(test)]
mod tests {
    use super::{Direction::*, grid_rows, step};

    #[test]
    fn grid_rows_fill_columns() {
        assert_eq!(grid_rows(7, 3).collect::<Vec<_>>(), [3, 3, 1]);
        assert_eq!(grid_rows(0, 3).count(), 0);
    }

    #[test]
    fn highlight_moves_within_and_between_rows() {
        // A resume row of 5, then libraries in rows of 3 and 1.
        let rows = [5, 3, 1];
        assert_eq!(step(&rows, 0, Left), 0);
        assert_eq!(step(&rows, 0, Right), 1);
        assert_eq!(step(&rows, 4, Right), 4);
        assert_eq!(step(&rows, 4, Down), 7); // column 4 clamps to the last of 3
        assert_eq!(step(&rows, 6, Up), 1);
        assert_eq!(step(&rows, 7, Down), 8);
        assert_eq!(step(&rows, 8, Down), 8);
        assert_eq!(step(&rows, 99, Up), 5); // stale index after a reload: clamps to 8 first
        assert_eq!(step(&[], 3, Down), 0);
    }
}
