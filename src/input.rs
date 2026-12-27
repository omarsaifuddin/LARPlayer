//! Single-line text input. Adapted from GPUI's `examples/input.rs`
//! (Copyright Zed Industries, Inc., Apache-2.0), with password masking,
//! change/submit events, platform shortcuts and LARPlayer's colours.

use crate::ui::{ACCENT, Accent, DIM, GLASS};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, KeyBinding, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Rgba, ShapedLine,
    SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill, point,
    prelude::*, px, relative, rgb, rgba, size,
};
use std::ops::Range;
use unicode_segmentation::*;

actions!(text_input, [Backspace, Delete, Left, Right, SelectLeft, SelectRight, WordLeft, WordRight, SelectWordLeft, SelectWordRight, BackspaceWord, DeleteWord, SelectAll, Home, End, Paste, Cut, Copy, Submit, FocusNext, FocusPrev]);

const BULLET: char = '•';

/// The accent colour currently on screen, so the input matches the rest of the window.
fn accent(cx: &App) -> Rgba {
    cx.try_global::<Accent>().map_or_else(|| rgb(ACCENT), |accent| accent.0)
}

pub enum InputEvent {
    Changed,
    Submit,
}

pub fn bind_keys(cx: &mut App) {
    let [all, paste, copy, cut] =
        if cfg!(target_os = "macos") { ["cmd-a", "cmd-v", "cmd-c", "cmd-x"] } else { ["ctrl-a", "ctrl-v", "ctrl-c", "ctrl-x"] };
    let ctx = Some("TextInput");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, ctx),
        KeyBinding::new("delete", Delete, ctx),
        KeyBinding::new("left", Left, ctx),
        KeyBinding::new("right", Right, ctx),
        KeyBinding::new("shift-left", SelectLeft, ctx),
        KeyBinding::new("shift-right", SelectRight, ctx),
        KeyBinding::new("ctrl-left", WordLeft, ctx),
        KeyBinding::new("ctrl-right", WordRight, ctx),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, ctx),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, ctx),
        KeyBinding::new("ctrl-backspace", BackspaceWord, ctx),
        KeyBinding::new("ctrl-delete", DeleteWord, ctx),
        KeyBinding::new("home", Home, ctx),
        KeyBinding::new("end", End, ctx),
        KeyBinding::new("enter", Submit, ctx),
        KeyBinding::new(all, SelectAll, ctx),
        KeyBinding::new(paste, Paste, ctx),
        KeyBinding::new(copy, Copy, ctx),
        KeyBinding::new(cut, Cut, ctx),
        KeyBinding::new("tab", FocusNext, ctx),
        KeyBinding::new("shift-tab", FocusPrev, ctx),
    ]);
}

/// Ctrl+arrows stop at the start of each non-space Unicode word or symbol.
fn word_boundary(text: &str, cursor: usize, forward: bool) -> usize {
    let mut starts = text.split_word_bound_indices()
        .filter(|(_, part)| !part.trim().is_empty())
        .map(|(index, _)| index);
    if forward {
        starts.find(|&index| index > cursor).unwrap_or(text.len())
    } else {
        starts.rfind(|&index| index < cursor).unwrap_or(0)
    }
}

/// The Unicode word (or run) enclosing `cursor`, for double-click selection.
fn word_range_at(text: &str, cursor: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let at = cursor.min(text.len());
    let mut last = 0..0;
    for (start, part) in text.split_word_bound_indices() {
        let end = start + part.len();
        if at >= start && at < end {
            return start..end;
        }
        last = start..end;
    }
    last
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    /// Show bullets instead of the text, and refuse copy/cut.
    masked: bool,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    // Horizontal distance between the shaped line's origin and the visible field.
    scroll_x: Pixels,
    is_selecting: bool,
}

impl EventEmitter<InputEvent> for TextInput {}

