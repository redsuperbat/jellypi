//! The root view: login, home, library browsing, details and playback.
//!
//! Signed in, the screen is a narrow navigation rail on the left (search, home,
//! one tile per library, the user) next to the current page. Home and detail
//! pages show the highlighted item's backdrop behind its logo, details and the
//! rows of cards, fading into the background. Left idle, a screensaver shows
//! a montage of backdrops (see `screensaver`).
//!
//! When an episode or a queued item plays to the end, the next one is offered
//! with a countdown (`up_next`); Jellyfin's apps can play to Jellyview and
//! control it (`casting`).

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use futures::StreamExt as _;
use gpui::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight, KeyBinding,
    KeyDownEvent, MouseMoveEvent, ObjectFit, Pixels, Point, ScrollHandle, ScrollStrategy,
    SharedString, Size, Subscription, Task, UniformListScrollHandle, Window, actions, div, img,
    prelude::*, px, relative, rgb, rgba, uniform_list,
};

use crate::assets::Icon;
use crate::backdrop;
use crate::cec::{self, RemoteKey};
use crate::config;
use crate::hwdec;
use crate::image_cache::lru_image_cache;
use crate::jellyfin::{self, Client, ImageRef, ImageSize, Item, TICKS_PER_SECOND};
use crate::net;
use crate::player::{self, End, PlayEvent, Start};
use crate::text_field::{FieldEvent, TextField};
use crate::theme::*;
use crate::ui::{self, ButtonStyle};

mod casting;
mod screensaver;
mod sign_in;
mod up_next;

use screensaver::Screensaver;
use sign_in::{LoginServer, QuickConnectState};
use up_next::UpNext;

actions!(jellyview, [Quit, Back, Refresh, HideCursor]);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    // Does nothing: see `screensaver::HIDE_CURSOR_KEY`.
    cx.on_action(|_: &HideCursor, _| {});
    cx.bind_keys([
        KeyBinding::new(screensaver::HIDE_CURSOR_KEY, HideCursor, None),
        KeyBinding::new("escape", Back, None),
        KeyBinding::new("alt-left", Back, None),
        KeyBinding::new("f5", Refresh, None),
        KeyBinding::new("ctrl-r", Refresh, None),
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
}

/// Decoded images kept in memory; older ones are re-read from the disk cache.
const IMAGE_CACHE_ITEMS: usize = 160;
const BACKDROP_FETCH: ImageSize = ImageSize::Width(1600);
const LOGO_FETCH: ImageSize = ImageSize::Fit {
    width: 900,
    height: 180,
};
/// The play button on a hovered card.
const CARD_PLAY: f32 = 56.;
/// Shown height of title logos.
const LOGO_HEIGHT: f32 = 120.;
const TILE_FETCH: ImageSize = ImageSize::Height(108);

/// Home rows are ordered by this: resume, next up, then one per library.
const ORDER_RESUME: usize = 0;
const ORDER_NEXT_UP: usize = 1;
const ORDER_LATEST: usize = 10;

/// Rail entries before the libraries.
const RAIL_SEARCH: usize = 0;
const RAIL_HOME: usize = 1;
const RAIL_LIBRARIES: usize = 2;

/// A key on the search page's on-screen keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Char(char),
    Space,
    Delete,
    Clear,
}

/// The on-screen keyboard in the search page's side panel, like Fladder's:
/// a grid of six columns, letters then digits, with Space, Delete and Clear
/// two columns wide each along the bottom.
const KEY_COLUMNS: usize = 6;
const CHAR_ROWS: [&str; 6] = ["abcdef", "ghijkl", "mnopqr", "stuvwx", "yz1234", "567890"];
const ACTION_KEYS: [Key; 3] = [Key::Space, Key::Delete, Key::Clear];
/// Columns an action key spans.
const ACTION_SPAN: usize = KEY_COLUMNS / ACTION_KEYS.len();
const CHAR_COUNT: usize = 6 * KEY_COLUMNS;
const KEY_ROWS: usize = CHAR_ROWS.len() + 1;
const KEY_COUNT: usize = CHAR_COUNT + ACTION_KEYS.len();
/// Where the highlight starts on a new search page: the "a".
const FIRST_LETTER: usize = 0;
const KEY_SIZE: f32 = 52.;
const KEY_GAP: f32 = 8.;
const KEYBOARD_W: f32 = KEY_COLUMNS as f32 * (KEY_SIZE + KEY_GAP) - KEY_GAP;
/// The search page's left panel: the field and the keyboard.
const SEARCH_PANEL_W: f32 = KEYBOARD_W + 2. * PAGE_PAD;
/// Wait this long after the last keypress before searching.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(400);

/// Key counts of the keyboard's rows.
fn keyboard_rows() -> impl Iterator<Item = usize> {
    CHAR_ROWS
        .iter()
        .map(|row| row.len())
        .chain([ACTION_KEYS.len()])
}

/// The keyboard's keys in reading order.
fn keys() -> impl Iterator<Item = Key> {
    CHAR_ROWS
        .iter()
        .flat_map(|row| row.chars().map(Key::Char))
        .chain(ACTION_KEYS)
}

/// The (row, column) cell where key `index` starts.
fn key_cell(index: usize) -> (usize, usize) {
    if index < CHAR_COUNT {
        (index / KEY_COLUMNS, index % KEY_COLUMNS)
    } else {
        (CHAR_ROWS.len(), (index - CHAR_COUNT) * ACTION_SPAN)
    }
}

/// The key covering cell (row, column).
fn key_in_cell(row: usize, column: usize) -> usize {
    if row < CHAR_ROWS.len() {
        row * KEY_COLUMNS + column
    } else {
        CHAR_COUNT + column / ACTION_SPAN
    }
}

/// Columns key `index` spans.
fn key_span(index: usize) -> usize {
    if index < CHAR_COUNT { 1 } else { ACTION_SPAN }
}

/// Where the highlight goes from key `index`; None when it leaves the
/// keyboard to the left or right.
fn step_key(index: usize, direction: Direction) -> Option<usize> {
    let (row, column) = key_cell(index);
    Some(match direction {
        Direction::Left => key_in_cell(row, column.checked_sub(1)?),
        Direction::Right => {
            let next = column + key_span(index);
            if next >= KEY_COLUMNS {
                return None;
            }
            key_in_cell(row, next)
        }
        Direction::Up => key_in_cell(row.saturating_sub(1), column),
        Direction::Down => key_in_cell((row + 1).min(KEY_ROWS - 1), column),
    })
}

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

/// A blocking request that loads a list of items.
type Fetch = Box<dyn FnOnce(&Client) -> anyhow::Result<Vec<Item>> + Send>;

enum PageKind {
    Folder(Item),
    Detail(Item),
    /// An empty term shows only the search field.
    Search(String),
}

struct Page {
    id: usize,
    kind: PageKind,
    items: Loadable<Arc<Vec<Item>>>,
    /// The remote's highlight: index into the page's targets (see `nav_rows`).
    selected: usize,
    scroll: UniformListScrollHandle,
    /// Counts loads, so a slow, older response can't replace a newer one.
    load_generation: usize,
    /// On the search page, the highlight's place on the other side: a result
    /// while on the keyboard and a key while on the results.
    aside: usize,
}

impl Page {
    fn is_search(&self) -> bool {
        matches!(self.kind, PageKind::Search(_))
    }
}

impl Page {
    fn title(&self) -> SharedString {
        match &self.kind {
            PageKind::Folder(item) | PageKind::Detail(item) => item.name.clone().into(),
            PageKind::Search(_) => "Search".into(),
        }
    }
}

/// One horizontally scrolling row of cards on the home page.
struct HomeRow {
    order: usize,
    title: SharedString,
    /// Landscape cards (continue watching, next up) instead of posters.
    wide: bool,
    items: Arc<Vec<Item>>,
    scroll: ScrollHandle,
}

/// The item currently playing in the external player.
struct NowPlaying {
    item: Item,
    /// Follows the item before straight from the player: the screen stays
    /// black between them.
    continuing: bool,
    title: SharedString,
    decoder: Option<SharedString>,
    pid: Option<u32>,
}

enum ImageState {
    Loading,
    Ready(PathBuf),
    Failed,
}

/// A direction the remote's highlight moves in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Up,
    Down,
    Left,
    Right,
}

