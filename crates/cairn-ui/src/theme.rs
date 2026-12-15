//! Cairn's design language: a dense, dark, information-first palette.
//!
//! Kubernetes UIs are read for long stretches — tables of forty columns, logs,
//! YAML — so the theme optimises for legibility at small sizes and for status
//! colour that is unambiguous at a glance, not for decoration.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui_kit::{App, Global, Pixels, Rgba, rgb};

/// Application-level UI scale in thousandths, independent of the display's
/// device-pixel ratio. Layout code calls [`px`] so one multiplier resizes the
/// whole workbench; the OS DPI scale is applied on top by GPUI itself.
static UI_SCALE: AtomicU32 = AtomicU32::new(1000);

/// Replace every metric in the UI with a scaled metric.
pub fn set_ui_scale(scale: f32) {
    let scale = scale.clamp(0.75, 2.0);
    UI_SCALE.store((scale * 1000.0).round() as u32, Ordering::Relaxed);
}

/// The active UI multiplier.
pub fn ui_scale() -> f32 {
    UI_SCALE.load(Ordering::Relaxed) as f32 / 1000.0
}

/// Automatic scale for a logical viewport height. DPI scaling already makes a
/// 4K display at 200% look like 1080p, so only the remaining logical size is
/// considered here: 1080p stays at 1.0, 1440p grows to 1.33, 4K at 100% to 2.0.
pub fn auto_scale_for_height(logical_height: f32) -> f32 {
    if logical_height <= 0.0 {
        1.0
    } else {
        (logical_height / 1080.0).clamp(1.0, 2.0)
    }
}

/// Scaled logical pixels. Every view uses this instead of `gpui::px`.
pub fn px(value: f32) -> Pixels {
    gpui_kit::px(value * ui_scale())
}

/// The application icon shared with the desktop shortcut and the taskbar.
pub fn brand_image() -> gpui_kit::Image {
    gpui_kit::Image::from_bytes(
        gpui_kit::ImageFormat::Png,
        include_bytes!("../../../installer/cairn-256.png").to_vec(),
    )
}

/// A complete palette. `Copy` so callers can take it out of the global without
/// holding a borrow on `App`.
#[derive(Clone, Copy)]
pub struct Palette {
    /// Window background, the deepest surface.
    pub bg: Rgba,
    /// Panels and rails.
    pub panel: Rgba,
    /// Cards, popovers, selected rows.
    pub elevated: Rgba,
    /// Hover surface.
    pub hover: Rgba,
    /// Pressed / active surface.
    pub active: Rgba,
    pub border: Rgba,
    pub border_soft: Rgba,
    pub text: Rgba,
    pub text_muted: Rgba,
    pub text_faint: Rgba,
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub accent_soft: Rgba,
    pub success: Rgba,
    pub warning: Rgba,
    pub danger: Rgba,
    pub info: Rgba,
    pub purple: Rgba,
    pub cyan: Rgba,
    pub orange: Rgba,
    /// Row stripe for alternating tables.
    pub stripe: Rgba,
    pub shadow: Rgba,
}

impl Palette {
    pub fn dark() -> Palette {
        Palette {
            bg: rgb(0x0b0e13),
            panel: rgb(0x0e131a),
            elevated: rgb(0x141b24),
            hover: rgb(0x1a222d),
            active: rgb(0x202a37),
            border: rgb(0x1e2733),
            border_soft: rgb(0x161d26),
            text: rgb(0xe6edf3),
            text_muted: rgb(0x93a1b1),
            text_faint: rgb(0x5d6b7c),
            accent: rgb(0x4c8dff),
            accent_hover: rgb(0x6ba1ff),
            accent_soft: rgb(0x16273f),
            success: rgb(0x3fb950),
            warning: rgb(0xd6a329),
            danger: rgb(0xf85149),
            info: rgb(0x58a6ff),
            purple: rgb(0xa371f7),
            cyan: rgb(0x39c5cf),
            orange: rgb(0xdb8b3a),
            stripe: rgb(0x10161e),
            shadow: rgba_black(0.45),
        }
    }

