//! A single-line text field.
//!
//! Written rather than reused so that the filter boxes, the palette and the
//! YAML finder all share one behaviour: byte-safe editing, select-all, copy and
//! paste, submit and cancel callbacks.
use crate::theme::px;

use std::ops::Range;

use gpui_kit::{
    App, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    KeyDownEvent, MouseButton, Render, SharedString, UTF16Selection, Window, canvas, div,
    prelude::*, size,
};

use crate::theme::{FONT_UI, palette};

pub struct TextBox {
    text: String,
    /// Cursor position as a character index.
    cursor: usize,
    selected: bool,
    /// Byte range the IME is currently composing, if any.
    marked: Option<Range<usize>>,
    /// Last click position, used as the IME candidate window anchor.
    last_bounds: Option<Bounds<gpui_kit::Pixels>>,
    placeholder: SharedString,
    focus: FocusHandle,
    monospace: bool,
    secure: bool,
    /// Grow vertically and wrap long lines. Used by the AI composer; other
    /// fields stay one line so the dense toolbars do not reflow.
    multiline: bool,
    on_change: Option<Box<dyn Fn(&str, &mut Window, &mut App) + 'static>>,
    on_submit: Option<Box<dyn Fn(&str, &mut Window, &mut App) + 'static>>,
    on_cancel: Option<Box<dyn Fn(&mut Window, &mut App) + 'static>>,
    /// Optional list navigation: a search field that owns a result list needs
    /// the arrow keys, which a plain field would otherwise swallow.
    on_up: Option<Box<dyn Fn(&mut Window, &mut App) + 'static>>,
    on_down: Option<Box<dyn Fn(&mut Window, &mut App) + 'static>>,
}