pub struct JellyView {
    focus_handle: FocusHandle,
    client: Option<Client>,

    server_field: Entity<TextField>,
    user_field: Entity<TextField>,
    pass_field: Entity<TextField>,
    search_field: Entity<TextField>,
    /// Bumped on every search keypress; a debounced search runs only if it is still current.
    search_generation: usize,
    login_error: Option<SharedString>,
    logging_in: bool,
    /// The server the sign-in screen signs in to; None while picking one.
    login_server: Option<LoginServer>,
    /// Servers that answered on the local network.
    found_servers: Vec<jellyfin::FoundServer>,
    /// Bumped whenever the sign-in screen moves on, which stops the server
    /// search and Quick Connect of the step before.
    login_generation: usize,
    checking_server: bool,
    quick_connect: QuickConnectState,
    /// The remote's highlight on the sign-in screen.
    login_selected: usize,
    /// Signed in, but waiting for the server to answer, since then.
    connecting: Option<Instant>,

    views: Loadable<Arc<Vec<Item>>>,
    home_rows: Vec<HomeRow>,
    /// Home requests still running, and which load they belong to.
    home_pending: usize,
    home_generation: usize,
    home_scroll: ScrollHandle,
    stack: Vec<Page>,
    next_page_id: usize,

    images: HashMap<String, ImageState>,
    image_dir: PathBuf,
    toast: Option<(SharedString, bool)>,
    toast_generation: usize,
    now_playing: Option<NowPlaying>,
    account_menu: bool,

    /// Show the remote's highlight; set by the first arrow key, cleared by the mouse.
    remote_active: bool,
    home_selected: usize,
    /// The highlight is in the rail, on this entry.
    rail_focus: Option<usize>,
    /// The home card under the mouse, shown in the hero.
    hovered: Option<Item>,
    last_mouse: Option<Point<Pixels>>,
    /// Last scroll-wheel event on the home page: the hero ignores cards passing
    /// under a still mouse while scrolling (swapping backdrops makes it stutter).
    last_scroll: Option<Instant>,
    /// Display pixels per logical pixel; cards' pictures are downloaded at this size.
    scale: f32,

    /// The last key, button, click or mouse movement.
    last_input: Instant,
    /// Idle time before the screensaver; None turns it off.
    screensaver_after: Option<Duration>,
    screensaver: Option<Screensaver>,
    /// Fetching the screensaver's slides.
    screensaver_loading: bool,
    /// Bumped on waking up, which drops a fetch still running.
    screensaver_generation: usize,

    /// What plays after the playing item, e.g. the rest of what an app played
    /// to Jellyview.
    queue: Vec<Item>,
    /// The next item, offered with a countdown after one played to the end.
    up_next: Option<UpNext>,
    /// Bumped when the offer is made or dropped, which drops a lookup still running.
    up_next_generation: usize,
    /// Plays once the player that is being stopped has quit.
    pending_play: Option<(Item, Start, Vec<Item>)>,
    /// The next episode, as announced to the player's "Up next" card.
    next_in_player: Option<Item>,
    /// Listens for Jellyfin's apps (see `casting`); dropped on sign-out.
    cast_listener: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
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
        let search_field =
            cx.new(|cx| TextField::new("Movies, shows, episodes…", cx).always_caret());

        let mut subscriptions = Vec::new();
        for field in [&server_field, &user_field, &pass_field] {
            subscriptions.push(cx.subscribe_in(field, window, Self::on_login_field_event));
        }
        subscriptions.push(cx.subscribe_in(
            &search_field,
            window,
            |this, _, event: &FieldEvent, window, cx| match event {
                FieldEvent::Changed => this.schedule_search(window, cx),
                FieldEvent::Submit => this.search_now(cx),
                FieldEvent::FocusNext => {}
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
            search_generation: 0,
            login_error: None,
            logging_in: false,
            login_server: None,
            found_servers: Vec::new(),
            login_generation: 0,
            checking_server: false,
            quick_connect: QuickConnectState::Starting,
            login_selected: 0,
            connecting: None,
            views: Loadable::Loading,
            home_rows: Vec::new(),
            home_pending: 0,
            home_generation: 0,
            home_scroll: ScrollHandle::new(),
            stack: Vec::new(),
            next_page_id: 0,
            images: HashMap::new(),
            image_dir: config::image_cache_dir(),
            toast: None,
            toast_generation: 0,
            now_playing: None,
            account_menu: false,
            remote_active: false,
            home_selected: 0,
            rail_focus: None,
            hovered: None,
            last_mouse: None,
            last_scroll: None,
            scale: window.scale_factor(),
            last_input: Instant::now(),
            screensaver_after: screensaver::idle_after(),
            screensaver: None,
            screensaver_loading: false,
            screensaver_generation: 0,
            queue: Vec::new(),
            up_next: None,
            up_next_generation: 0,
            pending_play: None,
            next_in_player: None,
            cast_listener: None,
            _subscriptions: subscriptions,
        };
        Self::check_hardware_decoding(cx);
        Self::watch_idle(window, cx);
        Self::listen_to_tv_remote(window, cx);

        if let Some(session) = saved {
            this.client = Some(Client::new(session));
            this.listen_for_cast(window, cx);
            this.connect(window, cx);
            window.focus(&focus_handle, cx);
        } else {
            this.start_sign_in(window, cx);
        }
        this
    }

    // ---------------------------------------------------------------- login

    fn logout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(client) = self.client.take() {
            drop(net::run(move || client.logout()));
        }
        config::clear_session();
        self.stack.clear();
        self.views = Loadable::Loading;
        self.home_rows.clear();
        self.home_generation += 1;
        self.home_pending = 0;
        self.images.clear();
        self.account_menu = false;
        self.hovered = None;
        self.search_field.update(cx, |f, cx| f.clear(cx));
        self.connecting = None;
        self.cast_listener = None;
        self.clear_queue();
        self.wake(cx);
        self.start_sign_in(window, cx);
        cx.notify();
    }

    /// Called when the server rejects our token.
    fn session_expired(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.logout(window, cx);
        self.login_error = Some("Session expired, please sign in again".into());
    }

    // ------------------------------------------------------------- loading

    /// Loads (or refreshes in place) the libraries and the home rows.
    fn load_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.home_generation += 1;
        self.home_pending = 0;
        let generation = self.home_generation;

        self.fetch_home_row(
            generation,
            ORDER_RESUME,
            "Continue watching".into(),
            true,
            Box::new(|c: &Client| c.resume()),
            window,
            cx,
        );
        self.fetch_home_row(
            generation,
            ORDER_NEXT_UP,
            "Next up".into(),
            true,
            Box::new(|c: &Client| c.next_up()),
            window,
            cx,
        );

