//! Carries out what Jellyfin's apps ask of this player (see `crate::cast`):
//! play items, queue them, control playback, show a message or an item.

use anyhow::anyhow;
use futures::StreamExt as _;
use gpui::{Context, Window};

use super::JellyView;
use crate::cast::{self, Command, PlayMode, Volume};
use crate::jellyfin::{Item, TICKS_PER_SECOND};
use crate::net;
use crate::player::{self, Start};

impl JellyView {
    /// Starts taking commands for the signed-in session.
    pub(super) fn listen_for_cast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let mut commands = cast::spawn(client);
        self.cast_listener = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(command) = commands.next().await {
                let alive = this
                    .update_in(cx, |this, window, cx| this.on_cast(command, window, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    fn on_cast(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Play {
                ids,
                mode,
                start_index,
                position_ticks,
                audio_index,
                subtitle_index,
            } => {
                let start = Start {
                    from_start: false,
                    position_ticks,
                    audio_index,
                    subtitle_index,
                };
                self.cast_play(ids, mode, start_index, start, window, cx);
            }
            Command::Stop => {
                self.pending_play = None;
                self.clear_queue();
                self.stop_playback(cx);
            }
            Command::Pause => self.control(&["set", "pause", "yes"]),
            Command::Unpause => self.control(&["set", "pause", "no"]),
            Command::PlayPause => self.control(&["cycle", "pause"]),
            Command::Seek(ticks) => {
                let seconds = format!("{:.1}", ticks as f64 / TICKS_PER_SECOND as f64);
                self.control(&["seek", &seconds, "absolute"]);
            }
            Command::Rewind => self.control(&["seek", "-10"]),
            Command::FastForward => self.control(&["seek", "30"]),
            Command::PreviousTrack => self.control(&["seek", "0", "absolute"]),
            Command::NextTrack => self.skip_to_next(window, cx),
            Command::Key(key) => self.on_remote(key, window, cx),
            Command::Message(text) => self.show_toast(text, false, cx),
            Command::Volume(volume) => {
                let level;
                let command: &[&str] = match volume {
                    Volume::Set(value) => {
                        level = value.to_string();
                        &["set", "volume", &level]
                    }
                    Volume::Up => &["add", "volume", "5"],
                    Volume::Down => &["add", "volume", "-5"],
                    Volume::Mute => &["set", "mute", "yes"],
                    Volume::Unmute => &["set", "mute", "no"],
                    Volume::ToggleMute => &["cycle", "mute"],
                };
                self.send_to_player(command);
            }
            Command::AudioTrack(index) => self.set_track("Audio", "aid", index, cx),
            Command::SubtitleTrack(index) => self.set_track("Subtitle", "sid", index, cx),
            Command::Show(id) => self.show_item(id, window, cx),
        }
        cx.notify();
    }

    /// Plays or queues the items with `ids`, once they are fetched.
    fn cast_play(
        &mut self,
        ids: Vec<String>,
        mode: PlayMode,
        start_index: usize,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let first_id = ids.get(start_index).cloned();
        let rx = net::run(move || client.items(&ids));
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err(anyhow!("cancelled")));
            this.update_in(cx, |this, window, cx| {
                let items: Vec<Item> = match result {
                    Ok(items) => items.into_iter().filter(Item::is_playable).collect(),
                    Err(err) => {
                        return this.show_toast(format!("Could not play: {err:#}"), true, cx);
                    }
                };
                if items.is_empty() {
                    return this.show_toast("Nothing playable was sent".into(), true, cx);
                }
                let playing = this.now_playing.is_some();
                match mode {
                    PlayMode::Next if playing => {
                        let mut queue = items;
                        queue.append(&mut this.queue);
                        this.set_queue(queue);
                        this.announce_up_next(cx);
                    }
                    PlayMode::Last if playing => {
                        let mut queue = std::mem::take(&mut this.queue);
                        queue.extend(items);
                        this.set_queue(queue);
                        this.announce_up_next(cx);
                    }
                    _ => {
                        let at = first_id
                            .and_then(|id| items.iter().position(|item| item.id == id))
                            .unwrap_or(0);
                        let mut queue = items;
                        let item = queue.remove(at);
                        // Earlier items are skipped, like a playlist started midway.
                        queue.drain(..at);
                        this.start_playback(item, start, queue, window, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Plays the next queued item, or the next episode, now.
    fn skip_to_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.queue.is_empty() {
            let mut queue = std::mem::take(&mut self.queue);
            let item = queue.remove(0);
            return self.start_playback(item, Start::resume(), queue, window, cx);
        }
        let Some(playing) = self.now_playing.as_ref().map(|np| np.item.clone()) else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let rx = net::run(move || client.next_episode(&playing));
        let playing_id = self.now_playing.as_ref().map(|np| np.item.id.clone());
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(next))) = rx.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                // Only if the same item still plays.
                if this.now_playing.as_ref().map(|np| np.item.id.clone()) == playing_id {
                    this.start_playback(next, Start::resume(), Vec::new(), window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Sends a playback command to mpv and shows the controller, so the change
    /// is seen on the TV.
    fn control(&self, command: &[&str]) {
        self.send_to_player(command);
        if self.now_playing.is_some() && player::has_controller() {
            let _ = player::send_command(&["script-message", "reveal"]);
        }
    }

    fn send_to_player(&self, command: &[&str]) {
        if self.now_playing.is_none() {
            return;
        }
        if let Err(err) = player::send_command(command) {
            log::warn!("could not send {command:?} to mpv: {err}");
        }
    }

    /// Switches mpv to Jellyfin's stream `index` of `kind`, through `property`
    /// ("aid" or "sid").
    fn set_track(
        &self,
        kind: &'static str,
        property: &'static str,
        index: i32,
        cx: &mut Context<Self>,
    ) {
        let (Some(client), Some(np)) = (self.client.clone(), self.now_playing.as_ref()) else {
            return;
        };
        let id = np.item.id.clone();
        let rx = net::run(move || client.media_streams(&id));
        cx.spawn(async move |_, _| {
            let streams = match rx.await {
                Ok(Ok(streams)) => streams,
                Ok(Err(err)) => return log::warn!("could not list streams: {err:#}"),
                Err(_) => return,
            };
            match player::mpv_track_id(&streams, kind, index) {
                Some(track) => {
                    if let Err(err) = player::send_command(&["set", property, &track]) {
                        log::warn!("could not set {property}: {err}");
                    }
                }
                None => log::warn!("no mpv track for {kind} stream {index}"),
            }
        })
        .detach();
    }

    /// Opens an item's page, unless something plays.
    fn show_item(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let rx = net::run(move || client.item(&id));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(items)) = rx.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if let Some(item) = items.into_iter().next()
                    && this.now_playing.is_none()
                {
                    this.wake(cx);
                    this.open(item, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }
}
