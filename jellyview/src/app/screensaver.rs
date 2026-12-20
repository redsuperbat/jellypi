//! The screensaver: after a while without input, a montage of the libraries'
//! backdrops, each crossfading into the next, with the title's logo, and the
//! mouse cursor hidden. Any key, remote button or mouse movement brings back
//! the page as it was, without doing anything else.
//!
//! Between fades nothing moves, so the Raspberry Pi's GPU draws nothing.
//!
//! `JELLYVIEW_SCREENSAVER` sets the minutes without input before it starts
//! (default 5); `0` or `off` turns it off.

use std::time::{Duration, Instant};

use anyhow::anyhow;
use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, ElementId, FontWeight, Keystroke, ObjectFit,
    Window, div, img, linear_color_stop, linear_gradient, prelude::*, px, relative, rgb, rgba,
};

use super::{BACKDROP_FETCH, JellyView, LOGO_FETCH};
use crate::jellyfin::{self, Item};
use crate::net;
use crate::theme::*;

const DEFAULT_MINUTES: u64 = 5;
/// How often the idle time and the slides are checked.
pub(super) const TICK: Duration = Duration::from_secs(1);
/// How long each backdrop shows, and how long it takes to fade slowly into
/// the next.
const SLIDE_TIME: Duration = Duration::from_secs(5 * 60);
const FADE: Duration = Duration::from_secs(3);
/// A slide whose picture isn't ready by then is skipped.
const SLIDE_PATIENCE: Duration = Duration::from_secs(20);
const SAVER_LOGO_HEIGHT: f32 = 96.;
/// Bound to an action that does nothing. GPUI has no call to hide the mouse
/// cursor, but hides it until the mouse moves when a key runs an action, so
/// the screensaver presses this key to hide it.
pub(super) const HIDE_CURSOR_KEY: &str = "f24";

/// Minutes without input before the screensaver starts, from the environment.
pub(super) fn idle_after() -> Option<Duration> {
    parse_idle(std::env::var("JELLYVIEW_SCREENSAVER").ok().as_deref())
}

fn parse_idle(value: Option<&str>) -> Option<Duration> {
    let minutes = match value.map(str::trim) {
        None | Some("") => DEFAULT_MINUTES as f64,
        Some("off") => return None,
        Some(value) => match value.parse::<f64>() {
            Ok(minutes) if minutes.is_finite() => minutes,
            _ => {
                log::warn!(
                    "JELLYVIEW_SCREENSAVER={value:?} is not minutes; using {DEFAULT_MINUTES}"
                );
                DEFAULT_MINUTES as f64
            }
        },
    };
    (minutes > 0.).then(|| Duration::from_secs_f64(minutes * 60.))
}

pub(super) struct Screensaver {
    /// Random movies and shows, all with a backdrop.
    slides: Vec<Item>,
    /// The slide on screen; None until the first picture has downloaded.
    shown: Option<usize>,
    /// The slide after, whose picture is fetched ahead.
    next: usize,
    /// When the shown slide came up (or, before the first, when they loaded).
    since: Instant,
    /// The slide before, fading out over the shown one.
    fading: Option<usize>,
}