        self.home_pending += 1;
        let views_rx = net::run(move || client.views());
        cx.spawn_in(window, async move |this, cx| {
            let views = views_rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update_in(cx, |this, window, cx| {
                if this.home_generation != generation {
                    return;
                }
                this.home_pending -= 1;
                if let Err(err) = &views
                    && jellyfin::is_unauthorized(err)
                {
                    this.session_expired(window, cx);
                    return;
                }
                if let Ok(views) = &views {
                    this.home_rows
                        .retain(|row| row.order < ORDER_LATEST + views.len());
                    for (ix, view) in views.iter().enumerate() {
                        if matches!(
                            view.collection_type.as_deref(),
                            Some("livetv" | "playlists" | "boxsets")
                        ) {
                            continue;
                        }
                        let id = view.id.clone();
                        this.fetch_home_row(
                            generation,
                            ORDER_LATEST + ix,
                            format!("Recently added in {}", view.name).into(),
                            false,
                            Box::new(move |c: &Client| c.latest(&id)),
                            window,
                            cx,
                        );
                    }
                }
                this.views = Loadable::from_result(views.map(Arc::new));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_home_row(
        &mut self,
        generation: usize,
        order: usize,
        title: SharedString,
        wide: bool,
        fetch: Fetch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.home_pending += 1;
        let rx = net::run(move || fetch(&client));
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update_in(cx, |this, window, cx| {
                if this.home_generation != generation {
                    return;
                }
                this.home_pending -= 1;
                match result {
                    Ok(items) if !items.is_empty() => {
                        let row = HomeRow {
                            order,
                            title,
                            wide,
                            items: Arc::new(items),
                            scroll: ScrollHandle::new(),
                        };
                        match this.home_rows.iter_mut().find(|r| r.order == order) {
                            // Keep the scroll position when refreshing.
                            Some(existing) => {
                                existing.title = row.title;
                                existing.items = row.items;
                            }
                            None => {
                                let at = this.home_rows.partition_point(|r| r.order < order);
                                this.home_rows.insert(at, row);
                            }
                        }
                    }
                    Ok(_) => this.home_rows.retain(|r| r.order != order),
                    Err(err) if jellyfin::is_unauthorized(&err) => {
                        this.session_expired(window, cx);
                        return;
                    }
                    Err(err) => log::warn!("home row {title} failed: {err:#}"),
                }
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
            load_generation: 0,
            aside: 0,
        });
        self.account_menu = false;
        if let Some(fetch) = fetch {
            self.load_page(id, fetch, cx);
        }
        cx.notify();
    }

    fn load_page(&mut self, page_id: usize, fetch: Fetch, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(page) = self.stack.iter_mut().find(|p| p.id == page_id) else {
            return;
        };
        page.load_generation += 1;
        let generation = page.load_generation;
        let rx = net::run(move || fetch(&client));
        cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update(cx, |this, cx| {
                if let Some(page) = this
                    .stack
                    .iter_mut()
                    .find(|p| p.id == page_id && p.load_generation == generation)
                {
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
            PageKind::Search(term) if term.is_empty() => None,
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

    /// Opens a library from the rail, replacing whatever was open.
    fn open_library(&mut self, view: Item, window: &mut Window, cx: &mut Context<Self>) {
        self.stack.clear();
        self.open(view, window, cx);
    }

    /// Opens the search page from the rail and puts the cursor in its field. A
    /// term left from last time is searched again.
    fn open_search_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.stack.last().is_some_and(Page::is_search) {
            self.stack.clear();
            self.push_page(PageKind::Search(String::new()), None, cx);
            if let Some(page) = self.stack.last_mut() {
                page.selected = FIRST_LETTER;
                page.aside = KEY_COUNT;
            }
            self.search_now(cx);
        }
        window.focus(&self.search_field.focus_handle(cx), cx);
    }

    /// Types `key` into the search field and searches once typing pauses.
    fn press_key(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        self.search_field.update(cx, |field, cx| match key {
            Key::Char(c) => field.push_str(c.encode_utf8(&mut [0; 4]), cx),
            Key::Space => field.push_str(" ", cx),
            Key::Delete => field.backspace(cx),
            Key::Clear => field.clear(cx),
        });
        self.schedule_search(window, cx);
    }

    fn schedule_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_generation += 1;
        let generation = self.search_generation;
        let timer = cx.background_executor().timer(SEARCH_DEBOUNCE);
        cx.spawn_in(window, async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                if this.search_generation == generation {
                    this.search_now(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Searches for what is in the field, unless the results already show it.
    /// The previous results stay up while the new ones load.
    fn search_now(&mut self, cx: &mut Context<Self>) {
        self.search_generation += 1;
        let term = self.search_field.read(cx).text().trim().to_string();
        let Some(page) = self.stack.last_mut().filter(|p| p.is_search()) else {
            return;
        };
        let unchanged = matches!(&page.kind, PageKind::Search(t) if *t == term);
        if unchanged && !matches!(page.items, Loadable::Failed(_)) {
            return;
        }
        page.kind = PageKind::Search(term);
        // New results: the highlight goes back to the keyboard and later enters
        // the results at the first one.
        if page.selected >= KEY_COUNT {
            page.selected = page.aside;
        }
        page.aside = KEY_COUNT;
        let Some(fetch) = Self::fetch_for(&page.kind) else {
            page.load_generation += 1; // drop any search still running
            page.items = Loadable::Loaded(Arc::new(Vec::new()));
            cx.notify();
            return;
        };
        if !matches!(&page.items, Loadable::Loaded(items) if !items.is_empty()) {
            page.items = Loadable::Loading;
        }
        let id = page.id;
        self.load_page(id, fetch, cx);
        cx.notify();
    }

    fn go_back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        if self.wake(cx) {
            return;
        }
        if self.up_next.is_some() {
            return self.clear_queue_and_notify(cx);
        }
        if self.client.is_none() {
            if self.login_server.is_some() {
                self.pick_server(window, cx);
            }
            return;
        }
        self.account_menu = false;
        self.rail_focus = None;
        if self.stack.pop().is_some() {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    fn go_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stack.clear();
        self.account_menu = false;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn refresh(&mut self, _: &Refresh, window: &mut Window, cx: &mut Context<Self>) {
        if self.wake(cx) {
            return;
        }
        if self.client.is_none() {
            return;
        }
        match self.stack.last_mut() {
            None => self.load_home(window, cx),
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

    // -------------------------------------------------------------- images

    /// Returns the cached file for `image`, starting a download if needed.
    fn image_path(
        &mut self,
        image: &ImageRef,
        size: ImageSize,
        cx: &mut Context<Self>,
    ) -> Option<PathBuf> {
        let size_key = match size {
            ImageSize::Height(h) => format!("h{h}"),
            ImageSize::Width(w) => format!("w{w}"),
            ImageSize::Fit { width, height } => format!("f{width}x{height}"),
        };
        let extension = match image.kind {
            jellyfin::ImageKind::Logo => "png",
            _ => "jpg",
        };
        let key = format!(
            "{}-{:?}-{}-{size_key}",
            image.item_id, image.kind, image.tag
        );
        match self.images.get(&key) {
            Some(ImageState::Ready(path)) => return Some(path.clone()),
            Some(ImageState::Loading | ImageState::Failed) => return None,
            None => {}
        }

        let path = self.image_dir.join(format!("{key}.{extension}"));
        if path.is_file() {
            self.images.insert(key, ImageState::Ready(path.clone()));
            return Some(path);
        }

        let client = self.client.clone()?;
        let image = image.clone();
        let rx = net::run(move || client.download_image(&image, size, &path).map(|()| path));
        self.await_image(key, rx, cx);
        None
    }

    /// The item's backdrop with its fades blended in (see `backdrop::bake`),
    /// baking it once after the download.
    fn backdrop_path(&mut self, image: &ImageRef, cx: &mut Context<Self>) -> Option<PathBuf> {
        let source = self.image_path(image, BACKDROP_FETCH, cx)?;
        let baked = source.with_extension("faded.jpg");
        let key = baked.to_string_lossy().into_owned();
        match self.images.get(&key) {
            Some(ImageState::Ready(path)) => return Some(path.clone()),
            Some(ImageState::Loading | ImageState::Failed) => return None,
            None => {}
        }
        if baked.is_file() {
            self.images.insert(key, ImageState::Ready(baked.clone()));
            return Some(baked);
        }
        let rx = net::run(move || backdrop::bake(&source, &baked).map(|()| baked));
        self.await_image(key, rx, cx);
        None
    }

    /// Marks `key` loading until `rx` delivers its file, then redraws.
    fn await_image(
        &mut self,
        key: String,
        rx: futures::channel::oneshot::Receiver<anyhow::Result<PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        self.images.insert(key.clone(), ImageState::Loading);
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
    }

    // ------------------------------------------------------------ playback

    /// Plays `item` from the page's buttons; nothing is queued after it.
    fn play(&mut self, item: &Item, from_start: bool, window: &mut Window, cx: &mut Context<Self>) {
        let start = if from_start {
            Start::from_beginning()
        } else {
            Start::resume()
        };
        self.start_playback(item.clone(), start, Vec::new(), window, cx);
    }

    /// Plays `item`, then offers `queue` one by one. Something already playing
    /// is stopped first.
    fn start_playback(
        &mut self,
        item: Item,
        start: Start,
        queue: Vec<Item>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.wake(cx);
        self.up_next = None;
        self.up_next_generation += 1;
        if self.now_playing.is_some() {
            self.pending_play = Some((item, start, queue));
            self.stop_playback(cx);
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.set_queue(queue);
        self.next_in_player = None;
        let title = item.name.clone();
        self.now_playing = Some(NowPlaying {
            item: item.clone(),
            continuing: false,
            title: title.clone().into(),
            decoder: None,
            pid: None,
        });
        cx.notify();
        let mut events = player::spawn(client, item, start);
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
                if self.pending_play.is_some() {
                    // Asked to play something else while this one was starting.
                    self.stop_playback(cx);
                } else {
                    self.announce_up_next(cx);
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
            PlayEvent::Finished(end) => {
                let finished = self.now_playing.take().map(|np| np.item);
                if let Some((item, start, queue)) = self.pending_play.take() {
                    self.start_playback(item, start, queue, window, cx);
                    return;
                }
                if end == End::PlayNext && self.play_next_now(window, cx) {
                    return;
                }
                // Come back to the front and pick up the new resume position.
                cx.activate(true);
                window.activate_window();
                window.focus(&self.focus_handle, cx);
                self.reload_after_playback(window, cx);
                match finished {
                    Some(item) if end != End::Stopped => self.offer_next(item, cx),
                    _ => self.clear_queue(),
                }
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

    /// Checks every [`screensaver::TICK`] whether to start or advance the screensaver.
    fn watch_idle(window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(screensaver::TICK).await;
                let tick = this.update_in(cx, |this, window, cx| this.on_idle_tick(window, cx));
                if tick.is_err() {
                    break;
                }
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

    /// Arrow keys and Enter on a keyboard work like the remote. On the search
    /// page, typing goes into the search field wherever the highlight is.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.platform || modifiers.alt {
            return;
        }
        if self.now_playing.is_none() && self.stack.last().is_some_and(Page::is_search) {
            let key = match (event.keystroke.key.as_str(), &event.keystroke.key_char) {
                ("backspace", _) => Some(Key::Delete),
                (_, Some(ch)) if !ch.chars().any(char::is_control) => {
                    self.search_field.update(cx, |f, cx| f.push_str(ch, cx));
                    self.schedule_search(window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => None,
            };
            if let Some(key) = key {
                self.press_key(key, window, cx);
                cx.stop_propagation();
                return;
            }
        }
        if modifiers.shift {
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
        if self.now_playing.is_none() {
            self.on_remote(key, window, cx);
            cx.stop_propagation();
        }
    }

    /// Using the mouse hides the remote's highlight.
    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let moved = self.last_mouse.is_some_and(|last| last != event.position);
        self.last_mouse = Some(event.position);
        if moved && self.wake(cx) {
            return;
        }
        if moved && self.remote_active {
            self.remote_active = false;
            self.rail_focus = None;
            cx.notify();
        }
    }

    fn on_remote(&mut self, key: RemoteKey, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("remote: {key:?}");
        if self.wake(cx) {
            return;
        }
        if self.now_playing.is_some() {
            self.control_player(key, cx);
            return;
        }
        if self.up_next.is_some() {
            return self.on_remote_up_next(key, window, cx);
        }
        if self.client.is_none() {
            return self.on_remote_sign_in(key, window, cx);
        }
        if self.connecting.is_some() {
            return;
        }
        self.account_menu = false;
        let direction = match key {
            RemoteKey::Up => Some(Direction::Up),
            RemoteKey::Down => Some(Direction::Down),
            RemoteKey::Left => Some(Direction::Left),
            RemoteKey::Right => Some(Direction::Right),
            _ => None,
        };
        match key {
            RemoteKey::Digit(digit) => {
                if self.stack.last().is_some_and(Page::is_search) {
                    let c = char::from_digit(digit.into(), 10).unwrap_or('0');
                    self.press_key(Key::Char(c), window, cx);
                }
                return;
            }
            RemoteKey::Back | RemoteKey::Stop => return self.go_back(&Back, window, cx),
            RemoteKey::Home => {
                self.rail_focus = None;
                return self.go_home(window, cx);
            }
            _ => {}
        }
        if !self.remote_active {
            // The first press only shows where the highlight is.
            self.show_highlight(window, cx);
            return;
        }
        if let Some(entry) = self.rail_focus {
            self.on_remote_in_rail(entry, key, direction, window, cx);
            return;
        }
        match (key, direction) {
            (RemoteKey::Select | RemoteKey::Play | RemoteKey::PlayPause, _) => {
                self.activate_selected(window, cx)
            }
            (_, Some(direction)) => self.move_selection(direction, window, cx),
            _ => {}
        }
    }

    fn on_remote_in_rail(
        &mut self,
        entry: usize,
        key: RemoteKey,
        direction: Option<Direction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let last = self.rail_len() - 1;
        match (key, direction) {
            (_, Some(Direction::Up)) => self.rail_focus = Some(entry.saturating_sub(1)),
            (_, Some(Direction::Down)) => self.rail_focus = Some((entry + 1).min(last)),
            (_, Some(Direction::Right)) => {
                self.rail_focus = None;
                let selected = self.selected();
                self.select(selected, window, cx);
            }
            (RemoteKey::Select | RemoteKey::Play | RemoteKey::PlayPause, _) => {
                self.rail_focus = None;
                self.activate_rail(entry, window, cx);
                if entry != RAIL_SEARCH {
                    self.select(0, window, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn show_highlight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remote_active = true;
        window.focus(&self.focus_handle, cx);
        if self.nav_rows(window).is_empty() {
            // Nothing to highlight on the page: start in the rail.
            self.rail_focus = Some(self.current_rail_entry());
            cx.notify();
        } else {
            let selected = self.selected();
            self.select(selected, window, cx);
        }
    }

    /// While mpv plays, the remote controls it over mpv's IPC socket: through
    /// Jellyview's controller (seek bar, buttons, track menus) when it runs,
    /// otherwise with plain mpv commands.
    fn control_player(&mut self, key: RemoteKey, cx: &mut Context<Self>) {
        if key == RemoteKey::Home {
            self.stop_playback(cx);
            return;
        }
        if player::has_controller() {
            let name = match key {
                RemoteKey::Up => "up",
                RemoteKey::Down => "down",
                RemoteKey::Left => "left",
                RemoteKey::Right => "right",
                RemoteKey::Select => "select",
                RemoteKey::Back => "back",
                RemoteKey::Play => "play",
                RemoteKey::Pause => "pause",
                RemoteKey::PlayPause => "playpause",
                RemoteKey::Stop => "stop",
                RemoteKey::Rewind => "rewind",
                RemoteKey::FastForward => "fastforward",
                RemoteKey::Digit(_) => return,
                RemoteKey::Home => unreachable!(),
            };
            if let Err(err) = player::remote_key(name) {
                log::warn!("could not send {name:?} to mpv: {err}");
            }
            return;
        }
        let command: &[&str] = match key {
            RemoteKey::Select | RemoteKey::PlayPause => &["cycle", "pause"],
            RemoteKey::Play => &["set", "pause", "no"],
            RemoteKey::Pause => &["set", "pause", "yes"],
            RemoteKey::Left | RemoteKey::Rewind => &["seek", "-10"],
            RemoteKey::Right | RemoteKey::FastForward => &["seek", "30"],
            RemoteKey::Up => &["seek", "60"],
            RemoteKey::Down => &["seek", "-60"],
            RemoteKey::Digit(_) => return,
            RemoteKey::Back | RemoteKey::Stop | RemoteKey::Home => {
                self.stop_playback(cx);
                return;
            }
        };
        if let Err(err) = player::send_command(command) {
            log::warn!("could not send {command:?} to mpv: {err}");
        }
    }

    fn rail_len(&self) -> usize {
        RAIL_LIBRARIES + self.library_views().len()
    }

    fn library_views(&self) -> &[Item] {
        match &self.views {
            Loadable::Loaded(views) => views,
            _ => &[],
        }
    }

    /// The rail entry for what is open: search, home or a library.
    fn current_rail_entry(&self) -> usize {
        match self.stack.first().map(|p| &p.kind) {
            None => RAIL_HOME,
            Some(PageKind::Search(_)) => RAIL_SEARCH,
            Some(PageKind::Folder(item)) => self
                .library_views()
                .iter()
                .position(|v| v.id == item.id)
                .map_or(RAIL_HOME, |ix| RAIL_LIBRARIES + ix),
            Some(PageKind::Detail(_)) => RAIL_HOME,
        }
    }

    fn activate_rail(&mut self, entry: usize, window: &mut Window, cx: &mut Context<Self>) {
        match entry {
            RAIL_SEARCH => self.open_search_page(window, cx),
            RAIL_HOME => self.go_home(window, cx),
            _ => {
                if let Some(view) = self.library_views().get(entry - RAIL_LIBRARIES).cloned() {
                    self.open_library(view, window, cx);
                }
            }
        }
    }

    /// The selectable targets on the current page, as row lengths in reading
    /// order. A target's index counts across rows.
    fn nav_rows(&self, window: &Window) -> Vec<usize> {
        let width = content_width(window);
        match self.stack.last() {
            None => self.home_rows.iter().map(|row| row.items.len()).collect(),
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
            Some(page) if page.is_search() => {
                let mut rows: Vec<usize> = keyboard_rows().collect();
                if let Loadable::Loaded(items) = &page.items {
                    let width = width - SEARCH_PANEL_W;
                    rows.extend(grid_rows(items.len(), grid_columns(items, width)));
                }
                rows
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
        if self.stack.last().is_some_and(Page::is_search) {
            return self.move_in_search(direction, window, cx);
        }
        let rows = self.nav_rows(window);
        let current = self.selected();
        let at_left_edge = row_of(&rows, current).is_none_or(|(_, col)| col == 0);
        if direction == Direction::Left && at_left_edge {
            self.rail_focus = Some(self.current_rail_entry());
            cx.notify();
            return;
        }
        let next = step(&rows, current, direction);
        self.select(next, window, cx);
    }

    /// The search page has the keyboard on the left and the results on the
    /// right; Left and Right cross between them, back to where the highlight was.
    fn move_in_search(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.nav_rows(window);
        let rail_entry = self.current_rail_entry();
        let Some(page) = self.stack.last_mut() else {
            return;
        };
        let current = page.selected;
        let result_rows = &rows[KEY_ROWS.min(rows.len())..];
        let has_results = !result_rows.is_empty();
        let next = if current < KEY_COUNT {
            match step_key(current, direction) {
                Some(key) => key,
                None if direction == Direction::Left => {
                    self.rail_focus = Some(rail_entry);
                    cx.notify();
                    return;
                }
                None if has_results => {
                    std::mem::swap(&mut page.selected, &mut page.aside);
                    page.selected
                }
                None => current,
            }
        } else {
            let result = current - KEY_COUNT;
            let at_left_edge = row_of(result_rows, result).is_none_or(|(_, col)| col == 0);
            if direction == Direction::Left && at_left_edge {
                std::mem::swap(&mut page.selected, &mut page.aside);
                page.selected
            } else {
                KEY_COUNT + step(result_rows, result, direction)
            }
        };
        self.select(next, window, cx);
    }

    /// Highlights target `index` (clamped to the page) and scrolls it into view.
    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.nav_rows(window);
        let total: usize = rows.iter().sum();
        let index = index.min(total.saturating_sub(1));
        let (row, col) = row_of(&rows, index).unwrap_or((0, 0));
        match self.stack.last_mut() {
            None => {
                self.home_selected = index;
                // The home page's children are [hero, row 0, row 1, ...]; show the
                // hero while on the first row.
                self.home_scroll
                    .scroll_to_item(if row == 0 { 0 } else { row + 1 });
                if let Some(home_row) = self.home_rows.get(row) {
                    home_row.scroll.scroll_to_item(col);
                }
                // The scroll happens after this render, which then skipped the
                // pictures it brings into view (see `near_view`); draw them next frame.
                cx.on_next_frame(window, |_, _, cx| cx.notify());
            }
            Some(page) => {
                page.selected = index;
                // The search page's first rows are the keyboard, above the grid.
                let first_grid_row = if page.is_search() { KEY_ROWS } else { 0 };
                if let Some(grid_row) = row.checked_sub(first_grid_row) {
                    page.scroll
                        .scroll_to_item(grid_row, ScrollStrategy::Nearest);
                }
            }
        }
        cx.notify();
    }

    fn home_item_at(&self, index: usize) -> Option<&Item> {
        let mut start = 0;
        for row in &self.home_rows {
            if index < start + row.items.len() {
                return row.items.get(index - start);
            }
            start += row.items.len();
        }
        None
    }

    fn activate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.selected();
        let target = match self.stack.last() {
            None => self.home_item_at(index).cloned(),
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
            Some(page) if page.is_search() && index < KEY_COUNT => {
                if let Some(key) = keys().nth(index) {
                    self.press_key(key, window, cx);
                }
                return;
            }
            Some(page) => match &page.items {
                Loadable::Loaded(items) => {
                    let first_item = if page.is_search() { KEY_COUNT } else { 0 };
                    items.get(index - first_item).cloned()
                }
                _ => None,
            },
        };
        if let Some(item) = target {
            self.open(item, window, cx);
        }
    }

    /// The item the home page's hero describes: the highlighted card, else the one
    /// under the mouse, else the first.
    fn hero_item(&self) -> Option<Item> {
        if self.remote_active
            && self.rail_focus.is_none()
            && let Some(item) = self.home_item_at(self.home_selected)
        {
            return Some(item.clone());
        }
        self.hovered
            .clone()
            .or_else(|| self.home_item_at(0).cloned())
    }

    // ----------------------------------------------------------- rendering

    fn render_rail(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current_rail_entry();
        let focused = self.rail_focus.filter(|_| self.remote_active);
        let views: Vec<Item> = self.library_views().to_vec();
        let tiles: Vec<Option<PathBuf>> = views
            .iter()
            .map(|view| {
                view.primary_image()
                    .and_then(|image| self.image_path(&image, TILE_FETCH, cx))
            })
            .collect();
        let user = self
            .client
            .as_ref()
            .map(|c| c.session.user_name.clone())
            .unwrap_or_default();

        let entry = |id: SharedString, ix: usize, content: AnyElement| {
            let active = ix == current;
            div()
                .relative()
                .w_full()
                .flex()
                .justify_center()
                .when(active, |this| {
                    this.child(
                        div()
                            .absolute()
                            .left_0()
                            .top(px(14.))
                            .w(px(4.))
                            .h(px(26.))
                            .rounded_r_md()
                            .bg(rgb(ACCENT)),
                    )
                })
                .child(
                    div()
                        .id(ElementId::Name(id))
                        .size(px(54.))
                        .rounded_xl()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_2()
                        .border_color(rgba(if focused == Some(ix) {
                            ui::with_alpha(FOCUS, 0xff)
                        } else {
                            0
                        }))
                        .when(active && ix < RAIL_LIBRARIES, |this| this.bg(rgba(CHIP_BG)))
                        .hover(|s| s.bg(rgba(CHIP_BG)))
                        .cursor_pointer()
                        .child(content)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.rail_focus = None;
                            this.activate_rail(ix, window, cx);
                        })),
                )
        };
        let icon_color = |ix: usize| if ix == current { ACCENT } else { TEXT };

        let mut rail = div()
            .flex_none()
            .w(px(RAIL_W))
            .h_full()
            .bg(rgba(RAIL_BG))
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .py_6()
            .child(entry(
                "rail-search".into(),
                RAIL_SEARCH,
                ui::icon(Icon::Search, 26., icon_color(RAIL_SEARCH)).into_any_element(),
            ))
            .child(entry(
                "rail-home".into(),
                RAIL_HOME,
                ui::icon(Icon::Home, 26., icon_color(RAIL_HOME)).into_any_element(),
            ))
            .child(div().my_1().w(px(40.)).h(px(1.)).bg(rgb(BORDER)));

        for (ix, (view, image)) in views.iter().zip(tiles).enumerate() {
            let name: SharedString = view.name.clone().into();
            // Jellyfin's library art already carries the library's name.
            let content = match image {
                Some(path) => img(path)
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(CARD_BG))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT))
                    .child(div().px_1().truncate().child(name))
                    .into_any_element(),
            };
            rail = rail.child(entry(
                format!("rail-{}", view.id).into(),
                RAIL_LIBRARIES + ix,
                content,
            ));
        }

        rail.child(div().flex_1()).child(
            div()
                .id("account")
                .size(px(44.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(ACCENT))
                .text_color(rgb(ON_ACCENT))
                .font_weight(FontWeight::BOLD)
                .cursor_pointer()
                .child(ui::initials(&user))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.account_menu = !this.account_menu;
                    cx.notify();
                })),
        )
    }

    fn render_account_menu(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let user = self
            .client
            .as_ref()
            .map(|c| c.session.user_name.clone())
            .unwrap_or_default();
        div()
            .id("account-menu")
            .occlude()
            .absolute()
            .left(px(RAIL_W + 8.))
            .bottom(px(16.))
            .w(px(240.))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .rounded_xl()
            .bg(rgb(HEADER_BG))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(TEXT_DIM))
                    .child("Signed in as"),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(user),
            )
            .child(
                div().flex().child(
                    ui::pill_button(
                        "logout",
                        Some(Icon::Logout),
                        "Sign out",
                        ButtonStyle::Secondary,
                        false,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.logout(window, cx))),
                ),
            )
    }

    /// The item's backdrop, top right, fading into the background.
    fn render_backdrop(
        &mut self,
        item: Option<&Item>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let image = item?.backdrop_image()?;
        let path = self.backdrop_path(&image, cx)?;
        let width = content_width(window) * 0.85;
        Some(
            img(path)
                .absolute()
                .top_0()
                .right_0()
                .w(px(width))
                .h(px(width / backdrop::ASPECT))
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
        )
    }

    /// Logo (or title) and what the item is about. `full` adds the whole overview
    /// instead of three lines; `actions` (e.g. play buttons) go under the details.
    fn render_overview(
        &mut self,
        item: &Item,
        full: bool,
        actions: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let logo = item
            .logo_image()
            .and_then(|image| self.image_path(&image, LOGO_FETCH, cx));
        let has_logo = logo.is_some();
        let (title, subtitle) = if item.kind == "Episode" {
            let episode = match (item.parent_index_number, item.index_number) {
                (Some(s), Some(e)) => format!("S{s}:E{e} · {}", item.name),
                _ => item.name.clone(),
            };
            (
                item.series_name
                    .clone()
                    .unwrap_or_else(|| item.name.clone()),
                Some(episode),
            )
        } else {
            (item.name.clone(), has_logo.then(|| item.name.clone()))
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(match logo {
                // The height sets the size; the width follows the logo's shape.
                Some(path) => div()
                    .mb_2()
                    .child(img(path).h(px(LOGO_HEIGHT)))
                    .into_any_element(),
                None => div()
                    .text_size(px(46.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(TEXT))
                    .line_clamp(2)
                    .child(title)
                    .into_any_element(),
            })
            .when_some(subtitle, |this, subtitle| {
                this.child(
                    div()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT))
                        .child(subtitle),
                )
            })
            .when_some(ui::meta_line(item), |this, meta| this.child(meta))
            .children(actions)
            .when_some(item.overview.clone(), |this, overview| {
                this.child(
                    div()
                        .text_lg()
                        .text_color(rgb(TEXT))
                        .line_height(relative(1.5))
                        .when(!full, |this| this.line_clamp(3))
                        .child(overview),
                )
            })
            .when_some(ui::genre_chips(item), |this, chips| this.child(chips))
            .into_any_element()
    }

    /// The card for `items[ix]`. Without `show_image` (far off screen) it skips
    /// loading the picture, so scrolling only decodes what comes into view.
    #[allow(clippy::too_many_arguments)]
    fn render_card(
        &mut self,
        items: &Arc<Vec<Item>>,
        ix: usize,
        wide: bool,
        selected: bool,
        hover_hero: bool,
        show_image: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = &items[ix];
        let (w, h) = if wide {
            (WIDE_W, WIDE_H)
        } else {
            (POSTER_W, POSTER_H)
        };
        let image = if !show_image {
            None
        } else if wide {
            item.landscape_image()
        } else {
            item.primary_image()
        };
        // Downloaded at the size it is shown, in display pixels.
        let fetch = ImageSize::Height((h * self.scale).round() as u32);
        let image = image.and_then(|image| self.image_path(&image, fetch, cx));
        let played = item.user_data.as_ref().is_some_and(|d| d.played);
        let (title, subtitle) = item.card_lines();
        let initial: SharedString = title
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
            .into();
        // The listeners share the list instead of each cloning the item.
        let (click_items, hover_items, play_items) = (items.clone(), items.clone(), items.clone());
        let playable = item.is_playable();

        div()
            .id(ElementId::Name(format!("card-{}", item.id).into()))
            .w(px(w))
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .cursor_pointer()
            .group("card")
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open(click_items[ix].clone(), window, cx)
            }))
            .when(hover_hero, |this| {
                this.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    let item = &hover_items[ix];
                    let scrolling = this
                        .last_scroll
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(300));
                    if *hovered
                        && !scrolling
                        && this.hovered.as_ref().is_none_or(|h| h.id != item.id)
                    {
                        this.hovered = Some(item.clone());
                        cx.notify();
                    }
                }))
            })
            .child(
                div()
                    .relative()
                    .w(px(w))
                    .h(px(h))
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(rgb(CARD_BG))
                    .border_3()
                    .border_color(rgba(if selected {
                        ui::with_alpha(FOCUS, 0xff)
                    } else {
                        0
                    }))
                    .group_hover("card", |s| s.border_color(rgb(ACCENT)))
                    .child(match image {
                        Some(path) => img(path)
                            .size_full()
                            .object_fit(ObjectFit::Cover)
                            .into_any_element(),
                        None if !show_image => div().into_any_element(),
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
                                .top_2()
                                .right_2()
                                .size(px(26.))
                                .rounded_full()
                                .bg(rgb(ACCENT))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(ui::icon(Icon::Check, 16., ON_ACCENT)),
                        )
                    })
                    // Shown while the mouse is over the card: plays (or resumes)
                    // straight away; the rest of the card opens the item.
                    .when(playable, |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .invisible()
                                .group_hover("card", |s| s.visible())
                                .child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("card-play-{}", item.id).into(),
                                        ))
                                        .size(px(CARD_PLAY))
                                        .rounded_full()
                                        .bg(rgb(ACCENT))
                                        .hover(|s| s.bg(rgb(ACCENT_HOVER)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(ui::icon(Icon::Play, CARD_PLAY * 0.45, ON_ACCENT))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            let item = play_items[ix].clone();
                                            this.play(&item, false, window, cx);
                                        })),
                                ),
                        )
                    })
                    .when_some(item.progress(), |this, progress| {
                        this.child(
                            div()
                                .absolute()
                                .bottom_2()
                                .left_2()
                                .right_2()
                                .h(px(5.))
                                .rounded_full()
                                .bg(rgba(0x0000_0099))
                                .child(
                                    div()
                                        .h_full()
                                        .rounded_full()
                                        .w(relative(progress))
                                        .bg(rgb(ACCENT)),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .mt_1()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(if selected { FOCUS } else { TEXT }))
                    .truncate()
                    .child(title),
            )
            .when_some(subtitle, |this, subtitle| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(rgb(TEXT_DIM))
                        .truncate()
                        .child(subtitle),
                )
            })
            .into_any_element()
    }

    fn render_home(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let hero = self.hero_item();
        let backdrop = self.render_backdrop(hero.as_ref(), window, cx);
        let selected =
            (self.remote_active && self.rail_focus.is_none()).then_some(self.home_selected);
        let viewport = window.viewport_size();
        let viewport_h = viewport.height.as_f32();

        let hero_info = div()
            .flex_none()
            .min_h(px((viewport_h - 400.).max(280.)))
            .flex()
            .flex_col()
            .justify_end()
            .pb_8()
            .child(
                div()
                    .w(relative(0.55))
                    .min_w(px(480.))
                    .when_some(hero, |this, item| {
                        this.child(self.render_overview(&item, false, None, cx))
                    }),
            );

        let mut content = div()
            .id("home")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.home_scroll)
            .on_scroll(cx.listener(|this, _, _, _| this.last_scroll = Some(Instant::now())))
            .px(px(PAGE_PAD))
            .pb(px(PAGE_PAD))
            .flex()
            .flex_col()
            .gap_8()
            .child(hero_info);

        if self.home_rows.is_empty() {
            content = content.child(match &self.views {
                Loadable::Failed(err) => ui::error_status(err.clone()).into_any_element(),
                _ if self.home_pending > 0 => ui::status("Loading…").into_any_element(),
                _ => ui::status("Nothing here yet. Add some media to your server.")
                    .into_any_element(),
            });
        }

        let mut start = 0;
        let rows: Vec<(SharedString, bool, Arc<Vec<Item>>, ScrollHandle)> = self
            .home_rows
            .iter()
            .map(|r| (r.title.clone(), r.wide, r.items.clone(), r.scroll.clone()))
            .collect();
        for (ix, (title, wide, items, scroll)) in rows.into_iter().enumerate() {
            let cards: Vec<AnyElement> = (0..items.len())
                .map(|col| {
                    let wide = wide || items[col].is_wide();
                    let show = near_view(&scroll, col, viewport);
                    let selected = selected == Some(start + col);
                    self.render_card(&items, col, wide, selected, true, show, cx)
                })
                .collect();
            start += items.len();
            content = content.child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(ui::section_title(title))
                    .child(
                        div()
                            .id(ElementId::Name(format!("home-row-{ix}").into()))
                            .overflow_x_scroll()
                            .track_scroll(&scroll)
                            // Under the mouse only the row scrolls, not the page too
                            // (the row's own scroll handler runs before this one).
                            .on_scroll(cx.listener(|this, _, _, cx| {
                                this.last_scroll = Some(Instant::now());
                                cx.stop_propagation();
                            }))
                            .flex()
                            .gap(px(GRID_GAP))
                            .p(px(4.))
                            .children(cards),
                    ),
            );
        }

        div()
            .size_full()
            .relative()
            .children(backdrop)
            .child(content)
            .into_any_element()
    }

    fn render_page_header(
        &mut self,
        page_kind: &PageKind,
        title: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let back = ui::icon_button("back", Icon::Back)
            .on_click(cx.listener(|this, _, window, cx| this.go_back(&Back, window, cx)));
        let mut header = div()
            .flex_none()
            .px(px(PAGE_PAD))
            .pt_6()
            .pb_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(back);
        header = match page_kind {
            PageKind::Folder(item)
                if matches!(
                    item.kind.as_str(),
                    "Series" | "Season" | "BoxSet" | "MusicAlbum"
                ) =>
            {
                let item = item.clone();
                header.child(
                    div()
                        .w(relative(0.55))
                        .min_w(px(480.))
                        .child(self.render_overview(&item, false, None, cx)),
                )
            }
            _ => header.child(div().text_3xl().font_weight(FontWeight::BOLD).child(title)),
        };
        header.into_any_element()
    }

    /// The search page's on-screen keyboard; `selected` counts keys row by row.
    fn render_keyboard(&self, selected: Option<usize>, cx: &mut Context<Self>) -> AnyElement {
        let mut all_keys = keys().enumerate();
        let mut keyboard = div().flex().flex_col().gap(px(KEY_GAP));
        for len in keyboard_rows() {
            let mut row = div().flex().gap(px(KEY_GAP));
            for (index, key) in all_keys.by_ref().take(len) {
                let label: SharedString = match key {
                    Key::Char(c) => c.to_uppercase().to_string().into(),
                    Key::Space => "Space".into(),
                    Key::Delete => "Delete".into(),
                    Key::Clear => "Clear".into(),
                };
                let width = key_span(index) as f32 * (KEY_SIZE + KEY_GAP) - KEY_GAP;
                let focused = selected == Some(index);
                row = row.child(
                    div()
                        .id(ElementId::Name(format!("key-{index}").into()))
                        .flex_none()
                        .w(px(width))
                        .h(px(KEY_SIZE))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_lg()
                        .border_2()
                        .border_color(rgba(if focused {
                            ui::with_alpha(FOCUS, 0xff)
                        } else {
                            0
                        }))
                        .bg(rgba(if focused { CHIP_HOVER } else { CHIP_BG }))
                        .hover(|s| s.bg(rgba(CHIP_HOVER)))
                        .cursor_pointer()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT))
                        .child(label)
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.press_key(key, window, cx)),
                        ),
                );
            }
            keyboard = keyboard.child(row);
        }
        keyboard.into_any_element()
    }

    fn render_grid(
        &mut self,
        page_id: usize,
        items: Arc<Vec<Item>>,
        selected: Option<usize>,
        scroll: UniformListScrollHandle,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if items.is_empty() {
            return div()
                .px(px(PAGE_PAD))
                .child(ui::status("Nothing here."))
                .into_any_element();
        }
        let columns = grid_columns(&items, width);
        let wide = items.iter().any(Item::is_wide);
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
                            .px(px(PAGE_PAD - 4.))
                            .pt(px(4.))
                            .pb(px(GRID_GAP))
                            .flex()
                            .gap(px(GRID_GAP))
                            .children((start..end).map(|ix| {
                                let selected = selected == Some(ix);
                                this.render_card(&items, ix, wide, selected, false, true, cx)
                            }))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&scroll)
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    fn render_detail(
        &mut self,
        item: Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let backdrop = self.render_backdrop(Some(&item), window, cx);
        let resume_secs = item.resume_position_ticks() / TICKS_PER_SECOND;
        let selected = self
            .stack
            .last()
            .filter(|_| self.remote_active && self.rail_focus.is_none())
            .map(|page| page.selected);
        let viewport_h = window.viewport_size().height.as_f32();
        let play_item = item.clone();
        let restart_item = item.clone();
        let buttons =
            div()
                .flex()
                .gap_3()
                .my_2()
                .child(
                    ui::pill_button(
                        "play",
                        Some(Icon::Play),
                        if resume_secs > 0 {
                            format!("Resume from {}", ui::format_time(resume_secs))
                        } else {
                            "Play".to_string()
                        },
                        ButtonStyle::Primary,
                        selected == Some(0),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.play(&play_item, false, window, cx)
                    })),
                )
                .when(resume_secs > 0, |this| {
                    this.child(
                        ui::pill_button(
                            "restart",
                            Some(Icon::Restart),
                            "Play from start",
                            ButtonStyle::Secondary,
                            selected == Some(1),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.play(&restart_item, true, window, cx),
                        )),
                    )
                });
        let buttons = item.is_playable().then(|| buttons.into_any_element());
        let overview = self.render_overview(&item, true, buttons, cx);

        div()
            .size_full()
            .relative()
            .children(backdrop)
            .child(
                div()
                    .id("detail")
                    .size_full()
                    .overflow_y_scroll()
                    .px(px(PAGE_PAD))
                    .pt_6()
                    .pb(px(PAGE_PAD))
                    .flex()
                    .flex_col()
                    .child(ui::icon_button("back", Icon::Back).on_click(
                        cx.listener(|this, _, window, cx| this.go_back(&Back, window, cx)),
                    ))
                    .child(div().flex_none().h(px((viewport_h * 0.28).max(80.))))
                    .child(
                        div()
                            .w(relative(0.55))
                            .min_w(px(520.))
                            .flex()
                            .flex_col()
                            .child(overview),
                    ),
            )
            .into_any_element()
    }

    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.stack.last() else {
            return self.render_home(window, cx);
        };
        let page_id = page.id;
        let title = page.title();
        match &page.kind {
            PageKind::Detail(item) => {
                let item = item.clone();
                return self.render_detail(item, window, cx);
            }
            PageKind::Search(_) => return self.render_search(window, cx),
            PageKind::Folder(_) => {}
        }
        let backdrop_item = match &page.kind {
            PageKind::Folder(item) if !item.is_wide() => Some(item.clone()),
            _ => None,
        };
        let selected = (self.remote_active && self.rail_focus.is_none()).then_some(page.selected);
        let scroll = page.scroll.clone();
        let body = match &page.items {
            Loadable::Loading => div()
                .px(px(PAGE_PAD))
                .child(ui::status("Loading…"))
                .into_any_element(),
            Loadable::Failed(err) => div()
                .px(px(PAGE_PAD))
                .child(ui::error_status(err.clone()))
                .into_any_element(),
            Loadable::Loaded(items) => {
                let items = items.clone();
                let width = content_width(window);
                self.render_grid(page_id, items, selected, scroll, width, cx)
            }
        };
        // Re-borrow: the header needs the page kind, rendering needs &mut self.
        let kind = match &self.stack.last().map(|p| &p.kind) {
            Some(PageKind::Folder(item)) => PageKind::Folder(item.clone()),
            Some(PageKind::Search(term)) => PageKind::Search(term.clone()),
            Some(PageKind::Detail(item)) => PageKind::Detail(item.clone()),
            None => unreachable!(),
        };
        let header = self.render_page_header(&kind, title, cx);
        let backdrop = self.render_backdrop(backdrop_item.as_ref(), window, cx);

        div()
            .size_full()
            .relative()
            .children(backdrop)
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(body),
            )
            .into_any_element()
    }

    /// The search page: the field and the on-screen keyboard in a panel on the
    /// left, the results filling the rest.
    fn render_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.stack.last() else {
            return div().into_any_element();
        };
        let page_id = page.id;
        let term = match &page.kind {
            PageKind::Search(term) => term.clone(),
            _ => String::new(),
        };
        let selected = (self.remote_active && self.rail_focus.is_none()).then_some(page.selected);
        let scroll = page.scroll.clone();
        let status = |message: SharedString| {
            div()
                .px(px(PAGE_PAD))
                .child(ui::status(message))
                .into_any_element()
        };
        let results = match &page.items {
            Loadable::Loading => status("Searching…".into()),
            Loadable::Failed(err) => div()
                .px(px(PAGE_PAD))
                .child(ui::error_status(err.clone()))
                .into_any_element(),
            Loadable::Loaded(items) if items.is_empty() && term.is_empty() => {
                status("Pick letters with the remote or the mouse, or type on a keyboard.".into())
            }
            Loadable::Loaded(items) if items.is_empty() => {
                status(format!("Nothing found for “{term}”.").into())
            }
            Loadable::Loaded(items) => {
                let items = items.clone();
                let width = content_width(window) - SEARCH_PANEL_W;
                // The keyboard's keys come before the results.
                let selected = selected.and_then(|s| s.checked_sub(KEY_COUNT));
                self.render_grid(page_id, items, selected, scroll, width, cx)
            }
        };
        let back = ui::icon_button("back", Icon::Back)
            .on_click(cx.listener(|this, _, window, cx| this.go_back(&Back, window, cx)));

        div()
            .size_full()
            .flex()
            .child(
                div()
                    .flex_none()
                    .w(px(SEARCH_PANEL_W))
                    .h_full()
                    .px(px(PAGE_PAD))
                    .pt_6()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .bg(rgb(HEADER_BG))
                    .child(back)
                    .child(self.search_field.clone())
                    .child(self.render_keyboard(selected, cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pt_6()
                    .flex()
                    .flex_col()
                    .child(results),
            )
            .into_any_element()
    }

    fn render_now_playing(&self, np: &NowPlaying, cx: &mut Context<Self>) -> AnyElement {
        if np.continuing {
            // Between two items: black like the player, with what comes.
            return div()
                .id("now-playing")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgb(0x000000))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(div().text_lg().text_color(rgb(TEXT_DIM)).child("Up next"))
                .child(
                    div()
                        .text_size(px(46.))
                        .font_weight(FontWeight::BOLD)
                        .child(np.title.clone()),
                )
                .into_any_element();
        }
        div()
            .id("now-playing")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x0000_00eb))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .text_color(rgb(TEXT_DIM))
                    .child("Now playing"),
            )
            .child(
                div()
                    .text_size(px(46.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(TEXT))
                    .child(np.title.clone()),
            )
            .when_some(np.decoder.clone(), |this, decoder| {
                this.child(div().text_color(rgb(TEXT_DIM)).child(decoder))
            })
            .child(
                div()
                    .mt_4()
                    .text_color(rgb(TEXT_DIM))
                    .child("Press Back on the remote, or Esc in the player, to come back here."),
            )
            .child(
                ui::pill_button(
                    "stop-playback",
                    None,
                    "Stop playback",
                    ButtonStyle::Secondary,
                    false,
                )
                .mt_2()
                .on_click(cx.listener(|this, _, _, cx| this.stop_playback(cx))),
            )
            .into_any_element()
    }
}

