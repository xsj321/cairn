//! A dense, virtualised data table — the surface an IDE lives in.
//!
//! Rows are uniform height and drawn through `uniform_list`, so a namespace with
//! five thousand pods scrolls at the same cost as one with five.
use crate::theme::px;

use std::sync::{Arc, Mutex};

use gpui_kit::{
    App, CursorStyle, Modifiers, MouseButton, Point, Rgba, SharedString,
    UniformListScrollHandle, Window, div, prelude::*, uniform_list,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Scrollbar, ScrollbarMode};

use crate::theme::{FONT_MONO, FONT_UI, HEADER_HEIGHT, ROW_HEIGHT, palette};
use crate::widget::controls::icon;

#[derive(Clone)]
pub struct TableColumn {
    pub title: SharedString,
    pub width: f32,
    pub numeric: bool,
    /// The flexible column absorbs the space the fixed ones leave, so a narrow
    /// window truncates names instead of pushing columns off the edge.
    pub flex: bool,
    /// When set, the column width is derived from its header and cell text
    /// instead of the declared default. A user-resized column clears this.
    pub auto_width: bool,
}

impl TableColumn {
    pub fn new(title: impl Into<SharedString>, width: f32) -> TableColumn {
        TableColumn {
            title: title.into(),
            width,
            numeric: false,
            flex: false,
            auto_width: true,
        }
    }

    /// Pin this column to its declared width (used once the user has resized it).
    pub fn fixed(mut self) -> TableColumn {
        self.auto_width = false;
        self
    }

    pub fn flexible(mut self) -> TableColumn {
        self.flex = true;
        self.auto_width = false;
        self
    }

    pub fn numeric(mut self) -> TableColumn {
        self.numeric = true;
        self
    }
}

#[derive(Clone)]
pub struct Cell {
    pub text: SharedString,
    pub color: Option<Rgba>,
    pub mono: bool,
    /// A semantic icon drawn before the text (used by status cells).
    pub icon: Option<IconName>,
    /// Render the value as a compact semantic badge instead of plain text.
    pub badge: bool,
}

impl Cell {
    pub fn new(text: impl Into<SharedString>) -> Cell {
        Cell {
            text: text.into(),
            color: None,
            mono: false,
            icon: None,
            badge: false,
        }
    }

    pub fn colored(text: impl Into<SharedString>, color: Rgba) -> Cell {
        Cell {
            text: text.into(),
            color: Some(color),
            mono: false,
            icon: None,
            badge: false,
        }
    }

    pub fn mono(mut self) -> Cell {
        self.mono = true;
        self
    }

    pub fn with_icon(mut self, icon: IconName) -> Cell {
        self.icon = Some(icon);
        self.badge = true;
        self
    }

    pub fn badge(mut self) -> Cell {
        self.badge = true;
        self
    }
}

#[derive(Clone)]
pub struct Row {
    pub id: SharedString,
    pub cells: Vec<Cell>,
    pub selected: bool,
}

impl Row {
    pub fn new(id: impl Into<SharedString>, cells: Vec<Cell>) -> Row {
        Row {
            id: id.into(),
            cells,
            selected: false,
        }
    }

    pub fn selected(mut self, selected: bool) -> Row {
        self.selected = selected;
        self
    }
}

pub type RowOpen = Arc<dyn Fn(usize, Modifiers, &mut Window, &mut App) + 'static>;
pub type RowContext = Arc<dyn Fn(usize, Point<gpui_kit::Pixels>, &mut Window, &mut App) + 'static>;

#[allow(clippy::too_many_arguments)]
pub fn data_table<OnRow, OnSort>(
    cx: &App,
    id: &'static str,
    columns: Arc<Vec<TableColumn>>,
    rows: Arc<Vec<Row>>,
    selected: Option<SharedString>,
    sort: Option<(usize, bool)>,
    scroll: UniformListScrollHandle,
    on_row: OnRow,
    on_sort: OnSort,
    on_resize: Option<Arc<dyn Fn(usize, f32, bool, &mut Window, &mut App) + 'static>>,
    on_open: Option<RowOpen>,
    on_context: Option<RowContext>,
) -> impl IntoElement
where
    OnRow: Fn(usize, MouseButton, usize, Modifiers, &mut Window, &mut App) + Clone + 'static,
    OnSort: Fn(usize, &mut Window, &mut App) + Clone + 'static,
{
    let fitted = fitted_columns(columns.as_ref(), rows.as_ref());
    let columns = Arc::new(fitted);
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(header(cx, id, columns.clone(), sort, on_sort, on_resize))
        .child(body(
            cx, id, columns, rows, selected, scroll, on_row, on_open, on_context,
        ))
}

