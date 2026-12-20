//! Signing in, and waiting for the server at startup.
//!
//! The sign-in screen first finds the server: the ones that answer on the
//! local network are listed, and an address can be typed. Then it shows a
//! Quick Connect code to approve from another Jellyfin app, so the TV remote
//! is enough; a username and password work too, with a keyboard.
//!
//! Signed in from an earlier run, the connecting screen shows until the server
//! answers: right after boot the network can take a while.

use std::time::{Duration, Instant};

use anyhow::anyhow;
use gpui::{
    AnyElement, Context, Entity, Focusable, FontWeight, SharedString, Window, div, img, prelude::*,
    px, rgb, rgba,
};

use super::{JellyView, Loadable};
use crate::assets::LOGO;
use crate::cec::RemoteKey;
use crate::config;
use crate::jellyfin::{self, Client, FoundServer, Session};
use crate::net;
use crate::text_field::{FieldEvent, TextField};
use crate::theme::*;
use crate::ui::{self, ButtonStyle};

/// How long each search for servers listens for answers, and the pause between.
const DISCOVERY_LISTEN: Duration = Duration::from_millis(1500);
const DISCOVERY_PAUSE: Duration = Duration::from_secs(3);
const QUICK_CONNECT_POLL: Duration = Duration::from_secs(2);
const CONNECT_RETRY: Duration = Duration::from_secs(2);
/// After this long, the connecting screen suggests what to check.
const CONNECT_HINT_AFTER: Duration = Duration::from_secs(15);

/// The server being signed in to.
pub(super) struct LoginServer {
    pub url: String,
    pub name: SharedString,
}

pub(super) enum QuickConnectState {
    Starting,
    Code(SharedString),
    /// Turned off on the server, or it failed.
    Unavailable(SharedString),
}

impl JellyView {
    // ------------------------------------------------------ connecting