impl Render for JellyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let logged_in = self.client.is_some();
        self.scale = window.scale_factor();
        div()
            .id("root")
            .track_focus(&self.focus_handle)
            .key_context("JellyView")
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::refresh))
            // Before anything else sees the input: it may only wake the screensaver.
            .capture_key_down(cx.listener(|this, _: &KeyDownEvent, _, cx| {
                if this.wake(cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                if this.wake(cx) {
                    cx.stop_propagation();
                }
            }))
            .on_scroll(cx.listener(|this, _, _, cx| {
                this.wake(cx);
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .size_full()
            .relative()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_base()
            .map(|this| {
                if let Some(since) = self.connecting.filter(|_| logged_in) {
                    this.child(self.render_connecting(since))
                } else if logged_in && self.screensaver_shown() {
                    this.child(
                        gpui::image_cache(lru_image_cache("images", IMAGE_CACHE_ITEMS))
                            .size_full()
                            .child(self.render_screensaver(cx)),
                    )
                } else if logged_in {
                    let rail = self.render_rail(cx).into_any_element();
                    let page = self.render_page(window, cx);
                    this.child(
                        gpui::image_cache(lru_image_cache("images", IMAGE_CACHE_ITEMS))
                            .size_full()
                            .flex()
                            .child(rail)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .overflow_hidden()
                                    .child(page),
                            ),
                    )
                    .when(self.account_menu, |this| {
                        this.child(self.render_account_menu(cx))
                    })
                } else {
                    this.child(self.render_login(cx))
                }
            })
            .when(logged_in && self.up_next.is_some(), |this| {
                this.child(self.render_up_next(cx))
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
                        .bottom_6()
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .max_w(px(720.))
                                .px_4()
                                .py_3()
                                .rounded_lg()
                                .bg(rgb(if is_error { DANGER } else { HEADER_BG }))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .child(message),
                        ),
                )
            })
    }
}