impl TextBox {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        TextBox {
            text: String::new(),
            cursor: 0,
            selected: false,
            marked: None,
            last_bounds: None,
            placeholder: placeholder.into(),
            focus: cx.focus_handle(),
            monospace: false,
            secure: false,
            multiline: false,
            on_change: None,
            on_submit: None,
            on_cancel: None,
            on_up: None,
            on_down: None,
        }
    }

    pub fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    pub fn monospace(mut self, yes: bool) -> Self {
        self.monospace = yes;
        self
    }

    /// Mask the contents (API keys). Editing still uses the real characters;
    /// only the painted glyphs and clipboard copy are suppressed.
    pub fn secure(mut self, yes: bool) -> Self {
        self.secure = yes;
        self
    }

    pub fn on_change(
        mut self,
        f: impl Fn(&str, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Box::new(f));
        self
    }

    pub fn on_submit(mut self, f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_submit = Some(Box::new(f));
        self
    }

    pub fn on_cancel(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Box::new(f));
        self
    }

    pub fn on_up(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_up = Some(Box::new(f));
        self
    }

    pub fn on_down(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_down = Some(Box::new(f));
        self
    }

    /// Replace the change callback after construction, which is how a parent
    /// wires itself to a field it created first.
    pub fn set_on_change(&mut self, f: Box<dyn Fn(&str, &mut Window, &mut App) + 'static>) {
        self.on_change = Some(f);
    }

    pub fn set_on_submit(&mut self, f: Box<dyn Fn(&str, &mut Window, &mut App) + 'static>) {
        self.on_submit = Some(f);
    }

    pub fn set_on_cancel(&mut self, f: Box<dyn Fn(&mut Window, &mut App) + 'static>) {
        self.on_cancel = Some(f);
    }

    pub fn set_on_up(&mut self, f: Box<dyn Fn(&mut Window, &mut App) + 'static>) {
        self.on_up = Some(f);
    }

    pub fn set_on_down(&mut self, f: Box<dyn Fn(&mut Window, &mut App) + 'static>) {
        self.on_down = Some(f);
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.text = text.into();
        self.cursor = self.text.chars().count();
        self.selected = false;
        self.marked = None;
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.text.clear();
        self.cursor = 0;
        self.selected = false;
        self.marked = None;
        cx.notify();
    }

    pub fn focus(&self) -> &FocusHandle {
        &self.focus
    }

    fn byte_index(&self, char_index: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_index)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }

    fn emit_change(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &self.on_change {
            f(&self.text, window, cx);
        }
    }

    fn insert(&mut self, ch: char, window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        if self.selected {
            self.text.clear();
            self.cursor = 0;
            self.selected = false;
        }
        let at = self.byte_index(self.cursor);
        self.text.insert(at, ch);
        self.cursor += 1;
        self.emit_change(window, cx);
        cx.notify();
    }

    fn backspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        if self.selected {
            self.text.clear();
            self.cursor = 0;
            self.selected = false;
        } else if self.cursor > 0 {
            let at = self.byte_index(self.cursor - 1);
            self.text.remove(at);
            self.cursor -= 1;
        }
        self.emit_change(window, cx);
        cx.notify();
    }

    fn offset_to_utf16(&self, byte_offset: usize) -> usize {
        let mut utf16 = 0;
        let mut bytes = 0;
        for ch in self.text.chars() {
            if bytes >= byte_offset {
                break;
            }
            bytes += ch.len_utf8();
            utf16 += ch.len_utf16();
        }
        utf16
    }

    fn offset_from_utf16(&self, utf16_offset: usize) -> usize {
        let mut utf16 = 0;
        let mut bytes = 0;
        for ch in self.text.chars() {
            if utf16 >= utf16_offset {
                break;
            }
            utf16 += ch.len_utf16();
            bytes += ch.len_utf8();
        }
        bytes
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    /// Replace one UTF-16 range and leave the cursor after the insertion.
    fn replace_range(&mut self, range: Option<Range<usize>>, text: &str, mark: bool, window: &mut Window, cx: &mut Context<Self>) {
        let range = range
            .map(|range| self.range_from_utf16(&range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| {
                if self.selected {
                    0..self.text.len()
                } else {
                    let at = self.byte_index(self.cursor);
                    at..at
                }
            });
        let start = range.start.min(self.text.len());
        let end = range.end.min(self.text.len());
        self.text.replace_range(start..end, text);
        self.marked = if mark && !text.is_empty() {
            Some(start..start + text.len())
        } else {
            None
        };
        self.cursor = self.text[..start + text.len()].chars().count();
        self.selected = false;
        self.emit_change(window, cx);
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let len = self.text.chars().count();
        match event.keystroke.key.as_str() {
            "backspace" => self.backspace(window, cx),
            "delete" => {
                if self.selected {
                    self.text.clear();
                    self.cursor = 0;
                    self.selected = false;
                    self.emit_change(window, cx);
                } else if self.cursor < len {
                    let at = self.byte_index(self.cursor);
                    self.text.remove(at);
                    self.emit_change(window, cx);
                }
                cx.notify();
            }
            "left" => {
                self.cursor = self.cursor.saturating_sub(1);
                self.selected = false;
                cx.notify();
            }
            "right" => {
                self.cursor = (self.cursor + 1).min(len);
                self.selected = false;
                cx.notify();
            }
            "home" => {
                self.cursor = 0;
                cx.notify();
            }
            "end" => {
                self.cursor = len;
                cx.notify();
            }
            "enter" => {
                if self.multiline && modifiers.shift {
                    self.insert('\n', window, cx);
                    return;
                }
                if let Some(f) = &self.on_submit {
                    f(&self.text, window, cx);
                }
            }
            "up" => {
                if let Some(f) = &self.on_up {
                    f(window, cx);
                }
            }
            "down" => {
                if let Some(f) = &self.on_down {
                    f(window, cx);
                }
            }
            "escape" => {
                if let Some(f) = &self.on_cancel {
                    f(window, cx);
                }
            }
            "a" if modifiers.control || modifiers.platform => {
                self.selected = true;
                self.cursor = len;
                cx.notify();
            }
            "c" if modifiers.control || modifiers.platform => {
                if self.secure {
                    return;
                }
                let text = if self.selected {
                    self.text.clone()
                } else {
                    String::new()
                };
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "v" if modifiers.control || modifiers.platform => {
                if let Some(pasted) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    for ch in pasted.chars().filter(|c| !c.is_control()) {
                        let at = self.byte_index(self.cursor);
                        self.text.insert(at, ch);
                        self.cursor += 1;
                    }
                    self.selected = false;
                    self.emit_change(window, cx);
                    cx.notify();
                }
            }
            // Printable characters arrive through the platform input handler
            // (`replace_text_in_range`), which also carries IME composition.
            // Inserting `key_char` here as well duplicated every ASCII glyph.
            _ => {}
        }
    }
}

impl Render for TextBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let focused = self.focus.is_focused(window);
        let chars: Vec<char> = self.text.chars().collect();
        let before: String = chars[..self.cursor.min(chars.len())].iter().collect();
        let after: String = chars[self.cursor.min(chars.len())..].iter().collect();
        let (before, after) = if self.secure {
            (
                "•".repeat(before.chars().count()),
                "•".repeat(after.chars().count()),
            )
        } else {
            (before, after)
        };
        let font = if self.monospace {
            crate::theme::FONT_MONO
        } else {
            FONT_UI
        };
        let show_caret = focused && !self.selected;

        div()
            .flex()
            .items_start()
            .gap_1()
            .min_h(px(28.0))
            .when(!self.multiline, |el| el.h(px(28.0)))
            .when(self.multiline, |el| el.w_full().py(px(5.0)))
            .px_2()
            .rounded(px(6.0))
            .bg(p.elevated)
            .border_1()
            .border_color(if focused { p.accent } else { p.border })
            .text_size(px(12.0))
            .font_family(font)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.selected = false;
                    this.last_bounds = Some(Bounds::new(
                        event.position,
                        size(px(1.0), px(18.0)),
                    ));
                    cx.notify();
                }),
            )
            .child({
                // GPUI registers platform text input during the paint phase.
                // Binding it here (not in `render`) lets Tab focus, clicks and
                // re-renders keep WM_CHAR and IME composition working.
                let focus = self.focus.clone();
                let view = cx.entity();
                canvas(|_, _, _| {}, move |bounds, _, window, cx| {
                    if focus.is_focused(window) {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, view),
                            cx,
                        );
                    }
                })
                .absolute()
                .top_0()
                .left_0()
                .size_full()
            })
            // The hint is for an empty field that is not being edited. Once
            // the field has focus it is just text in the way of the caret.
            .when(self.text.is_empty() && !focused, |el| {
                el.child(
                    div()
                        .text_color(p.text_faint)
                        .child(self.placeholder.clone()),
                )
            })
            .when(!self.text.is_empty(), |el| {
                el.child(
                    div()
                        .when(self.multiline, |el| el.flex_1().min_w_0())
                        .child(before),
                )
            })
            .when(show_caret, |el| {
                el.child(div().w(px(1.5)).h(px(14.0)).mt(px(2.0)).bg(p.accent))
            })
            .when(!after.is_empty(), |el| {
                el.child(
                    div()
                        .when(self.multiline, |el| el.flex_1().min_w_0())
                        .child(after),
                )
            })
            .when(self.selected && !self.text.is_empty(), |el| {
                el.child(
                    div()
                        .text_color(p.text_muted)
                        .text_size(px(10.0))
                        .child("selected"),
                )
            })
    }
}

impl EntityInputHandler for TextBox {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        adjusted_range.replace(self.range_to_utf16(&range));
        Some(self.text[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = if self.selected {
            0..self.text.len()
        } else {
            let at = self.byte_index(self.cursor);
            at..at
        };
        Some(UTF16Selection {
            range: self.range_to_utf16(&range),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_range(range, text, false, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_range(range, new_text, true, window, cx);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _element_bounds: Bounds<gpui_kit::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<gpui_kit::Pixels>> {
        self.last_bounds
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui_kit::Point<gpui_kit::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.offset_to_utf16(self.byte_index(self.cursor)))
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.range_from_utf16(&range_utf16);
        self.cursor = self.text[..range.end.min(self.text.len())].chars().count();
        self.selected = false;
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.text.encode_utf16().count())
    }
}
