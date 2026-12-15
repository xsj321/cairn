//! Create a resource from a YAML manifest.
//!
//! This is a real write, not a local edit: in LIVE mode the manifest is POSTed
//! to the API server through `KubeClient::create`. In DEMO mode it changes only
//! the in-memory simulator store. The pane says which one it did, because the
//! paper's emission boundary (§6.1) does not allow a POST to be undone.
use cairn_ui::theme::px;

use cairn_core::Context as CoreContext;
use cairn_kube::object::{Resource, jstr};
use cairn_ui::theme::{FONT_MONO, RADIUS, palette};
use cairn_ui::widget::icon;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::{
    AnyElement, App, Entity, MouseButton, Render, SharedString, WeakEntity, Window, div,
    prelude::*, relative,
};
use gpui_kit::assets::IconName;

use crate::app::Cairn;
use crate::views::PaneSeed;

/// Starter manifests. They are deliberately minimal and carry no fake
/// credentials: an operator edits them before pressing Create.
const TEMPLATES: &[(&str, &str)] = &[
    ("ConfigMap", "configmap"),
    ("Secret", "secret"),
    ("Pod", "pod"),
    ("Deployment", "deployment"),
    ("Service", "service"),
    ("Namespace", "namespace"),
];

pub struct CreateView {
    workbench: WeakEntity<Cairn>,
    #[allow(dead_code)]
    core: CoreContext,
    template: &'static str,
    editor: Entity<TextareaState>,
    error: Option<String>,
    message: Option<String>,
    applying: bool,
}

