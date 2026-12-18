//! Extensions: the discovered third-party components and their lifecycle.
//!
//! This view is deliberately ordinary: it reads the same `Runtime::inspect()`
//! the Composition inspector reads. Extensions are not a separate subsystem —
//! disabling one here only flips an `Entry::disabled` flag, and the loader does
//! the rest.
use cairn_ui::theme::px;

use cairn_core::Context as CoreContext;
use cairn_ext::{ExtensionManifest, ModuleKind};
use cairn_ui::theme::{FONT_MONO, Palette, palette};
use cairn_ui::widget::{badge, dot, icon};
use gpui_kit::assets::IconName;
use gpui_kit::{
    AnyElement, MouseButton, Render, SharedString, WeakEntity, Window, div, prelude::*, };

use crate::app::{Cairn, panel_icon};

/// How this component reaches the process: a host-compiled factory, a native
/// library, or a WASM module.
///
/// Native code carries the host's own trust level, so the badge says `native`
/// rather than implying isolation that does not exist.
fn loader_badge(manifest: &ExtensionManifest, p: &Palette) -> AnyElement {
    let (text, color) = match manifest.module_kind() {
        ModuleKind::InProcess => ("in-process".to_string(), p.text_faint),
        ModuleKind::Native => (format!("native · {}", manifest.module), p.warning),
        // The extra word matters: this is the only loader with a boundary, and
        // the panel should not make the reader infer that from the file suffix.
        ModuleKind::Wasm => (format!("wasm · sandboxed · {}", manifest.module), p.info),
    };
    badge(text, color, Some(p.elevated)).into_any_element()
}

pub struct ExtensionsView {
    workbench: WeakEntity<Cairn>,
}

impl ExtensionsView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        _core: CoreContext,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> ExtensionsView {
        ExtensionsView { workbench }
    }
}