/// Fit every auto-width column to its header and widest cell. Kept public so a
/// view can plan how many columns fit in the available width before rendering.
pub fn fitted_columns(columns: &[TableColumn], rows: &[Row]) -> Vec<TableColumn> {
    let mut fitted = columns.to_vec();
    for (index, column) in fitted.iter_mut().enumerate() {
        if !column.auto_width || column.flex {
            continue;
        }
        let mut width = text_width(column.title.as_ref(), 11.0);
        for row in rows.iter() {
            if let Some(cell) = row.cells.get(index) {
                let glyph = if cell.mono { 0.64 } else { 0.6 };
                let mut cell_width = text_width_with(cell.text.as_ref(), 12.0, glyph);
                if cell.icon.is_some() {
                    cell_width += 15.0;
                }
                if cell.badge {
                    cell_width += 10.0;
                }
                width = width.max(cell_width);
            }
        }
        // Cell padding plus the sort indicator's footprint.
        column.width = (width + 40.0).clamp(56.0, 420.0);
    }
    fitted
}

/// Approximate rendered text width without a text system pass. Latin glyphs are
/// near half an em; CJK and other wide glyphs are near a full em.
fn text_width(text: &str, size: f32) -> f32 {
    text_width_with(text, size, 0.6)
}

fn text_width_with(text: &str, size: f32, narrow: f32) -> f32 {
    let mut width = 0.0;
    for ch in text.chars() {
        let em = ch as u32;
        let wide = matches!(em, 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6);
        width += if wide { size } else { size * narrow };
    }
    width
}

#[derive(Clone)]
struct HeaderResize {
    table: &'static str,
    index: usize,
    start_width: f32,
    /// Pointer x at the first drag-move. Column widths are recomputed from
    /// this origin, so a re-render mid-drag cannot accumulate deltas.
    origin: Arc<Mutex<Option<f32>>>,
    last: Arc<Mutex<f32>>,
    moved: Arc<Mutex<bool>>,
}

struct ResizeGhost;

