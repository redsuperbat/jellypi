//! After something plays to the end, the next item is offered: the next one in
//! the queue, else the series' next episode. A card in the corner counts down
//! and then plays it; Select or Play plays it at once, Back cancels.

use std::time::{Duration, Instant};

use anyhow::anyhow;
use gpui::{AnyElement, Context, FontWeight, ObjectFit, Window, div, img, prelude::*, px, rgb};

use super::JellyView;
use crate::assets::Icon;
use crate::cec::RemoteKey;
use crate::jellyfin::{ImageSize, Item};
use crate::net;
use crate::player::{self, Start};
use crate::theme::*;
use crate::ui::{self, ButtonStyle};

const COUNTDOWN: Duration = Duration::from_secs(10);
const CARD_W: f32 = 420.;

pub(super) struct UpNext {
    item: Item,
    /// What follows it.
    queue: Vec<Item>,
    deadline: Instant,
    /// The remote's highlight is on Cancel rather than Play now.
    on_cancel: bool,
}

impl JellyView {
    /// Sets what plays after the playing item.
    pub(super) fn set_queue(&mut self, queue: Vec<Item>) {
        player::set_queue(queue.iter().map(|item| item.id.clone()).collect());
        self.queue = queue;
    }

    /// Drops the queue and the offer of what's next.
    pub(super) fn clear_queue(&mut self) {
        self.set_queue(Vec::new());
        self.up_next = None;
        self.up_next_generation += 1;
    }

    pub(super) fn clear_queue_and_notify(&mut self, cx: &mut Context<Self>) {
        self.clear_queue();
        cx.notify();
    }

    /// `finished` played to the end: offers the next item in the queue, or
    /// the next episode.
    pub(super) fn offer_next(&mut self, finished: Item, cx: &mut Context<Self>) {
        let mut queue = std::mem::take(&mut self.queue);
        self.set_queue(Vec::new());
        if !queue.is_empty() {
            let item = queue.remove(0);
            return self.show_up_next(item, queue, cx);
        }
        if finished.kind != "Episode" {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.up_next_generation += 1;
        let generation = self.up_next_generation;
        let rx = net::run(move || client.next_episode(&finished));
        cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update(cx, |this, cx| {
                // Something else started meanwhile, or the offer was dropped.
                if this.up_next_generation != generation || this.now_playing.is_some() {
                    return;
                }
                match result {
                    Ok(Some(next)) => this.show_up_next(next, Vec::new(), cx),
                    Ok(None) => {}
                    Err(err) => log::warn!("next episode: {err:#}"),
                }
            })
            .ok();
        })
        .detach();
    }

    fn show_up_next(&mut self, item: Item, queue: Vec<Item>, cx: &mut Context<Self>) {
        self.up_next = Some(UpNext {
            item,
            queue,
            deadline: Instant::now() + COUNTDOWN,
            on_cancel: false,
        });
        cx.notify();
    }

    fn play_up_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(up) = self.up_next.take() {
            self.start_playback(up.item, Start::resume(), up.queue, window, cx);
        }
    }

    /// Called every second: plays the next item when the countdown is over.
    pub(super) fn tick_up_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(up) = &self.up_next else {
            return;
        };
        if Instant::now() >= up.deadline {
            self.play_up_next(window, cx);
        } else {
            cx.notify(); // the seconds left
        }
    }

    pub(super) fn on_remote_up_next(
        &mut self,
        key: RemoteKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(up) = &mut self.up_next else {
            return;
        };
        self.remote_active = true;
        match key {
            RemoteKey::Left => up.on_cancel = false,
            RemoteKey::Right => up.on_cancel = true,
            RemoteKey::Select if up.on_cancel => self.clear_queue(),
            RemoteKey::Select | RemoteKey::Play | RemoteKey::PlayPause => {
                return self.play_up_next(window, cx);
            }
            RemoteKey::Back | RemoteKey::Stop => self.clear_queue(),
            RemoteKey::Home => {
                self.clear_queue();
                return self.go_home(window, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// The card in the bottom right corner: the item's picture, what it is,
    /// the seconds left, and Play now / Cancel.
    pub(super) fn render_up_next(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(up) = &self.up_next else {
            return div().into_any_element();
        };
        let item = up.item.clone();
        let seconds = up
            .deadline
            .saturating_duration_since(Instant::now())
            .as_secs_f32()
            .ceil() as u64;
        let play_focused = self.remote_active && !up.on_cancel;
        let cancel_focused = self.remote_active && up.on_cancel;
        let image_h = CARD_W * 9. / 16.;
        let fetch = ImageSize::Height((image_h * self.scale).round() as u32);
        let image = item
            .landscape_image()
            .and_then(|image| self.image_path(&image, fetch, cx));
        let (title, subtitle) = item.card_lines();

        div()
            .id("up-next")
            .occlude()
            .absolute()
            .right(px(PAGE_PAD))
            .bottom(px(PAGE_PAD))
            .w(px(CARD_W))
            .rounded_xl()
            .overflow_hidden()
            .bg(rgb(HEADER_BG))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .w_full()
                    .h(px(image_h))
                    .bg(rgb(CARD_BG))
                    .when_some(image, |this, path| {
                        this.child(img(path).size_full().object_fit(ObjectFit::Cover))
                    }),
            )
            .child(
                div()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(ACCENT))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Up next in {seconds} s")),
                    )
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_clamp(2)
                            .child(title),
                    )
                    .when_some(subtitle, |this, subtitle| {
                        this.child(div().text_color(rgb(TEXT_DIM)).truncate().child(subtitle))
                    })
                    .child(
                        div()
                            .mt_3()
                            .flex()
                            .gap_3()
                            .child(
                                ui::pill_button(
                                    "up-next-play",
                                    Some(Icon::Play),
                                    "Play now",
                                    ButtonStyle::Primary,
                                    play_focused,
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.play_up_next(window, cx)
                                    }),
                                ),
                            )
                            .child(
                                ui::pill_button(
                                    "up-next-cancel",
                                    None,
                                    "Cancel",
                                    ButtonStyle::Secondary,
                                    cancel_focused,
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.clear_queue_and_notify(cx)),
                                ),
                            ),
                    ),
            )
            .into_any_element()
    }
}