    /// Shows the connecting screen until the saved session's server answers,
    /// then loads the home page.
    pub(super) fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.client.as_ref().map(|c| c.session.server.clone()) else {
            return;
        };
        self.connecting = Some(Instant::now());
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let url = server.clone();
                let result = net::run(move || jellyfin::server_info(&url)).await;
                let reachable = matches!(result, Ok(Ok(_)));
                let still_waiting = this
                    .update_in(cx, |this, window, cx| {
                        let current = this.client.as_ref().map(|c| c.session.server.as_str());
                        if this.connecting.is_none() || current != Some(server.as_str()) {
                            return false;
                        }
                        if reachable {
                            this.connecting = None;
                            this.load_home(window, cx);
                            cx.notify();
                            return false;
                        }
                        cx.notify(); // the hint appears after a while
                        true
                    })
                    .unwrap_or(false);
                if !still_waiting {
                    return;
                }
                cx.background_executor().timer(CONNECT_RETRY).await;
            }
        })
        .detach();
    }

    pub(super) fn render_connecting(&self, since: Instant) -> AnyElement {
        let server = self
            .client
            .as_ref()
            .map(|c| c.session.server.clone())
            .unwrap_or_default();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .child(img(LOGO).w(px(131.)).h(px(160.)))
            .child(
                div()
                    .mt_4()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Connecting…"),
            )
            .child(ui::status(format!("Waiting for {server}")))
            .when(since.elapsed() >= CONNECT_HINT_AFTER, |this| {
                this.child(
                    div()
                        .max_w(px(560.))
                        .text_center()
                        .text_color(rgb(TEXT_DIM))
                        .child(
                            "Check that this device is on the network and the server is running.",
                        ),
                )
            })
            .into_any_element()
    }

    // ----------------------------------------------------- sign-in flow

    /// Opens the sign-in screen: on the last server if there was one,
    /// otherwise looking for servers.
    pub(super) fn start_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.server_field.read(cx).text().trim().to_string();
        if last.is_empty() {
            self.pick_server(window, cx);
        } else {
            self.choose_server(last, window, cx);
        }
    }

    /// Back to the server list, which keeps looking for servers.
    pub(super) fn pick_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.login_generation += 1;
        self.login_server = None;
        self.login_selected = 0;
        self.login_error = None;
        window.focus(&self.server_field.focus_handle(cx), cx);
        let generation = self.login_generation;
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let found = net::run(|| jellyfin::discover(DISCOVERY_LISTEN)).await;
                let found = match found {
                    Ok(Ok(found)) => found,
                    // No network yet: keep trying.
                    Ok(Err(err)) => {
                        log::debug!("server discovery: {err:#}");
                        Vec::new()
                    }
                    Err(_) => return,
                };
                let current = this
                    .update(cx, |this, cx| {
                        if this.login_generation != generation {
                            return false;
                        }
                        if this.found_servers != found {
                            this.found_servers = found;
                            let last = this.login_targets().saturating_sub(1);
                            this.login_selected = this.login_selected.min(last);
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !current {
                    return;
                }
                cx.background_executor().timer(DISCOVERY_PAUSE).await;
            }
        })
        .detach();
        cx.notify();
    }

    /// Checks that `address` is a Jellyfin server, then signs in to it.
    pub(super) fn choose_server(
        &mut self,
        address: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let url = match jellyfin::normalize_server_url(&address) {
            Ok(url) => url,
            Err(err) => {
                self.login_error = Some(format!("{err:#}").into());
                cx.notify();
                return;
            }
        };
        self.login_generation += 1;
        let generation = self.login_generation;
        self.checking_server = true;
        self.login_error = None;
        cx.notify();
        let check = url.clone();
        let rx = net::run(move || jellyfin::server_info(&check));
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update_in(cx, |this, window, cx| {
                if this.login_generation != generation {
                    return;
                }
                this.checking_server = false;
                match result {
                    Ok(info) => {
                        set_text(&this.server_field, &url, cx);
                        let name = if info.server_name.is_empty() {
                            url.clone()
                        } else {
                            info.server_name
                        };
                        this.login_server = Some(LoginServer {
                            url,
                            name: name.into(),
                        });
                        this.login_selected = 0;
                        this.focus_first_empty_login_field(window, cx);
                        this.start_quick_connect(window, cx);
                    }
                    Err(err) => {
                        // Back to the list, which keeps looking for servers.
                        this.login_server = None;
                        this.pick_server(window, cx);
                        this.login_error = Some(format!("{err:#}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Shows a Quick Connect code and signs in once it is approved. A new
    /// code replaces one the server dropped (they expire).
    fn start_quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.login_server.as_ref().map(|s| s.url.clone()) else {
            return;
        };
        let generation = self.login_generation;
        self.quick_connect = QuickConnectState::Starting;
        let device_id = config::device_id();
        cx.spawn_in(window, async move |this, cx| {
            let current = |this: &gpui::WeakEntity<JellyView>,
                           cx: &mut gpui::AsyncWindowContext| {
                this.update(cx, |this, _| this.login_generation == generation)
                    .unwrap_or(false)
            };
            let url = server.clone();
            let enabled = net::run(move || jellyfin::quick_connect_enabled(&url)).await;
            if !matches!(enabled, Ok(Ok(true))) {
                this.update(cx, |this, cx| {
                    if this.login_generation == generation {
                        this.quick_connect = QuickConnectState::Unavailable(
                            "Quick Connect is off on this server. Turn it on in the \
                             Dashboard under General, or sign in with a password."
                                .into(),
                        );
                        cx.notify();
                    }
                })
                .ok();
                return;
            }
            'request: loop {
                let (url, id) = (server.clone(), device_id.clone());
                let request = match net::run(move || jellyfin::quick_connect_start(&url, &id)).await
                {
                    Ok(Ok(request)) => request,
                    Ok(Err(err)) => {
                        log::warn!("quick connect: {err:#}");
                        this.update(cx, |this, cx| {
                            if this.login_generation == generation {
                                this.quick_connect = QuickConnectState::Unavailable(
                                    "Could not get a Quick Connect code; sign in with a password."
                                        .into(),
                                );
                                cx.notify();
                            }
                        })
                        .ok();
                        return;
                    }
                    Err(_) => return,
                };
                let shown = this
                    .update(cx, |this, cx| {
                        if this.login_generation != generation {
                            return false;
                        }
                        this.quick_connect = QuickConnectState::Code(request.code.clone().into());
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !shown {
                    return;
                }
                loop {
                    cx.background_executor().timer(QUICK_CONNECT_POLL).await;
                    if !current(&this, cx) {
                        return;
                    }
                    let (url, id, secret) =
                        (server.clone(), device_id.clone(), request.secret.clone());
                    match net::run(move || jellyfin::quick_connect_approved(&url, &id, &secret))
                        .await
                    {
                        Ok(Ok(false)) => continue,
                        Ok(Ok(true)) => break,
                        // Expired or forgotten by the server: get a new code.
                        Ok(Err(err)) => {
                            log::info!("quick connect request ended: {err:#}");
                            continue 'request;
                        }
                        Err(_) => return,
                    }
                }
                let (url, id, secret) = (server.clone(), device_id.clone(), request.secret);
                let session =
                    net::run(move || jellyfin::authenticate_quick_connect(&url, &id, &secret))
                        .await
                        .unwrap_or_else(|_| Err(anyhow!("cancelled")));
                this.update_in(cx, |this, window, cx| {
                    if this.login_generation != generation {
                        return;
                    }
                    match session {
                        Ok(session) => this.signed_in(session, window, cx),
                        Err(err) => {
                            this.login_error = Some(format!("{err:#}").into());
                            this.start_quick_connect(window, cx);
                        }
                    }
                    cx.notify();
                })
                .ok();
                return;
            }
        })
        .detach();
    }

    pub(super) fn on_login_field_event(
        &mut self,
        field: &Entity<TextField>,
        event: &FieldEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FieldEvent::Submit if *field == self.server_field => {
                let mut address = self.server_field.read(cx).text().trim().to_string();
                // Enter on a server highlighted with the arrow keys.
                if address.is_empty()
                    && self.remote_active
                    && let Some(server) = self.found_servers.get(self.login_selected)
                {
                    address = server.address.clone();
                }
                self.choose_server(address, window, cx);
            }
            FieldEvent::Submit => self.submit_login(window, cx),
            FieldEvent::FocusNext if *field == self.server_field => {}
            FieldEvent::FocusNext => {
                let next = if *field == self.user_field {
                    &self.pass_field
                } else {
                    &self.user_field
                };
                window.focus(&next.focus_handle(cx), cx);
            }
            FieldEvent::Changed => {
                if self.login_error.take().is_some() {
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn focus_first_empty_login_field(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = if self.login_server.is_none() {
            &self.server_field
        } else if self.user_field.read(cx).text().is_empty() {
            &self.user_field
        } else {
            &self.pass_field
        };
        window.focus(&target.focus_handle(cx), cx);
    }

    pub(super) fn submit_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.logging_in {
            return;
        }
        let Some(server) = self.login_server.as_ref().map(|s| s.url.clone()) else {
            return;
        };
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

        let generation = self.login_generation;
        let device_id = config::device_id();
        let rx = net::run(move || jellyfin::authenticate(&server, &user, &pass, &device_id));
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("login cancelled")));
            this.update_in(cx, |this, window, cx| {
                this.logging_in = false;
                if this.login_generation != generation {
                    return;
                }
                match result {
                    Ok(session) => this.signed_in(session, window, cx),
                    Err(err) => this.login_error = Some(format!("{err:#}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn signed_in(&mut self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = config::save_session(&session) {
            log::warn!("could not save session: {err:#}");
        }
        // Stops the sign-in screen's discovery and Quick Connect.
        self.login_generation += 1;
        self.pass_field.update(cx, |f, cx| f.clear(cx));
        self.user_field.update(cx, |f, cx| {
            f.clear(cx);
            f.push_str(&session.user_name, cx);
        });
        self.client = Some(Client::new(session));
        self.listen_for_cast(window, cx);
        self.views = Loadable::Loading;
        self.stack.clear();
        self.load_home(window, cx);
        window.focus(&self.focus_handle, cx);
    }

    // ------------------------------------------------------------ remote

    /// Things the remote can highlight on the sign-in screen: the servers
    /// found, or "Change server".
    fn login_targets(&self) -> usize {
        if self.login_server.is_some() {
            1
        } else {
            self.found_servers.len()
        }
    }

    pub(super) fn on_remote_sign_in(
        &mut self,
        key: RemoteKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.login_targets();
        match key {
            RemoteKey::Back if self.login_server.is_some() => self.pick_server(window, cx),
            RemoteKey::Up => self.login_selected = self.login_selected.saturating_sub(1),
            RemoteKey::Down if targets > 0 => {
                self.login_selected = (self.login_selected + 1).min(targets - 1)
            }
            RemoteKey::Select | RemoteKey::Play | RemoteKey::PlayPause if targets > 0 => {
                if !self.remote_active {
                    // The first press only shows where the highlight is.
                } else if self.login_server.is_some() {
                    self.pick_server(window, cx);
                } else if let Some(server) = self.found_servers.get(self.login_selected) {
                    let address = server.address.clone();
                    self.choose_server(address, window, cx);
                }
            }
            _ => {}
        }
        self.remote_active = true;
        cx.notify();
    }

    // ------------------------------------------------------------ render

    pub(super) fn render_login(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let subtitle: SharedString = match &self.login_server {
            Some(server) => format!("Sign in to {}", server.name).into(),
            None => "Pick your Jellyfin server".into(),
        };
        let body = if self.login_server.is_some() {
            self.render_sign_in_step(cx)
        } else {
            self.render_server_step(cx)
        };
        div()
            .id("login-screen")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .overflow_y_scroll()
            .child(
                div()
                    .w(px(480.))
                    .my_8()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .rounded_xl()
                    .bg(rgb(HEADER_BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex()
                            .justify_center()
                            .child(img(LOGO).w(px(105.)).h(px(128.))),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_3xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child("Jellyview"),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_color(rgb(TEXT_DIM))
                            .mb_2()
                            .child(subtitle),
                    )
                    .child(body)
                    .when_some(self.login_error.clone(), |this, err| {
                        this.child(div().text_sm().text_color(rgb(DANGER)).child(err))
                    }),
            )
    }

    fn render_server_step(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.remote_active.then_some(self.login_selected);
        let servers: Vec<AnyElement> = self
            .found_servers
            .iter()
            .enumerate()
            .map(|(ix, server)| {
                let address = server.address.clone();
                server_button(ix, server, focused == Some(ix))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_server(address.clone(), window, cx)
                    }))
                    .into_any_element()
            })
            .collect();
        let label = |text: &'static str| div().text_sm().text_color(rgb(TEXT_DIM)).child(text);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .map(|this| {
                if servers.is_empty() {
                    this.child(ui::status("Looking for servers on your network…"))
                } else {
                    this.child(label("On your network")).children(servers)
                }
            })
            .child(div().mt_3().child(label("Or enter its address")))
            .child(self.server_field.clone())
            .child(
                div().mt_2().flex().child(
                    ui::pill_button(
                        "continue",
                        None,
                        if self.checking_server {
                            "Connecting…"
                        } else {
                            "Continue"
                        },
                        ButtonStyle::Primary,
                        false,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let address = this.server_field.read(cx).text().to_string();
                        this.choose_server(address, window, cx);
                    })),
                ),
            )
            .into_any_element()
    }

    fn render_sign_in_step(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let label = |text: &'static str| div().text_sm().text_color(rgb(TEXT_DIM)).child(text);
        let quick_connect = match &self.quick_connect {
            QuickConnectState::Starting => ui::status("Getting a Quick Connect code…"),
            QuickConnectState::Code(code) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .p_4()
                .rounded_lg()
                .bg(rgb(INPUT_BG))
                .child(
                    div()
                        .text_size(px(44.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(ACCENT))
                        .child(spaced(code)),
                )
                .child(
                    div()
                        .text_center()
                        .text_sm()
                        .text_color(rgb(TEXT_DIM))
                        .child(
                            "In a Jellyfin app where you're signed in, open your \
                             profile → Quick Connect and enter this code.",
                        ),
                ),
            QuickConnectState::Unavailable(message) => div()
                .text_sm()
                .text_color(rgb(TEXT_DIM))
                .child(message.clone()),
        };
        let change_focused = self.remote_active && self.login_selected == 0;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(quick_connect)
            .child(div().mt_3().child(label("Or sign in with a password")))
            .child(self.user_field.clone())
            .child(self.pass_field.clone())
            .child(
                div()
                    .mt_2()
                    .flex()
                    .justify_between()
                    .child(
                        ui::pill_button(
                            "login",
                            None,
                            if self.logging_in {
                                "Signing in…"
                            } else {
                                "Sign in"
                            },
                            ButtonStyle::Primary,
                            false,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.submit_login(window, cx))),
                    )
                    .child(
                        ui::pill_button(
                            "change-server",
                            None,
                            "Change server",
                            ButtonStyle::Secondary,
                            change_focused,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.pick_server(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

fn server_button(ix: usize, server: &FoundServer, focused: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(("server", ix))
        .flex()
        .flex_col()
        .px_4()
        .py_3()
        .rounded_lg()
        .bg(rgb(CARD_BG))
        .border_2()
        .border_color(if focused { rgb(FOCUS) } else { rgb(BORDER) })
        .hover(|s| s.bg(rgba(CHIP_HOVER)))
        .cursor_pointer()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(server.name.clone()),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(TEXT_DIM))
                .child(server.address.clone()),
        )
}

/// "123456" as "123 456", easier to read off a TV.
fn spaced(code: &str) -> String {
    let mid = code.len() / 2;
    if code.len() >= 6 && code.is_char_boundary(mid) {
        format!("{} {}", &code[..mid], &code[mid..])
    } else {
        code.to_string()
    }
}

fn set_text(field: &Entity<TextField>, text: &str, cx: &mut Context<JellyView>) {
    field.update(cx, |f, cx| {
        f.clear(cx);
        f.push_str(text, cx);
    });
}