impl JellyView {
    /// Called every [`TICK`]: starts the screensaver once idle long enough, and
    /// moves it to the next slide when it's time.
    pub(super) fn on_idle_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tick_up_next(window, cx);
        if self.now_playing.is_some() {
            // Idle time starts again when playback ends.
            self.last_input = Instant::now();
            return;
        }
        if self.screensaver.is_some() {
            self.advance_screensaver(cx);
            if self.screensaver_shown() && cx.is_cursor_visible() {
                // After this update: the key's dispatch mustn't reach this view.
                window.defer(cx, |window, cx| {
                    if let Ok(key) = Keystroke::parse(HIDE_CURSOR_KEY) {
                        window.dispatch_keystroke(key, cx);
                    }
                });
            }
            return;
        }
        let Some(after) = self.screensaver_after else {
            return;
        };
        if self.screensaver_loading
            || self.client.is_none()
            || self.connecting.is_some()
            || self.last_input.elapsed() < after
        {
            return;
        }
        self.start_screensaver(cx);
    }

    fn start_screensaver(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.screensaver_loading = true;
        let generation = self.screensaver_generation;
        let rx = net::run(move || client.random_backdrops());
        cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update(cx, |this, cx| {
                if this.screensaver_generation != generation {
                    return; // woken up meanwhile
                }
                this.screensaver_loading = false;
                let slides: Vec<Item> = match result {
                    Ok(items) => items
                        .into_iter()
                        .filter(|item| item.backdrop_image().is_some())
                        .collect(),
                    Err(err) => {
                        if !jellyfin::is_unauthorized(&err) {
                            log::warn!("screensaver: {err:#}");
                        }
                        Vec::new()
                    }
                };
                if slides.is_empty() {
                    // Try again after another idle stretch.
                    this.last_input = Instant::now();
                    return;
                }
                this.screensaver = Some(Screensaver {
                    slides,
                    shown: None,
                    next: 0,
                    since: Instant::now(),
                    fading: None,
                });
                this.advance_screensaver(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Shows the next slide once the shown one has had its time and the next
    /// one's picture is on disk; skips a picture that doesn't come.
    fn advance_screensaver(&mut self, cx: &mut Context<Self>) {
        let Some(saver) = &mut self.screensaver else {
            return;
        };
        if saver.fading.is_some() && saver.since.elapsed() >= FADE {
            // Faded out: stop drawing it.
            saver.fading = None;
            cx.notify();
        }
        let waited = saver.since.elapsed();
        if saver.shown.is_some() && waited < SLIDE_TIME {
            return;
        }
        let len = saver.slides.len();
        let (next, shown) = (saver.next, saver.shown);
        let item = saver.slides[next].clone();
        let ready = self.prefetch_slide(&item, cx);

        let Some(saver) = &mut self.screensaver else {
            return;
        };
        if ready {
            saver.fading = saver.shown.filter(|&shown| shown != next);
            saver.shown = Some(next);
            saver.next = (next + 1) % len;
            saver.since = Instant::now();
            cx.notify();
        } else if waited >= SLIDE_TIME + SLIDE_PATIENCE {
            // Failed or too slow: try the one after (but not the one on screen).
            let after = (next + 1) % len;
            saver.next = if Some(after) == shown {
                (after + 1) % len
            } else {
                after
            };
            if shown.is_none() {
                saver.since = Instant::now() - SLIDE_TIME;
            }
        }
    }

    /// Starts downloading the slide's pictures; true once its backdrop is ready.
    fn prefetch_slide(&mut self, item: &Item, cx: &mut Context<Self>) -> bool {
        if let Some(logo) = item.logo_image() {
            self.image_path(&logo, LOGO_FETCH, cx);
        }
        item.backdrop_image()
            .and_then(|image| self.image_path(&image, BACKDROP_FETCH, cx))
            .is_some()
    }

    /// Records input. If the screensaver was up, it goes away and true says the
    /// input should do nothing else.
    pub(super) fn wake(&mut self, cx: &mut Context<Self>) -> bool {
        self.last_input = Instant::now();
        if !self.screensaver_loading && self.screensaver.is_none() {
            return false;
        }
        self.screensaver_generation += 1;
        self.screensaver_loading = false;
        let was_shown = self
            .screensaver
            .take()
            .is_some_and(|saver| saver.shown.is_some());
        if was_shown {
            cx.notify();
        }
        was_shown
    }

    pub(super) fn screensaver_shown(&self) -> bool {
        self.screensaver
            .as_ref()
            .is_some_and(|saver| saver.shown.is_some())
    }

    /// The shown backdrop full screen with its logo (or title) bottom left, the
    /// slide before fading out on top.
    pub(super) fn render_screensaver(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(saver) = &self.screensaver else {
            return div().into_any_element();
        };
        let Some(shown) = saver.shown else {
            return div().into_any_element();
        };
        let item = saver.slides[shown].clone();
        let before = saver.fading.map(|ix| saver.slides[ix].clone());
        let next = saver.slides[saver.next].clone();

        let shown_slide = self.render_slide(&item, cx);
        let before_slide = before.map(|item| self.render_slide(&item, cx));
        // Drawn a pixel wide, under everything, so it is decoded before it shows.
        let next_path = next
            .backdrop_image()
            .and_then(|image| self.image_path(&image, BACKDROP_FETCH, cx));

        div()
            .id("screensaver")
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(0x000000))
            .when_some(next_path, |this, path| {
                this.child(img(path).absolute().top_0().left_0().size(px(1.)))
            })
            .child(shown_slide)
            .when_some(before_slide, |this, slide| {
                this.child(slide.with_animation(
                    ElementId::NamedInteger("screensaver-fade".into(), shown as u64),
                    Animation::new(FADE).with_easing(gpui::ease_in_out),
                    |this, delta| this.opacity(1. - delta),
                ))
            })
            // Fades in from black when it starts.
            .with_animation(
                "screensaver-in",
                Animation::new(FADE).with_easing(gpui::ease_in_out),
                |this, delta| this.opacity(delta),
            )
            .into_any_element()
    }

    /// One slide: the backdrop, darkened along the bottom under the caption.
    fn render_slide(&mut self, item: &Item, cx: &mut Context<Self>) -> gpui::Div {
        let backdrop = item
            .backdrop_image()
            .and_then(|image| self.image_path(&image, BACKDROP_FETCH, cx));
        let logo = item
            .logo_image()
            .and_then(|image| self.image_path(&image, LOGO_FETCH, cx));

        let caption = div()
            .absolute()
            .left(px(PAGE_PAD * 2.))
            .bottom(px(PAGE_PAD * 2.))
            .max_w(px(640.))
            .child(match logo {
                Some(path) => img(path).h(px(SAVER_LOGO_HEIGHT)).into_any_element(),
                None => div()
                    .text_size(px(40.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(TEXT))
                    .line_clamp(2)
                    .child(item.name.clone())
                    .into_any_element(),
            });
        // A band along the bottom, not the whole screen: cheaper to draw.
        let shade = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(relative(1. / 3.))
            .bg(linear_gradient(
                0.,
                linear_color_stop(rgba(0x000000b0), 0.),
                linear_color_stop(rgba(0x00000000), 1.),
            ));

        div()
            .absolute()
            .inset_0()
            .bg(rgb(0x000000))
            .when_some(backdrop, |this, path| {
                this.child(
                    img(path)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
            })
            .child(shade)
            .child(caption)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_time_from_the_environment() {
        assert_eq!(parse_idle(None), Some(Duration::from_secs(300)));
        assert_eq!(parse_idle(Some("2")), Some(Duration::from_secs(120)));
        assert_eq!(parse_idle(Some("0.5")), Some(Duration::from_secs(30)));
        assert_eq!(parse_idle(Some("0")), None);
        assert_eq!(parse_idle(Some("off")), None);
        assert_eq!(parse_idle(Some("soon")), parse_idle(None));
    }
}