impl CreateView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        window: &mut Window,
        seed: PaneSeed,
        cx: &mut gpui_kit::Context<Self>,
    ) -> CreateView {
        // Injected by `open`: reading the workbench here would double-lease the
        // entity that is currently constructing this pane.
        let namespace = seed.namespace.clone().unwrap_or_default();
        let (template, yaml) = manifest_for("ConfigMap", &namespace);
        let editor = cx.new(|cx| TextareaState::new(window, cx).default_value(yaml));
        CreateView {
            workbench,
            core,
            template,
            editor,
            error: None,
            message: None,
            applying: false,
        }
    }

    fn reset(&mut self, name: &str, window: &mut Window, cx: &mut gpui_kit::Context<Self>) {
        let namespace = self
            .workbench
            .upgrade()
            .map(|wb| wb.read(cx).workspace.namespace.clone().unwrap_or_default())
            .unwrap_or_default();
        let (template, yaml) = manifest_for(name, &namespace);
        self.editor = cx.new(|cx| TextareaState::new(window, cx).default_value(yaml));
        self.template = template;
        self.error = None;
        self.message = None;
        cx.notify();
    }

    fn cluster(&self, cx: &App) -> Option<cairn_kube::ClusterHandle> {
        self.workbench.upgrade()?.read(cx).cluster()
    }

    fn submit(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if self.applying {
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        let document: serde_json::Value = match serde_yaml::from_str(&text) {
            Ok(document) => document,
            Err(error) => {
                self.error = Some(format!("YAML parse error: {error}"));
                self.message = None;
                cx.notify();
                return;
            }
        };
        if !document.is_object() {
            self.error = Some("Expected one YAML object (a Kubernetes manifest).".into());
            cx.notify();
            return;
        }
        let kind_text = jstr(&document, "kind").unwrap_or("").to_string();
        if kind_text.is_empty() {
            self.error = Some("The manifest needs a `kind`.".into());
            cx.notify();
            return;
        }
        let canonical = crate::state::canonical_kind(&kind_text);
        let Some(api) = cairn_kube::api::api_for(canonical.unwrap_or(kind_text.as_str())) else {
            self.error = Some(format!(
                "No API path is known for kind `{kind_text}`. Connect to a live cluster so discovery can register it."
            ));
            cx.notify();
            return;
        };
        let name = jstr(&document, "metadata.name").unwrap_or("").to_string();
        if name.is_empty() {
            self.error = Some("The manifest needs `metadata.name`.".into());
            cx.notify();
            return;
        }
        if jstr(&document, "apiVersion").unwrap_or("").is_empty() {
            self.error = Some("The manifest needs `apiVersion` (for example `v1`).".into());
            cx.notify();
            return;
        }

        // Kubernetes rejects namespaced objects without a namespace; the
        // workbench's namespace filter is the natural default.
        let mut document = document;
        if api.namespaced {
            let namespace = jstr(&document, "metadata.namespace")
                .filter(|ns| !ns.is_empty())
                .map(|ns| ns.to_string())
                .or_else(|| {
                    self.workbench
                        .upgrade()
                        .and_then(|wb| wb.read(cx).workspace.namespace.clone())
                })
                .unwrap_or_else(|| "default".into());
            if let Some(metadata) = document
                .get_mut("metadata")
                .and_then(|m| m.as_object_mut())
            {
                metadata.insert(
                    "namespace".into(),
                    serde_json::Value::String(namespace),
                );
            }
        }
        let path = api.path(
            document
                .get("metadata")
                .and_then(|m| m.get("namespace"))
                .and_then(|n| n.as_str()),
        );

        let Some(cluster) = self.cluster(cx) else {
            self.error = Some("No cluster connection is active.".into());
            cx.notify();
            return;
        };
        let store = cluster.store();
        let workbench = self.workbench.clone();
        let weak = cx.entity().downgrade();

        self.applying = true;
        self.error = None;
        self.message = None;
        cx.notify();

        if let Some(client) = cluster.client() {
            let canonical_kind = canonical;
            let message_path = path.clone();
            cx.spawn(async move |_, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { client.create(&path, &document) })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    this.applying = false;
                    match result {
                        Ok(value) => {
                            // The API server assigns uid/creationTimestamp; keep
                            // the local store in step with what it returned.
                            if let Some(kind) = canonical_kind {
                                if let Some(parsed) = Resource::parse(kind, value) {
                                    store.upsert(parsed);
                                }
                            }
                            this.message = Some(format!("POST {message_path} succeeded"));
                            let _ = workbench.update(cx, |wb, cx| {
                                wb.toast(format!("created {name}"), 1, cx);
                            });
                        }
                        Err(error) => this.error = Some(format!("Create failed: {error}")),
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            // DEMO: no HTTP request is emitted, so nothing to warn about beyond
            // saying plainly that this is the simulator.
            let applied = canonical
                .and_then(|kind| Resource::parse(kind, document))
                .map(|parsed| store.upsert(parsed))
                .unwrap_or(false);
            self.applying = false;
            if applied {
                self.message = Some(format!("added {name} to the DEMO store (no API request)"));
                let _ = workbench.update(cx, |wb, cx| {
                    wb.toast(format!("created {name} in DEMO"), 1, cx);
                });
            } else {
                self.error = Some(format!(
                    "The simulator cannot represent kind `{kind_text}`. Try a built-in kind."
                ));
            }
            cx.notify();
        }
    }
}

impl Render for CreateView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let live = self.cluster(cx).and_then(|c| c.client()).is_some();
        let badge_color = if live { p.success } else { p.warning };
        let badge_text = if live {
            "LIVE · POST to API server"
        } else {
            "DEMO · local store only"
        };
        let editor = self.editor.clone();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(p.bg)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(42.0))
                    .px(px(12.0))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(p.border_soft)
                    .child(icon(IconName::FilePlus, 14.0, p.accent))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Create resource"),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(badge_color.opacity(0.14))
                            .text_size(px(10.0))
                            .text_color(badge_color)
                            .child(badge_text),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_faint)
                            .child("one manifest per submission"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_faint)
                            .child("Template:"),
                    )
                    .children(TEMPLATES.iter().map(|(name, _)| {
                        let name = *name;
                        let active = self.template == name;
                        div()
                            .id(SharedString::from(format!("create-template-{name}")))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(if active { p.accent } else { p.border })
                            .bg(if active { p.accent.opacity(0.12) } else { p.panel })
                            .cursor_pointer()
                            .hover(|s| s.border_color(p.accent))
                            .text_size(px(10.5))
                            .text_color(if active { p.accent } else { p.text_muted })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    this.reset(name, window, cx);
                                }),
                            )
                            .child(name)
                    })),
            )
            .when_some(self.error.clone(), |el, error| {
                el.child(
                    div()
                        .mx(px(12.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(RADIUS))
                        .bg(p.danger.opacity(0.12))
                        .text_size(px(10.5))
                        .text_color(p.danger)
                        .child(error),
                )
            })
            .when_some(self.message.clone(), |el, message| {
                el.child(
                    div()
                        .mx(px(12.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(RADIUS))
                        .bg(p.success.opacity(0.12))
                        .text_size(px(10.5))
                        .text_color(p.success)
                        .child(message),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .m(px(12.0))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.panel)
                    .child(
                        Textarea::new(&editor)
                            .appearance(false)
                            .bordered(false)
                            .h(relative(1.0)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .h(px(44.0))
                    .px(px(12.0))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(p.border_soft)
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_family(FONT_MONO)
                            .text_color(p.text_faint)
                            .child(if live {
                                "POST is an emission: it cannot be undone from Cairn"
                            } else {
                                "DEMO writes stay in memory and disappear on exit"
                            }),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("create-submit")
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .px(px(12.0))
                            .h(px(28.0))
                            .rounded(px(5.0))
                            .bg(if self.applying { p.elevated } else { p.accent })
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.85))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.submit(cx)),
                            )
                            .child(icon(
                                IconName::Plus,
                                11.0,
                                if self.applying { p.text_muted } else { p.bg },
                            ))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(if self.applying { p.text_muted } else { p.bg })
                                    .child(if self.applying { "Creating…" } else { "Create" }),
                            ),
                    ),
            )
            .into_any_element()
    }
}