impl gpui_kit::Render for ResizeGhost {
    fn render(
        &mut self,
        _window: &mut Window,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> impl IntoElement {
        div().w(px(1.0)).h(px(1.0))
    }
}

type ResizeCallback = Arc<dyn Fn(usize, f32, bool, &mut Window, &mut App) + 'static>;

fn finish_resize(
    active: &Mutex<Option<HeaderResize>>,
    on_resize: &ResizeCallback,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(state) = active.lock().unwrap().take() else {
        return;
    };
    if *state.moved.lock().unwrap() {
        let width = *state.last.lock().unwrap();
        on_resize(state.index, width, true, window, cx);
    }
}

fn header<OnSort>(
    cx: &App,
    table: &'static str,
    columns: Arc<Vec<TableColumn>>,
    sort: Option<(usize, bool)>,
    on_sort: OnSort,
    on_resize: Option<Arc<dyn Fn(usize, f32, bool, &mut Window, &mut App) + 'static>>,
) -> impl IntoElement
where
    OnSort: Fn(usize, &mut Window, &mut App) + Clone + 'static,
{
    let p = palette(cx);
    // One active drag for the whole header. The handle only publishes its
    // payload here; the header's single `on_drag_move` listener is the only
    // place a width is computed, so a drag can never move another column.
    let active: Arc<Mutex<Option<HeaderResize>>> = Arc::new(Mutex::new(None));
    let move_active = active.clone();
    let end_active = active.clone();
    let on_resize_move = on_resize.clone();
    let on_resize_end = on_resize.clone();

    div()
        .flex()
        .flex_row()
        .items_center()
        .h(px(HEADER_HEIGHT))
        .flex_shrink_0()
        .bg(p.panel)
        .border_b_1()
        .border_color(p.border)
        .on_drag_move::<HeaderResize>(move |event, window, cx| {
            // The drag payload is the column that actually started this drag.
            // Do not read a closure captured by every handle: that was the
            // path by which one drag resized several columns at once.
            let state = event.drag(cx);
            // Drag moves are broadcast to every registered header listener;
            // ignore a drag that belongs to another table.
            if state.table != table {
                return;
            }
            let pointer = f32::from(event.event.position.x);
            let start = *state.origin.lock().unwrap().get_or_insert(pointer);
            let width = (state.start_width + pointer - start).clamp(48.0, 560.0);
            *state.last.lock().unwrap() = width;
            *state.moved.lock().unwrap() = true;
            if let Some(on_resize) = &on_resize_move {
                // Persist each move: GPUI drags do not reliably deliver the
                // release to a header ancestor, and a debounced write could be
                // lost when the window closes immediately after a drag.
                on_resize(state.index, width, true, window, cx);
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, window, cx| {
            let Some(state) = end_active.lock().unwrap().take() else {
                return;
            };
            if *state.moved.lock().unwrap() {
                let width = *state.last.lock().unwrap();
                if let Some(on_resize) = &on_resize_end {
                    on_resize(state.index, width, true, window, cx);
                }
            }
        })
        .children(columns.iter().enumerate().map(|(index, column)| {
            let on_sort = on_sort.clone();
            let active_sort = sort.map(|(i, _)| i == index).unwrap_or(false);
            let ascending = sort.map(|(_, a)| a).unwrap_or(true);
            let resize = on_resize.clone().map(|on_resize| {
                // This state object is a fresh, per-render handle; the drag
                // itself carries the persistent `HeaderResize` created when
                // the pointer was pressed. `on_drag_move` therefore reads
                // `event.drag(cx)` for origin/last/moved rather than these
                // render-scoped cells, which is what made the old resize
                // accumulate deltas and lag behind the pointer.
                let state = HeaderResize {
                    table,
                    index,
                    start_width: column.width,
                    origin: Arc::new(Mutex::new(None)),
                    last: Arc::new(Mutex::new(column.width)),
                    moved: Arc::new(Mutex::new(false)),
                };
                (state, on_resize)
            });
            div()
                .id(SharedString::from(format!("th-{index}")))
                .relative()
                .flex()
                .items_center()
                .gap_1()
                .when(column.flex, |el| el.flex_1().min_w(px(140.0)))
                .when(!column.flex, |el| el.w(px(column.width)).flex_shrink_0())
                .px_2()
                .h_full()
                .cursor_pointer()
                .text_size(px(11.0))
                .font_family(FONT_UI)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(if active_sort { p.text } else { p.text_muted })
                .hover(|style| style.bg(p.hover))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_sort(index, window, cx);
                })
                .child(column.title.clone())
                .when(active_sort, |el| {
                    el.child(
                        div()
                            .text_size(px(9.0))
                            .child(if ascending { "▲" } else { "▼" }),
                    )
                })
                .when_some(resize, |el, (state, on_resize)| {
                    let press_state = state.clone();
                    let press_active = active.clone();
                    let up_active = active.clone();
                    let up_resize = on_resize.clone();
                    let out_active = active.clone();
                    let out_resize = on_resize;
                    el.child(
                        div()
                            .id(SharedString::from(format!("th-resize-{index}")))
                            .absolute()
                            // An 8px grab target near the edge, drawn as a 1px
                            // line so resting separators do not read as bars.
                            .right(px(-4.0))
                            .top(px(0.0))
                            .w(px(8.0))
                            .h(px(HEADER_HEIGHT))
                            .bg(gpui_kit::rgba(0x00000000))
                            .hover(|style| style.bg(p.hover))
                            .cursor(CursorStyle::ResizeLeftRight)
                            .occlude()
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                // Pressing the divider must not sort the header
                                // whose edge it sits on.
                                cx.stop_propagation();
                                *press_active.lock().unwrap() = Some(press_state.clone());
                            })
                            .on_drag(state, |_, _, _, cx| cx.new(|_| ResizeGhost))
                            // Release can happen on the handle or anywhere else
                            // in the window; either path commits exactly once
                            // through the shared active payload.
                            .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                                finish_resize(&up_active, &up_resize, window, cx);
                            })
                            .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
                                finish_resize(&out_active, &out_resize, window, cx);
                            })
                            .child(
                                div()
                                    .absolute()
                                    .left(px(3.5))
                                    .top(px(0.0))
                                    .w(px(1.0))
                                    .h(px(HEADER_HEIGHT))
                                    .bg(p.border),
                            ),
                    )
                })
        }))
}