impl TextInput {
    pub fn new(placeholder: &str, masked: bool, cx: &mut Context<Self>) -> Self {
        Self {
            // Inputs are the window's tab stops, in the order they're drawn.
            focus_handle: cx.focus_handle().tab_stop(true),
            content: SharedString::default(),
            placeholder: placeholder.to_string().into(),
            masked,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            scroll_x: px(0.),
            is_selecting: false,
        }
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.content = text.to_string().into();
        self.selected_range = self.content.len()..self.content.len();
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn display_text(&self) -> SharedString {
        if self.masked {
            BULLET.to_string().repeat(self.content.chars().count()).into()
        } else {
            self.content.clone()
        }
    }

    fn display_offset(&self, offset: usize) -> usize {
        to_display(&self.content, self.masked, offset)
    }

    fn content_offset(&self, offset: usize) -> usize {
        from_display(&self.content, self.masked, offset)
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx)
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx)
        }
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx)
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Submit);
    }

    fn delete_word(&mut self, boundary: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            if self.cursor_offset() == boundary {
                return;
            }
            self.select_to(boundary, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                return;
            }
            self.select_to(prev, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                return;
            }
            self.select_to(next, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.index_for_mouse_position(event.position);
        if event.click_count >= 3 || (event.click_count == 2 && self.masked) {
            self.is_selecting = false;
            self.selection_reversed = false;
            self.selected_range = 0..self.content.len();
            cx.notify();
        } else if event.click_count == 2 {
            self.is_selecting = false;
            self.selection_reversed = false;
            self.selected_range = word_range_at(&self.content, index);
            cx.notify();
        } else {
            self.is_selecting = true;
            if event.modifiers.shift {
                self.select_to(index, window, cx);
            } else {
                self.move_to(index, window, cx)
            }
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text.replace('\n', " "), window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.masked && !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.content[self.selected_range.clone()].to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.masked && !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.content[self.selected_range.clone()].to_string()));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed { self.selected_range.start } else { self.selected_range.end }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref()) else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        self.content_offset(line.closest_index_for_x(position.x - bounds.left() + self.scroll_x))
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content.grapheme_indices(true).rev().find_map(|(idx, _)| (idx < offset).then_some(idx)).unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selected_range), reversed: self.selection_reversed })
    }

    fn set_selected_text_range(&mut self, range_utf16: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        self.content = (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..]).into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.selection_reversed = false;
        self.marked_range.take();
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        self.content = (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..]).into();
        self.marked_range = (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
        let insertion_start_utf16 = self.offset_to_utf16(range.start);
        let inserted_length_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|selected| {
                self.range_from_utf16(
                    &(insertion_start_utf16 + selected.start.min(inserted_length_utf16)
                        ..insertion_start_utf16 + selected.end.min(inserted_length_utf16)),
                )
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        if last_layout.text != self.display_text() {
            return None;
        }
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(bounds.left() - self.scroll_x + last_layout.x_for_index(self.display_offset(range.start)), bounds.top()),
            point(bounds.left() - self.scroll_x + last_layout.x_for_index(self.display_offset(range.end)), bounds.bottom()),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx).into_iter().collect()
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;
        if last_layout.text != self.display_text() {
            return None;
        }
        let utf8_index = self.content_offset(last_layout.closest_index_for_x(line_point.x + self.scroll_x));
        Some(self.offset_to_utf16(utf8_index))
    }
}

/// Byte offset in `content` to byte offset in what's drawn (bullets when masked).
fn to_display(content: &str, masked: bool, offset: usize) -> usize {
    if masked { content[..offset].chars().count() * BULLET.len_utf8() } else { offset }
}