impl Render for ExtensionsView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(wb) = self.workbench.upgrade() else {
            return div().into_any_element();
        };
        let state = wb.read(cx);
        let workspace = &state.workspace;
        let fibers = workspace.runtime.inspect();
        let report = &workspace.extensions.report;
        let pinned = crate::prefs::pinned_panels();

        let rows: Vec<AnyElement> = workspace
            .extensions
            .specs
            .iter()
            .map(|spec| {
                let manifest = &spec.manifest;
                // `FiberInfo.label` is `component#id`; the loader sets the
                // *context* label to the entry path, not the fiber's. Match on
                // the component name, which the bridge derives from the
                // manifest (`ext:<name>`).
                let component_name = format!("ext:{}", manifest.name);
                let status = fibers
                    .iter()
                    .find(|fiber| fiber.component == component_name)
                    .map(|fiber| fiber.state.label())
                    .unwrap_or("not loaded");
                let color = match status {
                    "active" => p.success,
                    "failed" => p.danger,
                    "pending" | "not loaded" => p.text_faint,
                    _ => p.warning,
                };
                let weak = self.workbench.clone();
                let name = manifest.name.clone();
                let enabled = spec.enabled;

                let toggle = div()
                    .id(SharedString::from(format!("ext-toggle-{}", manifest.name)))
                    .flex()
                    .items_center()
                    .h(px(26.0))
                    .px(px(9.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.elevated)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            let next = !this.workspace.extensions.is_enabled(&name);
                            this.workspace.set_extension_enabled(&name, next);
                            this.toast(
                                format!(
                                    "{} {}",
                                    name,
                                    if next { "enabled" } else { "disabled" }
                                ),
                                1,
                                cx,
                            );
                        });
                    })
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.text_muted)
                            .child(if enabled { "Disable" } else { "Enable" }),
                    );

                let mut keys: Vec<AnyElement> = Vec::new();
                for key in &manifest.injects {
                    keys.push(
                        div()
                            .child(badge(
                                format!("in  {}", key.key),
                                p.info,
                                Some(p.elevated),
                            ))
                            .into_any_element(),
                    );
                }
                for key in &manifest.provides {
                    keys.push(
                        div()
                            .child(badge(
                                format!("out {}", key.key),
                                p.success,
                                Some(p.elevated),
                            ))
                            .into_any_element(),
                    );
                }

                let panel_actions: Vec<AnyElement> = manifest
                    .panels
                    .iter()
                    .map(|panel| {
                        let key = format!("{}/{}", manifest.name, panel.id);
                        let is_pinned = pinned.contains(&key);
                        let weak_pin = self.workbench.clone();
                        let weak_self = cx.entity().downgrade();
                        let pin_key = key.clone();
                        let panel_title = panel.title.clone();
                        div()
                            .id(SharedString::from(format!("panel-pin-{key}")))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .h(px(24.0))
                            .px(px(8.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(p.border)
                            .cursor_pointer()
                            .hover(|style| style.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let next = !is_pinned;
                                let _ = weak_pin.update(cx, |this, cx| {
                                    this.set_panel_pinned(&pin_key, next, cx);
                                    this.toast(
                                        format!(
                                            "{} {}",
                                            panel_title,
                                            if next { "pinned to hotbar" } else { "removed from hotbar" }
                                        ),
                                        1,
                                        cx,
                                    );
                                });
                                let _ = weak_self.update(cx, |_, cx| cx.notify());
                            })
                            .child(icon(panel_icon(&panel.icon), 11.0, p.cyan))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(p.text_muted)
                                    .child(panel.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(if is_pinned { p.success } else { p.text_faint })
                                    .child(if is_pinned { "on hotbar" } else { "pin" }),
                            )
                            .into_any_element()
                    })
                    .collect();

                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .px(px(16.0))
                    .py(px(11.0))
                    .border_b_1()
                    .border_color(p.border_soft)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(dot(color, 7.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_family(FONT_MONO)
                                    .child(manifest.name.clone()),
                            )
                            .child(badge(
                                format!("v{}", manifest.version),
                                p.text_muted,
                                None,
                            ))
                            .child(loader_badge(manifest, &p))
                            .when(spec.trust.is_some(), |el| {
                                let label = spec.trust.clone().unwrap_or_default();
                                // Colour is about the strength of the claim:
                                // a pin or a signature is evidence, an
                                // unsigned exception is a decision the user
                                // made and should keep seeing.
                                let tone = if label.starts_with("unsigned") {
                                    p.warning
                                } else {
                                    p.success
                                };
                                el.child(badge(label, tone, None))
                            })
                            .child(badge(status, color, None))
                            .child(div().flex_1())
                            .child(toggle),
                    )
                    .when(!manifest.description.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(manifest.description.clone()),
                        )
                    })
                    .child(div().flex().gap(px(5.0)).children(keys))
                    .when(!panel_actions.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .flex_wrap()
                                .children(panel_actions),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        let directory = report
            .directory
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "built-in examples (no extensions/ directory)".into());

        let header = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(p.border)
            .child(icon(IconName::Blocks, 16.0, p.accent))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .flex_1()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Extensions"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(
                                "Third-party components, composed through the same context as the built-ins.",
                            ),
                    ),
            )
            .child(badge(
                format!("{} components", workspace.extensions.len()),
                p.text_muted,
                Some(p.elevated),
            ));

        let footer = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .px(px(16.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(p.border)
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(p.text_faint)
                    .child(format!("manifest directory: {directory}")),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(p.text_faint)
                    .child(
                        "Spec: docs/EXTENSIONS.md · disable a provider and watch its dependents deactivate in Composition",
                    ),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(p.text_faint)
                    .child(
                        "A .dll runs in-process with the host's own trust: it is not sandboxed. A .wasm module can only touch its own linear memory — the host links no WASI, so file, network and clock imports have nothing to resolve to.",
                    ),
            )
            .children(report.errors.iter().take(3).map(|error| {
                div()
                    .text_size(px(10.0))
                    .text_color(p.danger)
                    .child(error.clone())
                    .into_any_element()
            }));

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.panel)
            .child(header)
            .child(
                div()
                    .id("extensions-list")
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .occlude()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(footer)
            .into_any_element()
    }
}

/// Fallback for a panel whose renderer is not compiled into this host. It says
/// so instead of pretending the extension is broken.
pub struct UnsupportedPanelView {
    extension: String,
    panel: String,
    renderer: String,
}

impl UnsupportedPanelView {
    pub fn new(
        extension: String,
        panel: String,
        renderer: String,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> UnsupportedPanelView {
        UnsupportedPanelView {
            extension,
            panel,
            renderer,
        }
    }
}

impl Render for UnsupportedPanelView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .bg(p.panel)
            .child(icon(IconName::Blocks, 22.0, p.text_faint))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(format!("{} / {}", self.extension, self.panel)),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(format!(
                        "renderer `{}` is not available in this build",
                        self.renderer
                    )),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(p.text_faint)
                    .child("P1 panels are host-compiled; P2 will carry a declarative view protocol"),
            )
            .into_any_element()
    }
}