/// Whether card `ix` of a home row is on screen or close to it, judging by
/// where the last frame laid it out. Of the cards not laid out yet, the first
/// few count as near: they fill the first frame.
fn near_view(row: &ScrollHandle, ix: usize, viewport: Size<Pixels>) -> bool {
    const MARGIN: f32 = 600.;
    let Some(bounds) = row.bounds_for_item(ix) else {
        return ix < 12;
    };
    // The row's own scroll isn't in its children's bounds; the page's is.
    let x = (bounds.origin.x + row.offset().x).as_f32();
    let y = bounds.origin.y.as_f32();
    x + bounds.size.width.as_f32() > -MARGIN
        && x < viewport.width.as_f32() + MARGIN
        && y + bounds.size.height.as_f32() > -MARGIN
        && y < viewport.height.as_f32() + MARGIN
}

/// Width of the page area right of the rail.
fn content_width(window: &Window) -> f32 {
    window.viewport_size().width.as_f32() - RAIL_W
}

/// Columns of a card grid, sized for the widest card shape present.
fn grid_columns(items: &[Item], content_width: f32) -> usize {
    let card_w = if items.iter().any(Item::is_wide) {
        WIDE_W
    } else {
        POSTER_W
    };
    let available = content_width - 2. * PAGE_PAD;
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
    use super::{
        Direction::*, FIRST_LETTER, KEY_COUNT, Key, grid_rows, keyboard_rows, keys, step, step_key,
    };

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

    #[test]
    fn keyboard_layout_is_consistent() {
        assert_eq!(keys().count(), KEY_COUNT);
        assert_eq!(keyboard_rows().sum::<usize>(), KEY_COUNT);
        assert_eq!(keys().nth(FIRST_LETTER), Some(Key::Char('a')));
    }

    #[test]
    fn highlight_moves_over_keyboard() {
        let key = |index: Option<usize>| index.and_then(|i| keys().nth(i));
        let at = |c: char| keys().position(|k| k == Key::Char(c)).unwrap();
        assert_eq!(key(step_key(at('a'), Right)), Some(Key::Char('b')));
        assert_eq!(key(step_key(at('a'), Down)), Some(Key::Char('g')));
        assert_eq!(step_key(at('a'), Left), None); // to the rail
        assert_eq!(step_key(at('f'), Right), None); // to the results
        // The bottom row's keys span two columns each.
        assert_eq!(key(step_key(at('5'), Down)), Some(Key::Space));
        assert_eq!(key(step_key(at('8'), Down)), Some(Key::Delete));
        assert_eq!(key(step_key(at('0'), Down)), Some(Key::Clear));
        let delete = keys().position(|k| k == Key::Delete).unwrap();
        assert_eq!(key(step_key(delete, Up)), Some(Key::Char('7')));
        assert_eq!(key(step_key(delete, Right)), Some(Key::Clear));
        assert_eq!(key(step_key(delete, Down)), Some(Key::Delete));
        assert_eq!(key(step_key(KEY_COUNT - 1, Right)), None);
    }
}