/// A minimal, valid starter manifest. `default` is used when no namespace
/// filter is active; nothing here is a credential or real cluster value.
fn manifest_for(name: &str, namespace: &str) -> (&'static str, String) {
    let ns = if namespace.is_empty() {
        "default"
    } else {
        namespace
    };
    let body = match name {
        "Secret" => format!(
            "apiVersion: v1\nkind: Secret\nmetadata:/n  name: my-secret\n  namespace: {ns}\ntype: Opaque\nstringData:/n  key: replace-me\n"
        ),
        "Pod" => format!(
            "apiVersion: v1\nkind: Pod\nmetadata:/n  name: my-pod\n  namespace: {ns}\nspec:/n  containers:/n    - name: app\n      image: nginx:1.27\n      ports:/n        - containerPort: 80\n"
        ),
        "Deployment" => format!(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:/n  name: my-deployment\n  namespace: {ns}\nspec:/n  replicas: 1\n  selector:/n    matchLabels:/n      app: my-deployment\n  template:/n    metadata:/n      labels:/n        app: my-deployment\n    spec:/n      containers:/n        - name: app\n          image: nginx:1.27\n          ports:/n            - containerPort: 80\n"
        ),
        "Service" => format!(
            "apiVersion: v1\nkind: Service\nmetadata:/n  name: my-service\n  namespace: {ns}\nspec:/n  selector:/n    app: my-deployment\n  ports:/n    - port: 80\n      targetPort: 80\n"
        ),
        "Namespace" => {
            "apiVersion: v1\nkind: Namespace\nmetadata:/n  name: my-namespace\n".to_string()
        }
        _ => format!(
            "apiVersion: v1\nkind: ConfigMap\nmetadata:/n  name: my-configmap\n  namespace: {ns}\ndata:/n  greeting: hello\n"
        ),
    };
    let template = TEMPLATES
        .iter()
        .find(|(kind, _)| *kind == name)
        .map(|(kind, _)| *kind)
        .unwrap_or("ConfigMap");
    (template, body)
}
