//! A dense, virtualised data table — the surface an IDE lives in.
//!
//! Rows are uniform height and drawn through `uniform_list`, so a namespace with
//! five thousand pods scrolls at the same cost as one with five.

use std::sync::{Arc, Mutex};

use gpui_kit::{
    App, CursorStyle, MouseButton, Rgba, SharedString, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use gpui_kit::base::{Scrollbar, ScrollbarMode};

use crate::theme::{FONT_MONO, FONT_UI, HEADER_HEIGHT, ROW_HEIGHT, palette};

#[derive(Clone)]
pub struct TableColumn {
    pub title: SharedString,
    pub width: f32,
    pub numeric: bool,
    /// The flexible column absorbs the space the fixed ones leave, so a narrow
    /// window truncates names instead of pushing columns off the edge.
    pub flex: bool,
}

impl TableColumn {
    pub fn new(title: impl Into<SharedString>, width: f32) -> TableColumn {
        TableColumn {
            title: title.into(),
            width,
            numeric: false,
            flex: false,
        }
    }

    pub fn flexible(mut self) -> TableColumn {
        self.flex = true;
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
}

impl Cell {
    pub fn new(text: impl Into<SharedString>) -> Cell {
        Cell {
            text: text.into(),
            color: None,
            mono: false,
        }
    }

    pub fn colored(text: impl Into<SharedString>, color: Rgba) -> Cell {
        Cell {
            text: text.into(),
            color: Some(color),
            mono: false,
        }
    }

    pub fn mono(mut self) -> Cell {
        self.mono = true;
        self
    }
}

#[derive(Clone)]
pub struct Row {
    pub id: SharedString,
    pub cells: Vec<Cell>,
}

impl Row {
    pub fn new(id: impl Into<SharedString>, cells: Vec<Cell>) -> Row {
        Row {
            id: id.into(),
            cells,
        }
    }
}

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
) -> impl IntoElement
where
    OnRow: Fn(usize, &mut Window, &mut App) + Clone + 'static,
    OnSort: Fn(usize, &mut Window, &mut App) + Clone + 'static,
{
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(header(cx, columns.clone(), sort, on_sort, on_resize))
        .child(body(cx, id, columns, rows, selected, scroll, on_row))
}

#[derive(Clone)]
struct HeaderResize {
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
                let state = HeaderResize {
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
                            // One quarter of the old 10 px hit strip, so a
                            // narrow divider does not swallow the header text
                            // or the neighbouring sort target.
                            .right(px(-1.25))
                            .top(px(0.0))
                            .w(px(2.5))
                            .h(px(HEADER_HEIGHT))
                            .bg(p.border)
                            .cursor(CursorStyle::ResizeLeftRight)
                            .hover(|style| style.bg(p.accent))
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
                            }),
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
) -> impl IntoElement
where
    OnRow: Fn(usize, &mut Window, &mut App) + Clone + 'static,
{
    let count = rows.len();
    let palette_now = palette(cx);
    // The container owns the height; the list fills it. Without this the list
    // sizes to its content and pushes the status bar out of the window.
    div()
        .relative()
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
            let is_selected = selected.as_ref().map(|s| s == &row.id).unwrap_or(false);
            let on_row = on_row.clone();
            items.push(
                div()
                    .id(SharedString::from(format!("row-{index}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .when(is_selected, |el| el.bg(p.accent_soft))
                    .hover(|style| style.bg(p.hover))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        on_row(index, window, cx);
                    })
                    .children(row.cells.iter().zip(columns.iter()).map(|(cell, column)| {
                        div()
                            .flex()
                            .items_center()
                            .when(column.flex, |el| el.flex_1().min_w(px(140.0)))
                            .when(!column.flex, |el| el.w(px(column.width)).flex_shrink_0())
                            .px_2()
                            .when(column.numeric, |el| el.justify_end())
                            .overflow_hidden()
                            .text_size(px(12.0))
                            .font_family(if cell.mono { FONT_MONO } else { FONT_UI })
                            .text_color(cell.color.unwrap_or(p.text))
                            .child(cell.text.clone())
                    })),
            );
        }
        items
    })
    .flex_grow(1.0)
    .size_full()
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