#[allow(clippy::too_many_arguments)]
fn body<OnRow>(
    cx: &App,
    id: &'static str,
    columns: Arc<Vec<TableColumn>>,
    rows: Arc<Vec<Row>>,
    selected: Option<SharedString>,
    scroll: UniformListScrollHandle,
    on_row: OnRow,
    on_open: Option<RowOpen>,
    on_context: Option<RowContext>,
) -> impl IntoElement
where
    OnRow: Fn(usize, MouseButton, usize, Modifiers, &mut Window, &mut App) + Clone + 'static,
{
    let count = rows.len();
    let palette_now = palette(cx);
    // The container owns the height; the list fills it. Without this the list
    // sizes to its content and pushes the status bar out of the window.
    div()
        .relative()
        .occlude()
        .flex()
        .flex_grow(1.0)
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(
    uniform_list(id, count, move |range, _window, cx| {
        let p = palette_now;
        let _ = cx;
        let mut items = Vec::with_capacity(range.len());
        for index in range {
            let row = &rows[index];
            let is_selected = row.selected
                || selected.as_ref().map(|s| s == &row.id).unwrap_or(false);
            let on_row = on_row.clone();
            let on_open = on_open.clone();
            let on_context = on_context.clone();
            let row_group = SharedString::from(format!("trow-{id}-{index}"));
            let mut row_el = div()
                .id(SharedString::from(format!("row-{id}-{index}")))
                .relative()
                .group(row_group.clone())
                .flex()
                .flex_row()
                .items_center()
                .h(px(ROW_HEIGHT))
                .w_full()
                .when(is_selected, |el| el.bg(p.accent_soft))
                .hover(|style| style.bg(p.hover))
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    on_row(
                        index,
                        MouseButton::Left,
                        event.click_count,
                        event.modifiers,
                        window,
                        cx,
                    );
                })
                .children(row.cells.iter().zip(columns.iter()).enumerate().map(
                    |(cell_index, (cell, column))| {
                        let text_color = cell.color.unwrap_or(p.text);
                        let on_open = on_open.clone();
                        let mut cell_el = div()
                            .flex()
                            .items_center()
                            .when(column.flex, |el| el.flex_1().min_w(px(140.0)))
                            .when(!column.flex, |el| el.w(px(column.width)).flex_shrink_0())
                            .px_2()
                            .when(column.numeric, |el| el.justify_end())
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12.0))
                            .font_family(if cell.mono { FONT_MONO } else { FONT_UI })
                            .text_color(text_color);
                        if cell_index == 0 {
                            if let Some(open) = on_open {
                                cell_el = cell_el
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                                        cx.stop_propagation();
                                        open(index, event.modifiers, window, cx);
                                    });
                            }
                        }
                        let content = div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .min_w_0()
                            .when(cell.badge, |el| {
                                el.px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(p.elevated)
                                    .border_1()
                                    .border_color(p.border)
                            })
                            .when_some(cell.icon, |el, icon_name| {
                                el.child(icon(icon_name, 11.0, text_color))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(cell.text.clone()),
                            );
                        cell_el.child(content)
                    },
                ));
            if let Some(context) = on_context.clone() {
                // Hover affordance: a compact `...` action button that opens
                // the same context menu as a right-click.
                let context_button = context.clone();
                row_el = row_el
                    .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                        cx.stop_propagation();
                        context(index, event.position, window, cx);
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("row-more-{id}-{index}")))
                            .absolute()
                            .right(px(4.0))
                            .top(px(2.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(22.0))
                            .h(px(18.0))
                            .rounded(px(4.0))
                            .bg(p.panel)
                            .border_1()
                            .border_color(p.border_soft)
                            .opacity(0.0)
                            .group_hover(row_group.clone(), |s| s.opacity(1.0))
                            .hover(|s| s.bg(p.active))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                                cx.stop_propagation();
                                context_button(index, event.position, window, cx);
                            })
                            .child(icon(IconName::Ellipsis, 11.0, p.text_muted)),
                    );
            }
            items.push(row_el);
        }
        items
    })
    .flex_grow(1.0)
    .size_full()
    .occlude()
    .track_scroll(&scroll),
        )
        .child(
            Scrollbar::vertical(&scroll)
                .mode(ScrollbarMode::Always)
                .viewport_from_layout(),
        )
}

/// The theme colour a status cell should use.
pub fn severity_color(cx: &App, level: u8) -> Rgba {
    palette(cx).severity(level)
}
