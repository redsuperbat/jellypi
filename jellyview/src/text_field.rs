//! A small single-line text field (GPUI ships no stock widgets).

use gpui::{
    App, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, SharedString,
    Window, div, prelude::*, px, rgb,
};

use crate::theme;

pub enum FieldEvent {
    Submit,
    FocusNext { backwards: bool },
    Changed,
}

pub struct TextField {
    focus_handle: FocusHandle,
    text: String,
    placeholder: SharedString,
    masked: bool,
}

impl EventEmitter<FieldEvent> for TextField {}

impl Focusable for TextField {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TextField {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            text: String::new(),
            placeholder: placeholder.into(),
            masked: false,
        }
    }

    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.text.clear();
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let mods = keystroke.modifiers;
        let command = mods.control || mods.platform;
        match keystroke.key.as_str() {
            "backspace" => {
                if command {
                    self.text.clear();
                } else {
                    self.text.pop();
                }
                cx.emit(FieldEvent::Changed);
            }
            "enter" => cx.emit(FieldEvent::Submit),
            "tab" => cx.emit(FieldEvent::FocusNext {
                backwards: mods.shift,
            }),
            "escape" => return,
            "v" if command => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.text.push_str(text.lines().next().unwrap_or_default());
                    cx.emit(FieldEvent::Changed);
                }
            }
            "c" if command && !self.masked => {
                cx.write_to_clipboard(ClipboardItem::new_string(self.text.clone()));
            }
            _ if command || mods.function => return,
            _ => match keystroke.key_char.as_deref() {
                Some(ch) if !ch.chars().any(char::is_control) => {
                    self.text.push_str(ch);
                    cx.emit(FieldEvent::Changed);
                }
                _ => return,
            },
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let shown: SharedString = if self.masked {
            "•".repeat(self.text.chars().count()).into()
        } else {
            self.text.clone().into()
        };
        let empty = self.text.is_empty();

        div()
            .id("text-field")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
            }))
            .w_full()
            .h(px(40.))
            .px_3()
            .flex()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(if focused {
                rgb(theme::ACCENT)
            } else {
                rgb(theme::BORDER)
            })
            .bg(rgb(theme::INPUT_BG))
            .cursor_text()
            .overflow_hidden()
            .when(!empty, |this| {
                this.child(div().text_color(rgb(theme::TEXT)).child(shown))
            })
            .when(focused, |this| {
                this.child(div().mx(px(1.)).w(px(2.)).h(px(20.)).bg(rgb(theme::ACCENT)))
            })
            .when(empty, |this| {
                this.child(
                    div()
                        .text_color(rgb(theme::TEXT_DIM))
                        .child(self.placeholder.clone()),
                )
            })
    }
}