fn from_display(content: &str, masked: bool, offset: usize) -> usize {
    if !masked {
        return offset;
    }
    let nth = offset / BULLET.len_utf8();
    content.char_indices().nth(nth).map_or(content.len(), |(i, _)| i)
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    scroll_x: Pixels,
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let selected_range = input.display_offset(input.selected_range.start)..input.display_offset(input.selected_range.end);
        let cursor = input.display_offset(input.cursor_offset());
        let style = window.text_style();
        let (display_text, text_color) = if input.content.is_empty() {
            (input.placeholder.clone(), rgb(DIM).into())
        } else {
            (input.display_text(), style.color)
        };
        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match input.marked_range.as_ref() {
            Some(marked) if !input.masked => vec![
                TextRun { len: marked.start, ..run.clone() },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle { color: Some(run.color), thickness: px(1.0), wavy: false }),
                    ..run.clone()
                },
                TextRun { len: display_text.len() - marked.end, ..run },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect(),
            _ => vec![run],
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window.text_system().shape_line(display_text, font_size, &runs, None);
        let cursor_pos = line.x_for_index(cursor);
        let visible = (bounds.size.width - px(2.)).max(px(0.));
        let scroll_x = input.scroll_x.min(cursor_pos)
            .min((line.width - visible).max(px(0.)))
            .max(cursor_pos - visible);
        let left = bounds.left() - scroll_x;
        let accent = accent(cx);
        let (selection, cursor) = if selected_range.is_empty() {
            let caret = Bounds::new(point(left + cursor_pos, bounds.top()), size(px(2.), bounds.bottom() - bounds.top()));
            (None, Some(fill(caret, accent)))
        } else {
            let area = Bounds::from_corners(
                point(left + line.x_for_index(selected_range.start), bounds.top()),
                point(left + line.x_for_index(selected_range.end), bounds.bottom()),
            );
            (Some(fill(area, Rgba { a: 0.35, ..accent })), None)
        };
        PrepaintState { line: Some(line), cursor, selection, scroll_x }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(&focus_handle, ElementInputHandler::new(bounds, self.input.clone()), cx);
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection)
        }
        let line = prepaint.line.take().unwrap();
        line.paint(point(bounds.left() - prepaint.scroll_x, bounds.top()), window.line_height(), gpui::TextAlign::Left, None, window, cx).unwrap();
        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }
        self.input.update(cx, |input, _| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_x = prepaint.scroll_x;
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let accent = accent(cx);
        div()
            .key_context("TextInput")
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(|this, _: &WordLeft, window, cx| {
                this.move_to(word_boundary(&this.content, this.cursor_offset(), false), window, cx)
            }))
            .on_action(cx.listener(|this, _: &WordRight, window, cx| {
                this.move_to(word_boundary(&this.content, this.cursor_offset(), true), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectWordLeft, window, cx| {
                this.select_to(word_boundary(&this.content, this.cursor_offset(), false), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectWordRight, window, cx| {
                this.select_to(word_boundary(&this.content, this.cursor_offset(), true), window, cx)
            }))
            .on_action(cx.listener(|this, _: &BackspaceWord, window, cx| {
                this.delete_word(word_boundary(&this.content, this.cursor_offset(), false), window, cx)
            }))
            .on_action(cx.listener(|this, _: &DeleteWord, window, cx| {
                this.delete_word(word_boundary(&this.content, this.cursor_offset(), true), window, cx)
            }))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &FocusPrev, window, cx| window.focus_prev(cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .w_full()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgba(GLASS))
            .border_1()
            .border_color(if focused { accent } else { Rgba { a: 0.3, ..accent } })
            .overflow_hidden()
            .child(TextElement { input: cx.entity() })
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_navigation_preserves_unicode_and_skips_spaces() {
        let text = "one   caf\u{e9} \u{1f469}\u{200d}\u{1f3a4} end";
        let stops = [0, 6, 12, text.find("end").unwrap(), text.len()];
        for pair in stops.windows(2) {
            assert_eq!(word_boundary(text, pair[0], true), pair[1]);
            assert_eq!(word_boundary(text, pair[1], false), pair[0]);
        }
        assert_eq!(word_boundary(text, 8, false), 6);
        assert_eq!(word_boundary(text, 8, true), 12);
        assert_eq!(word_boundary(text, 0, false), 0);
        assert_eq!(word_boundary(text, text.len(), true), text.len());
    }

    #[test]
    fn masked_offsets_round_trip_through_bullets() {
        let content = "pä$😀s"; // 1-, 2-, 1-, 4- and 1-byte characters
        let boundaries = content.char_indices().map(|(i, _)| i).chain([content.len()]);
        for (nth, byte) in boundaries.enumerate() {
            let shown = to_display(content, true, byte);
            assert_eq!(shown, nth * BULLET.len_utf8());
            assert_eq!(from_display(content, true, shown), byte);
            assert_eq!(to_display(content, false, byte), byte);
        }
    }
}

#[cfg(all(test, feature = "ui-tests"))]
#[test]
fn ui_text_word_shortcuts() {
    let mut app = gpui::TestAppContext::single();
    app.update(bind_keys);
    let (input, cx) = app.add_window_view(|window, cx| {
        let mut input = TextInput::new("", false, cx);
        input.set_text("one two three", cx);
        window.focus(&input.focus_handle, cx);
        input
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_keystrokes("ctrl-left ctrl-backspace");
    cx.update(|_, cx| assert_eq!(input.read(cx).text(), "one three"));
    cx.simulate_keystrokes("ctrl-right ctrl-shift-left ctrl-delete");
    cx.update(|_, cx| assert_eq!(input.read(cx).text(), "one "));
}

#[cfg(all(test, feature = "ui-tests"))]
#[test]
fn long_input_keeps_caret_and_hit_testing_aligned() {
    for masked in [false, true] {
        let mut app = gpui::TestAppContext::single();
        app.update(bind_keys);
        let (input, cx) = app.add_window_view(|window, cx| {
            let mut input = TextInput::new("", masked, cx);
            input.set_text(&"long folder / ".repeat(200), cx);
            window.focus(&input.focus_handle, cx);
            input
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            input.update(cx, |field, cx| {
                let bounds = field.last_bounds.unwrap();
                assert!(field.scroll_x > px(0.));
                let end = field.content.encode_utf16().count();
                let caret = field.bounds_for_range(end..end, bounds, window, cx).unwrap();
                assert!(caret.left() <= bounds.right() && caret.left() > bounds.left());
                assert_eq!(field.index_for_mouse_position(caret.center()), field.content.len());
                assert_eq!(field.character_index_for_point(caret.center(), window, cx), Some(end));
                field.move_to(0, window, cx);
            });
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(input.read(cx).scroll_x, px(0.));
        });
    }
}

#[cfg(test)]
#[test]
fn double_click_word_range_selects_enclosing_word() {
    let text = "one two three";
    assert_eq!(&text[word_range_at(text, 0)], "one");
    assert_eq!(&text[word_range_at(text, 5)], "two");
    assert_eq!(&text[word_range_at(text, text.len())], "three");
    assert_eq!(word_range_at("", 0), 0..0);
}