    pub fn light() -> Palette {
        Palette {
            bg: rgb(0xffffff),
            panel: rgb(0xf6f8fa),
            elevated: rgb(0xffffff),
            hover: rgb(0xeff2f6),
            active: rgb(0xe4e9ef),
            border: rgb(0xd8dee6),
            border_soft: rgb(0xe8edf2),
            text: rgb(0x18202a),
            text_muted: rgb(0x5b6675),
            text_faint: rgb(0x8b98a9),
            accent: rgb(0x1f6feb),
            accent_hover: rgb(0x3b82f6),
            accent_soft: rgb(0xe6efff),
            success: rgb(0x1a7f37),
            warning: rgb(0x9a6700),
            danger: rgb(0xcf222e),
            info: rgb(0x0969da),
            purple: rgb(0x8250df),
            cyan: rgb(0x0f7b8a),
            orange: rgb(0xb35900),
            stripe: rgb(0xfafbfc),
            shadow: rgba_black(0.12),
        }
    }

    /// The colour that encodes a health severity: 0 ok, 1 warning, 2 error.
    pub fn severity(&self, level: u8) -> Rgba {
        match level {
            0 => self.success,
            1 => self.warning,
            _ => self.danger,
        }
    }
}

const fn rgba_black(alpha: f32) -> Rgba {
    // Rgba::new is not const; this helper keeps the palette declarative.
    let a = (alpha * 255.0) as u32;
    Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: (a as f32) / 255.0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Dark,
    Light,
}

pub struct Theme {
    pub mode: Mode,
    pub color: Palette,
}

impl Global for Theme {}

impl Theme {
    pub fn dark() -> Theme {
        Theme {
            mode: Mode::Dark,
            color: Palette::dark(),
        }
    }

    pub fn light() -> Theme {
        Theme {
            mode: Mode::Light,
            color: Palette::light(),
        }
    }

    pub fn toggle(&mut self) {
        *self = match self.mode {
            Mode::Dark => Theme::light(),
            Mode::Light => Theme::dark(),
        };
    }
}

pub fn init(cx: &mut App) {
    cx.set_global(Theme::dark());
    sync_component_theme(cx, Mode::Dark);
}

/// Switch Cairn's mode and every component that keeps its own copy of it.
pub fn toggle(cx: &mut App) {
    let next = match cx.global::<Theme>().mode {
        Mode::Dark => Theme::light(),
        Mode::Light => Theme::dark(),
    };
    let mode = next.mode;
    cx.set_global(next);
    sync_component_theme(cx, mode);
}

/// Project Cairn's mode onto `gpui-component`'s theme.
///
/// The textarea used by the YAML editor and the Create pane is a component
/// library widget, and that library keeps a *separate* theme global which
/// `gpui_kit::init` sets to **light**. Cairn's own palette is dark and
/// independent, so without this the editor draws near-black text on a
/// near-black panel: readable nowhere, obvious nowhere else, because every other
/// widget in the window is Cairn's own.
fn sync_component_theme(cx: &mut App, mode: Mode) {
    let mode = match mode {
        Mode::Dark => gpui_kit::component::ThemeMode::Dark,
        Mode::Light => gpui_kit::component::ThemeMode::Light,
    };
    gpui_kit::component::Theme::change(mode, None, cx);
}

pub fn theme(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

/// The palette, copied out for use inside a render pass.
pub fn palette(cx: &App) -> Palette {
    cx.global::<Theme>().color
}

pub fn is_dark(cx: &App) -> bool {
    cx.global::<Theme>().mode == Mode::Dark
}

// ---- metrics ---------------------------------------------------------------

pub const SIDEBAR_WIDTH: f32 = 248.0;
pub const RAIL_WIDTH: f32 = 52.0;
pub const TOPBAR_HEIGHT: f32 = 46.0;
pub const TABBAR_HEIGHT: f32 = 38.0;
pub const STATUSBAR_HEIGHT: f32 = 26.0;
pub const ROW_HEIGHT: f32 = 30.0;
pub const HEADER_HEIGHT: f32 = 32.0;
pub const RADIUS: f32 = 6.0;

pub const FONT_UI: &str = "Segoe UI";
pub const FONT_MONO: &str = "Cascadia Mono";

pub fn mono() -> gpui_kit::Pixels {
    px(12.0)
}

pub fn body() -> gpui_kit::Pixels {
    px(13.0)
}

/// Category colours for resource kinds and catalog cards.
pub fn kind_color(cx: &App, category: &str) -> Rgba {
    let p = palette(cx);
    match category {
        "Workloads" => p.accent,
        "Configuration" => p.orange,
        "Network" => p.cyan,
        "Storage" => p.purple,
        "Access Control" => p.warning,
        "Cluster" => p.success,
        _ => p.text_muted,
    }
}
