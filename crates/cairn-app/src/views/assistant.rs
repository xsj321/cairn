//! The AI assistant panel.
//!
//! This is a **renderer**, not a vendor integration: any extension whose
//! manifest declares `renderer: "cairn.chat"` gets this surface, and the panel
//! only talks to the `cairn.ai/session` binding. The Kubernetes context is
//! assembled here, in the host, so the AI component never needs a cluster
//! handle and never receives more than the operator chose to attach.
//!
//! A proposed mutation is rendered as a card. The first click arms it, the
//! second calls `Cairn::apply_ai_action`, which validates the target and either
//! performs a real API write or mutates the simulator. The model cannot execute
//! anything by itself.
use cairn_ui::theme::px;

use std::collections::BTreeSet;
use std::time::Duration;

use cairn_ai::{
    ActionBinding, ActionProposal, AiHandle, Message, Phase, Protocol, QuestionAnswer, Role,
    UserQuestion, redact_secret,
};
use cairn_core::Context as CoreContext;
use cairn_kube::object::jstr;
use cairn_ui::theme::{FONT_MONO, palette};
use cairn_ui::widget::{badge, icon, TextBox};
use gpui_kit::assets::IconName;
use gpui_kit::base::TextSelectionHandle;
use gpui_kit::{
    AnyElement, App, Entity, Render, ScrollHandle, WeakEntity, Window, div, prelude::*, };

use crate::app::Cairn;
use super::markdown;

pub struct AssistantView {
    workbench: WeakEntity<Cairn>,
    core: CoreContext,
    input: Entity<TextBox>,
    key_input: Entity<TextBox>,
    base_input: Entity<TextBox>,
    model_input: Entity<TextBox>,
    context_input: Entity<TextBox>,
    max_output_input: Entity<TextBox>,
    protocol: Protocol,
    protocol_menu_open: bool,
    settings_open: bool,
    /// Whether the setup form has already been opened automatically for this
    /// view. Lazy runtime initialization finishes after the first frame, so
    /// `new` cannot know yet whether a key or runtime is missing.
    settings_auto_opened: bool,
    armed: Option<u64>,
    /// Request id of the question currently rendered, so a new batch resets
    /// the option selections and custom inputs exactly once.
    question_request: Option<String>,
    question_selected: Vec<BTreeSet<String>>,
    question_inputs: Vec<Entity<TextBox>>,
    scroll: ScrollHandle,
    text_selection: TextSelectionHandle,
    poll: Option<gpui_kit::Task<()>>,
    pending: Option<String>,
    local_notice: Option<String>,
    /// Cluster identity attached to the most recent prompt. A proposal that
    /// arrives after a cluster switch is bound to the old identity with an
    /// empty UID, so it can never execute against the new cluster.
    action_cluster: Option<String>,
    context_label: String,
    mentions: Vec<Mention>,
    mention_open: bool,
    mention_query: String,
    draft: Option<String>,
}

#[derive(Clone)]
struct MentionOption {
    mention: Mention,
    detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Mention {
    uid: String,
    kind: String,
    namespace: Option<String>,
    name: String,
}

impl Mention {
    fn label(&self) -> String {
        match &self.namespace {
            Some(namespace) if !namespace.is_empty() => {
                format!("@{} {}/{}", self.kind, namespace, self.name)
            }
            _ => format!("@{} {}", self.kind, self.name),
        }
    }
}

impl AssistantView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AssistantView {
        let input = cx.new(|cx| {
            TextBox::new("Ask about the selected object, or the cluster…", cx).multiline()
        });
        let key_input = cx.new(|cx| {
            TextBox::new("sk-… (stored in Windows Credential Manager)", cx).secure(true)
        });
        let base_input = cx.new(|cx| TextBox::new(cairn_ai::DEFAULT_BASE_URL, cx));
        let model_input = cx.new(|cx| TextBox::new(cairn_ai::DEFAULT_MODEL, cx));
        let context_input = cx.new(|cx| TextBox::new("200000", cx));
        let max_output_input = cx.new(|cx| TextBox::new("8192", cx));

        let weak = cx.entity().downgrade();
        input.update(cx, |text_box, _| {
            text_box.set_on_change(Box::new(move |text, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.mention_query = mention_query(text).unwrap_or_default();
                    this.mention_open = mention_query(text).is_some();
                    cx.notify();
                });
            }));
        });
        let weak_submit = cx.entity().downgrade();
        input.update(cx, |text_box, _| {
            text_box.set_on_submit(Box::new(move |_, _, cx| {
                // `send` clears this very box, and it is still leased while the
                // key event is being dispatched: updating it from inside its own
                // callback panics, and a panic here aborts the process.
                let weak = weak_submit.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |this, cx| this.send(cx));
                });
            }));
        });
        for field in [
            &key_input,
            &base_input,
            &model_input,
            &context_input,
            &max_output_input,
        ] {
            let weak = cx.entity().downgrade();
            field.update(cx, |text_box, _| {
                text_box.set_on_change(Box::new(move |_, _, cx| {
                    let _ = weak.update(cx, |_, cx| cx.notify());
                }));
            });
        }

        let handle = core
            .get::<AiHandle>(cairn_ai::handle_key())
            .map(|handle| (*handle).clone());
        let settings_open = handle
            .as_ref()
            .map(|handle| {
                matches!(
                    handle.state().phase,
                    Phase::NeedsKey | Phase::NeedsRuntime
                )
            })
            .unwrap_or(false);
        let protocol = handle
            .as_ref()
            .map(|handle| handle.config().protocol)
            .unwrap_or_default();
        if settings_open {
            if let Some(handle) = handle.as_ref() {
                let config = handle.config();
                base_input.update(cx, |input, cx| input.set_text(config.base_url, cx));
                model_input.update(cx, |input, cx| input.set_text(config.model, cx));
                context_input.update(cx, |input, cx| {
                    input.set_text(config.context_window.to_string(), cx)
                });
                max_output_input.update(cx, |input, cx| {
                    input.set_text(config.max_output_tokens.to_string(), cx)
                });
            }
        }

        AssistantView {
            workbench,
            core,
            input,
            key_input,
            base_input,
            model_input,
            context_input,
            max_output_input,
            protocol,
            protocol_menu_open: false,
            settings_open,
            settings_auto_opened: settings_open,
            armed: None,
            question_request: None,
            question_selected: Vec::new(),
            question_inputs: Vec::new(),
            scroll: ScrollHandle::new(),
            text_selection: TextSelectionHandle::new("", cx),
            poll: None,
            pending: std::env::var("CAIRN_AI_PROMPT").ok(),
            local_notice: None,
            action_cluster: None,
            context_label: "cluster overview".into(),
            mentions: Vec::new(),
            mention_open: false,
            mention_query: String::new(),
            draft: std::env::var("CAIRN_AI_DRAFT").ok(),
        }
    }

    fn handle(&self) -> Option<AiHandle> {
        self.core
            .get::<AiHandle>(cairn_ai::handle_key())
            .map(|handle| (*handle).clone())
    }

    /// Show the settings once, seeding the fields from the active config.
    ///
    /// The seed must happen here and not in `render`: refilling an empty field
    /// on every frame makes it impossible to clear one, because the next
    /// keystroke lands in a value the previous frame just restored.
    fn open_settings(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if !self.settings_open {
            if let Some(handle) = self.handle() {
                let config = handle.config();
                self.protocol = config.protocol;
                self.base_input
                    .update(cx, |input, cx| input.set_text(config.base_url, cx));
                self.model_input
                    .update(cx, |input, cx| input.set_text(config.model, cx));
                self.context_input.update(cx, |input, cx| {
                    input.set_text(config.context_window.to_string(), cx)
                });
                self.max_output_input.update(cx, |input, cx| {
                    input.set_text(config.max_output_tokens.to_string(), cx)
                });
            }
        }
        self.settings_open = true;
        self.protocol_menu_open = false;
        cx.notify();
    }

    /// Switch protocol and carry over the defaults that still belong to the old
    /// one. A URL or model the operator typed deliberately is left alone.
    fn select_protocol(&mut self, protocol: Protocol, cx: &mut gpui_kit::Context<Self>) {
        let previous = self.protocol;
        self.protocol_menu_open = false;
        if previous == protocol {
            cx.notify();
            return;
        }
        self.protocol = protocol;
        let base = self.base_input.read(cx).text().trim().to_string();
        if base.is_empty()
            || base == previous.default_base_url()
            || base == previous.normalize_base(previous.default_base_url())
        {
            let next = protocol.default_base_url().to_string();
            self.base_input
                .update(cx, |input, cx| input.set_text(next, cx));
        }
        let model = self.model_input.read(cx).text().trim().to_string();
        if model.is_empty() || model == previous.default_model() {
            let next = protocol.default_model().to_string();
            self.model_input
                .update(cx, |input, cx| input.set_text(next, cx));
        }
        let context = self.context_input.read(cx).text().trim().to_string();
        if context.is_empty()
            || context.parse::<u32>().ok() == Some(previous.default_context_window())
        {
            let next = protocol.default_context_window().to_string();
            self.context_input
                .update(cx, |input, cx| input.set_text(next, cx));
        }
        let max_output = self.max_output_input.read(cx).text().trim().to_string();
        if max_output.is_empty()
            || max_output.parse::<u32>().ok() == Some(previous.default_max_output_tokens())
        {
            let next = protocol.default_max_output_tokens().to_string();
            self.max_output_input
                .update(cx, |input, cx| input.set_text(next, cx));
        }
        cx.notify();
    }

    fn send(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let prompt = self.input.read(cx).text().trim().to_string();
        if self.mention_open {
            if let Some(option) = self.mention_options(cx).into_iter().next() {
                self.add_mention(option, cx);
                return;
            }
            self.mention_open = false;
        }
        if prompt.is_empty() {
            return;
        }
        let Some(handle) = self.handle() else {
            self.local_notice = Some(
                "The AI component is not loaded. Enable cairn.ai.assistant in Extensions."
                    .into(),
            );
            cx.notify();
            return;
        };
        let phase = handle.state().phase;
        if phase == Phase::NeedsRuntime {
            self.open_settings(cx);
            self.local_notice =
                Some("This build is missing runtime/python. Reinstall Cairn; the AI component never downloads dependencies at runtime.".into());
            cx.notify();
            return;
        }
        if phase == Phase::NeedsKey {
            self.open_settings(cx);
            self.local_notice =
                Some("Add a DeepSeek (or OpenAI-compatible) API key to start DSH.".into());
            cx.notify();
            return;
        }
        let (context, label) = self.context_for(cx, &self.mentions);
        self.context_label = label;
        let display = if self.mentions.is_empty() {
            prompt
        } else {
            let tags = self
                .mentions
                .iter()
                .map(Mention::label)
                .collect::<Vec<_>>()
                .join("  ");
            format!("{tags}\n\n{prompt}")
        };
        self.action_cluster = self
            .workbench
            .upgrade()
            .and_then(|workbench| workbench.read(cx).cluster())
            .map(|cluster| cluster.info().identity());
        match handle.ask(&display, &context) {
            Ok(()) => {
                self.local_notice = None;
                self.armed = None;
                self.last_scroll_to_bottom();
                self.input.update(cx, |input, cx| input.clear(cx));
                self.mentions.clear();
                self.mention_open = false;
                self.ensure_poll(cx);
            }
            Err(error) => {
                self.local_notice = Some(error);
            }
        }
        cx.notify();
    }

    fn mention_options(&self, cx: &App) -> Vec<MentionOption> {
        let Some(workbench) = self.workbench.upgrade() else {
            return Vec::new();
        };
        let state = workbench.read(cx);
        let Some(cluster) = state.cluster() else {
            return Vec::new();
        };
        let current_namespace = state.workspace.namespace.clone();
        let query = self.mention_query.trim().to_ascii_lowercase();
        let mut items: Vec<cairn_kube::object::Resource> = cluster
            .store()
            .list_all()
            .into_iter()
            .filter(|resource| resource.kind != "Event")
            .filter(|resource| {
                if query.is_empty() {
                    return true;
                }
                let namespace = resource
                    .namespace
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                mention_matches(&resource.kind, &resource.name, &namespace, &query)
            })
            .collect();
        items.sort_by_key(|resource| {
            (
                resource.namespace.as_deref() != current_namespace.as_deref(),
                resource.kind,
                resource.name.clone(),
            )
        });
        items.truncate(10);
        items
            .into_iter()
            .map(|resource| MentionOption {
                mention: Mention {
                    uid: resource.uid.clone(),
                    kind: resource.kind.to_string(),
                    namespace: resource.namespace.clone(),
                    name: resource.name.clone(),
                },
                detail: match resource.namespace.as_deref() {
                    Some(namespace) => format!("{namespace}/{}", resource.name),
                    None => resource.name.clone(),
                },
            })
            .collect()
    }

    fn add_mention(&mut self, option: MentionOption, cx: &mut gpui_kit::Context<Self>) {
        if self.mentions.len() >= 4
            && !self
                .mentions
                .iter()
                .any(|mention| mention.uid == option.mention.uid)
        {
            self.local_notice = Some("Attach at most 4 resources to one prompt.".into());
            cx.notify();
            return;
        }
        let text = self.input.read(cx).text().to_string();
        let rest = remove_mention_token(&text);
        self.input.update(cx, |input, cx| input.set_text(rest, cx));
        if !self
            .mentions
            .iter()
            .any(|mention| mention.uid == option.mention.uid)
        {
            self.mentions.push(option.mention);
        }
        self.mention_open = false;
        self.mention_query.clear();
        cx.notify();
    }

    fn remove_mention(&mut self, index: usize, cx: &mut gpui_kit::Context<Self>) {
        if index < self.mentions.len() {
            self.mentions.remove(index);
            cx.notify();
        }
    }

    fn mention_chips(&self, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(5.0))
            .px(px(10.0))
            .py(px(5.0))
            .flex_shrink_0()
            .border_t_1()
            .border_color(p.border_soft)
            .children(self.mentions.iter().enumerate().map(|(index, mention)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .h(px(20.0))
                    .px(px(6.0))
                    .rounded(px(4.0))
                    .bg(p.accent_soft)
                    .child(
                        div()
                            .text_size(px(9.5))
                            .font_family(FONT_MONO)
                            .text_color(p.accent)
                            .child(mention.label()),
                    )
                    .child(
                        div()
                            .id(gpui_kit::SharedString::from(format!("ai-mention-{index}")))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(13.0))
                            .h(px(13.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(p.border))
                            .on_mouse_down(
                                gpui_kit::MouseButton::Left,
                                cx.listener(move |this, _, _, cx| this.remove_mention(index, cx)),
                            )
                            .child(icon(IconName::X, 9.0, p.text_muted)),
                    )
                    .into_any_element()
            }))
            .into_any_element()
    }

    fn mention_picker(
        &self,
        options: &[MentionOption],
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let rows = if options.is_empty() {
            vec![div()
                .px(px(10.0))
                .py(px(8.0))
                .text_size(px(10.0))
                .text_color(p.text_faint)
                .child("No matching in-cluster resources")
                .into_any_element()]
        } else {
            options
                .iter()
                .map(|option| {
                    let choice = option.clone();
                    div()
                        .id(gpui_kit::SharedString::from(format!(
                            "ai-mention-option-{}",
                            option.mention.uid
                        )))
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .h(px(28.0))
                        .px(px(10.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .on_mouse_down(
                            gpui_kit::MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.add_mention(choice.clone(), cx)
                            }),
                        )
                        .child(icon(IconName::Box, 12.0, p.text_muted))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_family(FONT_MONO)
                                .text_color(p.text)
                                .child(format!("@{} {}", option.mention.kind, option.detail)),
                        )
                        .into_any_element()
                })
                .collect()
        };
        div()
            .id("ai-mention-picker")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .max_h(px(190.0))
            .occlude()
            .overflow_y_scroll()
            .border_t_1()
            .border_color(p.border)
            .bg(p.elevated)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .child(icon(IconName::AtSign, 11.0, p.text_faint))
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(p.text_faint)
                            .child("Attach a resource to this prompt · Enter attaches the first match"),
                    ),
            )
            .children(rows)
            .into_any_element()
    }

    /// A native `ask_user_question` batch. Options are chips; every question
    /// also accepts free text. One Answer button submits the whole batch.
    fn question_card(
        &self,
        question: &UserQuestion,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let request_id = question.request_id.clone();
        let questions = question.questions.clone();
        let mut rows = Vec::new();
        for (index, item) in question.questions.iter().enumerate() {
            let mut chips = Vec::new();
            for option in &item.options {
                let label = option.clone();
                let selected = self
                    .question_selected
                    .get(index)
                    .map(|set| set.contains(&label))
                    .unwrap_or(false);
                let multi = item.multi;
                chips.push(
                    div()
                        .id(gpui_kit::SharedString::from(format!(
                            "ai-question-{index}-{label}"
                        )))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(if selected { p.accent } else { p.border })
                        .when(selected, |el| el.bg(p.accent_soft))
                        .cursor_pointer()
                        .text_size(px(10.5))
                        .text_color(if selected { p.accent } else { p.text_muted })
                        .child(label.clone())
                        .on_mouse_down(
                            gpui_kit::MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(set) = this.question_selected.get_mut(index) {
                                    if multi {
                                        if !set.remove(&label) {
                                            set.insert(label.clone());
                                        }
                                    } else {
                                        set.clear();
                                        set.insert(label.clone());
                                    }
                                }
                                cx.notify();
                            }),
                        )
                        .into_any_element(),
                );
            }
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child(item.text.clone()),
                    )
                    .when_some(item.detail.clone(), |el, detail| {
                        el.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(p.text_faint)
                                .child(detail),
                        )
                    })
                    .when(!chips.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(4.0))
                                .children(chips),
                        )
                    })
                    .when_some(self.question_inputs.get(index).cloned(), |el, input| {
                        el.child(input)
                    })
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .px(px(10.0))
            .py(px(8.0))
            .flex_shrink_0()
            .id("ai-question-card")
            .max_h(px(300.0))
            .occlude()
            .overflow_y_scroll()
            .bg(p.purple.opacity(0.08))
            .border_t_1()
            .border_color(p.purple.opacity(0.45))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(IconName::Sparkles, 12.0, p.purple))
                    .child(
                        div()
                            .text_size(px(10.0)
                            )
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(p.purple)
                            .child("The assistant needs your input"),
                    ),
            )
            .children(rows)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .child(
                        div()
                            .id("ai-question-answer")
                            .flex()
                            .items_center()
                            .h(px(26.0))
                            .px(px(10.0))
                            .rounded(px(4.0))
                            .bg(p.accent)
                            .cursor_pointer()
                            .text_size(px(10.5))
                            .text_color(p.bg)
                            .child("Answer")
                            .on_mouse_down(
                                gpui_kit::MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    let custom = this
                                        .question_inputs
                                        .iter()
                                        .map(|input| input.read(cx).text().to_string())
                                        .collect::<Vec<_>>();
                                    let answers = questions
                                        .iter()
                                        .enumerate()
                                        .map(|(index, item)| QuestionAnswer {
                                            id: item.id.clone(),
                                            selected: this
                                                .question_selected
                                                .get(index)
                                                .map(|set| set.iter().cloned().collect())
                                                .unwrap_or_default(),
                                            custom: custom.get(index).cloned(),
                                        })
                                        .collect();
                                    if let Some(handle) = this.handle() {
                                        let _ = handle.answer(&request_id, answers);
                                    }
                                    this.question_request = None;
                                    this.question_selected.clear();
                                    this.question_inputs.clear();
                                    cx.notify();
                                }),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn last_scroll_to_bottom(&self) {
        self.scroll.scroll_to_bottom();
    }

    fn ensure_poll(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if self.poll.is_some() {
            return;
        }
        let weak = cx.entity().downgrade();
        let task = cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let mut busy = false;
                let _ = weak.update(cx, |this, cx| {
                    if let Some(handle) = this.handle() {
                        let phase = handle.state().phase;
                        busy = phase.is_working();
                    }
                    cx.notify();
                    if !busy {
                        // The final turn can append an action card below the
                        // last streamed line. Without this the card exists but
                        // sits under the fold, which looks like no confirmation
                        // control at all.
                        this.last_scroll_to_bottom();
                        this.poll = None;
                    }
                });
                if !busy {
                    break;
                }
            }
        });
        self.poll = Some(task);
    }

    /// Build the context attached to one prompt. Secrets are redacted here,
    /// before the string leaves the process.
    fn context_for(&self, cx: &App, mentions: &[Mention]) -> (String, String) {
        let Some(workbench) = self.workbench.upgrade() else {
            return ("no cluster attached".into(), "none".into());
        };
        let state = workbench.read(cx);
        let namespace = state.workspace.namespace.clone();
        let cluster = state.cluster();
        let selected = state
            .selected_uid(cx)
            .and_then(|uid| cluster.as_ref().and_then(|cluster| cluster.store().get(&uid)));

        if !mentions.is_empty() {
            let labels = mentions
                .iter()
                .map(Mention::label)
                .collect::<Vec<_>>()
                .join(", ");
            let Some(cluster) = cluster else {
                return (
                    format!("Attached resources: {labels}. No cluster is attached."),
                    labels,
                );
            };
            let store = cluster.store();
            let mut sections = Vec::new();
            for mention in mentions.iter().take(4) {
                let Some(resource) = store.get(&mention.uid) else {
                    continue;
                };
                let mut value = resource.raw.as_ref().clone();
                redact_secret(resource.kind, &mut value);
                let yaml = serde_yaml::to_string(&value)
                    .unwrap_or_else(|_| "<unserializable object>".into());
                sections.push(format!(
                    "## {} `{}/{}`\n\n```yaml\n{}\n```",
                    resource.kind,
                    resource.namespace.as_deref().unwrap_or("-"),
                    resource.name,
                    yaml
                ));
            }
            if sections.is_empty() {
                return (
                    format!("Attached resources: {labels}. They are no longer in the store."),
                    labels,
                );
            }
            return (
                format!("Attached resources (operator-selected with @):\n\n{}", sections.join("\n\n")),
                labels,
            );
        }

        if let Some(resource) = selected {
            let mut value = resource.raw.as_ref().clone();
            redact_secret(resource.kind, &mut value);
            let yaml = serde_yaml::to_string(&value)
                .unwrap_or_else(|_| "<unserializable object>".into());
            let label = format!(
                "{} {}/{}",
                resource.kind,
                resource.namespace.as_deref().unwrap_or(""),
                resource.name
            );
            let context = format!(
                "Selected object: {} `{}` in namespace `{}`.\n\n```yaml\n{}\n```",
                resource.kind,
                resource.name,
                resource.namespace.as_deref().unwrap_or("-"),
                yaml
            );
            return (context, label);
        }

        let Some(cluster) = cluster else {
            return (
                "No cluster is attached. Answer from general Kubernetes knowledge and say that \
                 live state is unavailable."
                    .into(),
                "no cluster".into(),
            );
        };
        let info = cluster.info().clone();
        let store = cluster.store();
        let summary = store.summary();
        let mut context = format!(
            "Cluster `{}` · server {} · version {}\nNodes {}/{} ready · Pods {}/{} running · {} failing · {} deployments ({} unavailable)\nNamespace filter: {}\n",
            info.name,
            info.server,
            info.version,
            summary.nodes_ready,
            summary.nodes_total,
            summary.pods_running,
            summary.pods_total,
            summary.pods_failing,
            summary.deployments,
            summary.deployments_unavailable,
            namespace.as_deref().unwrap_or("all")
        );
        let failing: Vec<String> = store
            .list("Pod", namespace.as_deref())
            .into_iter()
            .filter(|pod| {
                let phase = jstr(&pod.raw, "status.phase").unwrap_or("");
                !phase.is_empty() && phase != "Running" && phase != "Succeeded"
            })
            .take(12)
            .map(|pod| {
                format!(
                    "- {}/{} · {} · {}",
                    pod.namespace.as_deref().unwrap_or(""),
                    pod.name,
                    jstr(&pod.raw, "status.phase").unwrap_or("unknown"),
                    jstr(&pod.raw, "status.message").unwrap_or("")
                )
            })
            .collect();
        if !failing.is_empty() {
            context.push_str("\nUnhealthy pods:\n");
            context.push_str(&failing.join("\n"));
            context.push('\n');
        }
        let warnings: Vec<String> = store
            .list("Event", None)
            .into_iter()
            .filter(|event| jstr(&event.raw, "type") == Some("Warning"))
            .take(10)
            .map(|event| {
                format!(
                    "- {}/{} · {} · {}",
                    event.namespace.as_deref().unwrap_or(""),
                    event.name,
                    jstr(&event.raw, "reason").unwrap_or(""),
                    jstr(&event.raw, "message").unwrap_or("")
                )
            })
            .collect();
        if !warnings.is_empty() {
            context.push_str("\nRecent warning events:\n");
            context.push_str(&warnings.join("\n"));
        }
        (context, "cluster overview".into())
    }

    fn save_settings(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let Some(handle) = self.handle() else {
            return;
        };
        let typed = self.key_input.read(cx).text().trim().to_string();
        let api_key = if typed.is_empty() { None } else { Some(typed) };
        let context_window = match parse_limit(
            &self.context_input.read(cx).text(),
            "Context window",
        ) {
            Ok(value) => value,
            Err(error) => {
                self.local_notice = Some(error);
                cx.notify();
                return;
            }
        };
        let max_output_tokens = match parse_limit(
            &self.max_output_input.read(cx).text(),
            "Max output tokens",
        ) {
            Ok(value) => value,
            Err(error) => {
                self.local_notice = Some(error);
                cx.notify();
                return;
            }
        };
        let result = handle.configure(
            api_key,
            self.protocol,
            self.base_input.read(cx).text().to_string(),
            self.model_input.read(cx).text().to_string(),
            context_window,
            max_output_tokens,
        );
        match result {
            Ok(()) => {
                self.settings_open = false;
                self.local_notice = None;
                self.key_input.update(cx, |input, cx| input.clear(cx));
                let weak = self.workbench.clone();
                let _ = weak.update(cx, |this, cx| {
                    this.toast("AI session reconfigured", 1, cx);
                });
            }
            Err(error) => self.local_notice = Some(error),
        }
        cx.notify();
    }

    fn render_message(
        &self,
        message: &Message,
        streaming: bool,
        window: &gpui_kit::Window,
        cx: &mut gpui_kit::Context<Self>,
        text_order: &mut u64,
    ) -> AnyElement {
        let p = palette(cx);
        match message.role {
            Role::Notice => div()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div()
                        .max_w(px(620.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .text_size(px(10.5))
                        .text_color(p.text_faint)
                        .child(message.text.clone()),
                )
                .into_any_element(),
            Role::User => div()
                .w_full()
                .flex()
                .justify_end()
                .child(
                    div()
                        .w_full()
                        .max_w(px(560.0))
                        .min_w_0()
                        .rounded(px(8.0))
                        .bg(p.accent_soft)
                        .px(px(10.0))
                        .py(px(8.0))
                        .child(prose(&message.text, p, false)),
                )
                .into_any_element(),
            Role::Assistant => {
                let action = message.action.as_ref().map(|action| {
                    action_card(
                        message.id,
                        action,
                        message.applied,
                        message.failure.as_deref(),
                        self.armed == Some(message.id),
                        p,
                        cx,
                    )
                });
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .child(div().pt(px(2.0)).child(icon(IconName::Bot, 14.0, p.cyan)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(!message.reasoning.is_empty(), |el| {
                                el.child(reasoning_block(&message.reasoning, p))
                            })
                            .child(markdown::render(
                                &message.text,
                                p,
                                window,
                                streaming,
                                &self.text_selection,
                                text_order,
                            ))
                            .children(action),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Render for AssistantView {
    fn render(&mut self, window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        if let Some(draft) = self.draft.take() {
            self.input
                .update(cx, |input, cx| input.set_text(draft.clone(), cx));
            self.mention_query = mention_query(&draft).unwrap_or_default();
            self.mention_open = mention_query(&draft).is_some();
            cx.notify();
        }
        if let Some(prompt) = self.pending.clone() {
            let ready = self
                .handle()
                .map(|handle| handle.state().phase == Phase::Ready)
                .unwrap_or(false);
            if ready {
                self.pending = None;
                self.input
                    .update(cx, |input, cx| input.set_text(prompt, cx));
                self.mention_open = false;
                self.mention_query.clear();
                self.send(cx);
            } else {
                self.ensure_poll(cx);
            }
        }
        let p = palette(cx);
        let Some(handle) = self.handle() else {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .bg(p.panel)
                .child(icon(IconName::Bot, 24.0, p.text_faint))
                .child(
                    div()
                        .text_size(px(13.0))
                        .child("AI component is not loaded"),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child("Enable cairn.ai.assistant in the Extensions panel"),
                )
                .into_any_element();
        };
        let mut state = handle.state();
        // First use of a lazy handle starts the runtime probe on a background
        // thread and returns `Starting` immediately. Once the probe reports a
        // missing runtime or key, reveal the setup form once so clicking the
        // AI button always lands on something the operator can act on.
        if !self.settings_open
            && !self.settings_auto_opened
            && matches!(state.phase, Phase::NeedsKey | Phase::NeedsRuntime)
        {
            self.settings_auto_opened = true;
            self.open_settings(cx);
            state = handle.state();
        }
        // Bind each newly observed proposal to the cluster state that existed
        // when it was requested. The host captures UID and resourceVersion;
        // model JSON cannot supply them (ActionProposal.binding is skipped by
        // serde). A cluster switch before this render leaves an empty UID so
        // the stale card is refused instead of hitting a same-named object.
        if let Some(workbench) = self.workbench.upgrade() {
            let workbench = workbench.read(cx);
            for message in state.messages.iter_mut() {
                if message.applied {
                    continue;
                }
                let Some(action) = message.action.as_mut() else {
                    continue;
                };
                if action.binding.is_some() {
                    continue;
                }
                let binding = match workbench.cluster() {
                    Some(cluster) => {
                        let info = cluster.info();
                        let identity = info.identity();
                        if self
                            .action_cluster
                            .as_deref()
                            .is_some_and(|expected| expected != identity)
                        {
                            ActionBinding {
                                cluster: self.action_cluster.clone().unwrap_or_default(),
                                uid: String::new(),
                                resource_version: None,
                            }
                        } else {
                            let resource = cluster.store().get_by(
                                &action.resource,
                                action.namespace.as_deref(),
                                &action.name,
                            );
                            let uid = resource
                                .as_ref()
                                .map(|resource| resource.uid.clone())
                                .unwrap_or_default();
                            let resource_version = resource.as_ref().and_then(|resource| {
                                resource
                                    .raw
                                    .get("metadata")
                                    .and_then(|metadata| metadata.get("resourceVersion"))
                                    .and_then(|version| version.as_str())
                                    .map(str::to_string)
                            });
                            ActionBinding {
                                cluster: identity,
                                uid,
                                resource_version,
                            }
                        }
                    }
                    None => ActionBinding {
                        cluster: self
                            .action_cluster
                            .clone()
                            .unwrap_or_else(|| "none".into()),
                        uid: String::new(),
                        resource_version: None,
                    },
                };
                if handle.bind_action(message.id, binding.clone()) {
                    action.binding = Some(binding);
                }
            }
        }
        // A new question batch owns fresh selections and inputs. Creating the
        // fields here (rather than in the bridge thread) keeps every GPUI
        // entity on the UI thread.
        if let Some(question) = state.pending_question.clone() {
            if self.question_request.as_deref() != Some(question.request_id.as_str()) {
                self.question_request = Some(question.request_id.clone());
                self.question_selected = vec![BTreeSet::new(); question.questions.len()];
                self.question_inputs = question
                    .questions
                    .iter()
                    .map(|_| cx.new(|cx| TextBox::new("Or type a custom answer…", cx)))
                    .collect();
            }
        } else if self.question_request.is_some() {
            self.question_request = None;
            self.question_selected.clear();
            self.question_inputs.clear();
        }
        let question_card = state
            .pending_question
            .as_ref()
            .map(|question| self.question_card(question, cx));
        if state.phase.is_working() {
            self.ensure_poll(cx);
        }
        let config = handle.config();
        // A ready session can still be sitting on a failed turn. The badge must
        // agree with the banner, or "ready" reads as "the assistant ignored me".
        let status_color = if state.error.is_some() {
            p.danger
        } else {
            match state.phase {
                Phase::Ready => p.success,
                Phase::Busy | Phase::Starting => p.warning,
                Phase::NeedsKey => p.info,
                Phase::NeedsRuntime | Phase::Error => p.danger,
                Phase::Stopped => p.text_faint,
            }
        };

        let header = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .h(px(42.0))
            .px(px(12.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_soft)
            .child(icon(IconName::Bot, 16.0, p.cyan))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("AI Assistant"),
            )
            .child(badge(
                if state.error.is_some() {
                    "error"
                } else {
                    state.phase.label()
                },
                status_color,
                None,
            ))
            .child(div().flex_1())
            .child(
                div()
                    .id("ai-settings-toggle")
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .h(px(24.0))
                    .px(px(7.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_mouse_down(
                        gpui_kit::MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.settings_open {
                                this.settings_open = false;
                                cx.notify();
                            } else {
                                this.open_settings(cx);
                            }
                        }),
                    )
                    .child(icon(IconName::KeyRound, 11.0, p.text_muted))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child(if config.key_present { "BYOK" } else { "Set key" }),
                    ),
            )
            .child({
                let workbench = self.workbench.clone();
                div()
                    .id("ai-dock-close")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_mouse_down(gpui_kit::MouseButton::Left, move |_, _, cx| {
                        let _ = workbench.update(cx, |this, cx| this.close_ai(cx));
                    })
                    .child(icon(IconName::PanelRightClose, 13.0, p.text_muted))
            });

        let settings = self.settings_open.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(7.0))
                .px(px(12.0))
                .py(px(10.0))
                .flex_shrink_0()
                .bg(p.elevated)
                .border_b_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(p.text_faint)
                        .child("BRING YOUR OWN KEY"),
                )
                .child({
                    let runtime_label = state
                        .runtime
                        .clone()
                        .unwrap_or_else(|| "not found (runtime/python missing)".into());
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(9.5))
                                .text_color(p.text_faint)
                                .child("Runtime"),
                        )
                        .child(badge(
                            if config.runtime_ready { "bundled" } else { "missing" },
                            if config.runtime_ready { p.success } else { p.danger },
                            None,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(9.0))
                                .text_color(p.text_faint)
                                .child(runtime_label),
                        )
                        .when(!config.runtime_ready, |el| {
                            el.child(
                                div()
                                    .text_size(px(9.0))
                                    .text_color(p.danger)
                                    .child("reinstall Cairn"),
                            )
                        })
                })
                .child(field_row("API key", self.key_input.clone(), p))
                .child({
                    let forget_handle = handle.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(9.0))
                                .text_color(p.text_faint)
                                .child(
                                    "Stored in Windows Credential Manager (or provided by DEEPSEEK_API_KEY); never written to project files or logs.",
                                ),
                        )
                        .when(config.key_present, |el| {
                            el.child(
                                div()
                                    .id("ai-forget-key")
                                    .flex()
                                    .items_center()
                                    .h(px(22.0))
                                    .px(px(7.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(p.border)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.hover))
                                    .on_mouse_down(
                                        gpui_kit::MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if let Err(error) = forget_handle.clear_key() {
                                                this.local_notice = Some(error);
                                            } else {
                                                this.local_notice =
                                                    Some("API key removed from Credential Manager.".into());
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(9.0))
                                            .text_color(p.text_muted)
                                            .child("Forget stored key"),
                                    ),
                            )
                        })
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .w_full()
                        .child(
                            div()
                                .text_size(px(9.5))
                                .text_color(p.text_faint)
                                .child("API protocol"),
                        )
                        .child(
                            div()
                                .id("ai-protocol")
                                .flex()
                                .items_center()
                                .justify_between()
                                .h(px(26.0))
                                .px(px(8.0))
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(p.border)
                                .bg(p.panel)
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover))
                                .on_mouse_down(
                                    gpui_kit::MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.protocol_menu_open = !this.protocol_menu_open;
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .child(self.protocol.label()),
                                )
                                .child(icon(IconName::ChevronDown, 11.0, p.text_faint)),
                        )
                        .when(self.protocol_menu_open, |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .mt(px(2.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.panel)
                                    .children(Protocol::ALL.into_iter().map(|protocol| {
                                        let selected = protocol == self.protocol;
                                        div()
                                            .id(gpui_kit::SharedString::from(format!(
                                                "ai-protocol-{}",
                                                protocol.id()
                                            )))
                                            .flex()
                                            .flex_col()
                                            .gap(px(1.0))
                                            .px(px(8.0))
                                            .py(px(5.0))
                                            .cursor_pointer()
                                            .when(selected, |el| el.bg(p.accent_soft))
                                            .when(!selected, |el| el.hover(|s| s.bg(p.hover)))
                                            .on_mouse_down(
                                                gpui_kit::MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.select_protocol(protocol, cx);
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .child(protocol.label()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(8.5))
                                                    .font_family(FONT_MONO)
                                                    .text_color(p.text_faint)
                                                    .child(protocol.endpoint_hint()),
                                            )
                                    })),
                            )
                        }),
                )
                .child(field_row("Base URL", self.base_input.clone(), p))
                .child(field_row("Model", self.model_input.clone(), p))
                .child(field_row("Context window (tokens)", self.context_input.clone(), p))
                .child(field_row("Max output tokens", self.max_output_input.clone(), p))
                .child(
                    div()
                        .text_size(px(9.0))
                        .text_color(p.text_faint)
                        .child(format!(
                            "Blank limits use the protocol defaults. Requests go to {}.",
                            self.protocol.endpoint_hint()
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("ai-save")
                                .flex()
                                .items_center()
                                .justify_center()
                                .h(px(26.0))
                                .px(px(10.0))
                                .rounded(px(5.0))
                                .bg(p.accent)
                                .cursor_pointer()
                                .on_mouse_down(
                                    gpui_kit::MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.save_settings(cx)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(p.bg)
                                        .child("Save & start"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(9.5))
                                .text_color(p.text_faint)
                                .child("Runtime ships with Cairn; no download"),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(9.0))
                        .text_color(p.text_faint)
                        .child(match cairn_ai::config_file_path() {
                            Some(path) => format!(
                                "Stored in {} · survives upgrades · the API key stays in Windows Credential Manager.",
                                path.display()
                            ),
                            None => {
                                "The configuration file is disabled in this environment.".into()
                            }
                        }),
                )
        });

        let context_bar = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .h(px(28.0))
            .px(px(12.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_soft)
            .bg(p.panel)
            .child(icon(IconName::Sparkles, 11.0, p.purple))
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(p.text_faint)
                    .child("context"),
            )
            .child(
                div()
                    .max_w(px(300.0))
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.5))
                    .font_family(FONT_MONO)
                    .text_color(p.text_muted)
                    .child(self.context_label.clone()),
            )
            .child(div().flex_1());

        // A turn that fails before producing text used to leave the header
        // saying "ready" and an empty assistant bubble in the transcript. Show
        // the reason the sidecar reported instead of hiding it in `AiState`.
        let error_bar = state.error.as_ref().map(|error| {
            div()
                .flex()
                .items_start()
                .gap(px(6.0))
                .px(px(12.0))
                .py(px(6.0))
                .flex_shrink_0()
                .bg(p.danger.opacity(0.12))
                .border_b_1()
                .border_color(p.danger.opacity(0.3))
                .child(div().pt(px(1.0)).child(icon(IconName::TriangleAlert, 11.0, p.danger)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(10.0))
                        .text_color(p.danger)
                        .child(error.clone()),
                )
                .into_any_element()
        });

        let mut rows: Vec<AnyElement> = Vec::new();
        if state.messages.is_empty() {
            rows.push(welcome(p).into_any_element());
        }
        if let Some(notice) = &self.local_notice {
            rows.push(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(5.0))
                    .bg(p.danger.opacity(0.10))
                    .text_size(px(10.5))
                    .text_color(p.danger)
                    .child(notice.clone())
                    .into_any_element(),
            );
        }
        let streaming_id = state
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .map(|message| message.id);
        let mut text_order = 0u64;
        for message in &state.messages {
            let streaming = state.phase == Phase::Busy
                && message.role == Role::Assistant
                && Some(message.id) == streaming_id;
            rows.push(self.render_message(message, streaming, window, cx, &mut text_order));
        }
        if state.phase.is_busy() {
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().text_size(px(12.0)).text_color(p.text_faint).child("…"))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.text_faint)
                            .child(
                                "DSH is working. A proposed write will appear above the composer for confirmation.",
                            ),
                    )
                    .into_any_element(),
            );
            self.scroll.scroll_to_bottom();
        }

        let transcript = div()
            .id("ai-transcript")
            .flex_1()
            .min_h_0()
            .occlude()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .px(px(14.0))
                    .py(px(12.0))
                    .children(rows),
            );

        let mention_options = if self.mention_open {
            self.mention_options(cx)
        } else {
            Vec::new()
        };
        let busy = state.phase.is_busy();
        let working = state.phase.is_working();
        // Keep an unapplied proposal in view above the composer. The same card
        // is in the transcript, but a long reply can leave it scrolled out;
        // an irreversible write must not be hidden behind a scroll position.
        let pending_action = state.messages.iter().rev().find_map(|message| {
            if message.applied {
                return None;
            }
            message
                .action
                .as_ref()
                .map(|action| (message.id, action.clone(), message.failure.clone()))
        });
        let composer = div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .px(px(10.0))
            .py(px(8.0))
            .flex_shrink_0()
            .border_t_1()
            .border_color(p.border)
            .bg(p.panel)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_1().min_w_0().child(self.input.clone()))
                    .child(
                        div()
                            .id("ai-send")
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded(px(5.0))
                            .when(working, |el| el.bg(p.elevated))
                            .when(!working, |el| el.bg(p.accent))
                            .cursor_pointer()
                            .on_mouse_down(
                                gpui_kit::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if !this
                                        .handle()
                                        .map(|handle| handle.state().phase.is_working())
                                        .unwrap_or(false)
                                    {
                                        this.send(cx);
                                    }
                                }),
                            )
                            .child(icon(
                                IconName::Send,
                                12.0,
                                if working { p.text_faint } else { p.bg },
                            ))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(if working { p.text_faint } else { p.bg })
                                    .child("Send"),
                            ),
                    )
                    .when(busy, |el| {
                        el.child(
                            div()
                                .id("ai-cancel")
                                .flex()
                                .items_center()
                                .justify_center()
                                .h(px(28.0))
                                .px(px(8.0))
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(p.border)
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover))
                                .on_mouse_down(
                                    gpui_kit::MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(handle) = this.handle() {
                                            handle.cancel();
                                        }
                                        this.ensure_poll(cx);
                                        cx.notify();
                                    }),
                                )
                                .child(icon(IconName::CircleStop, 12.0, p.warning)),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(9.0))
                    .text_color(p.text_faint)
                    .child(if busy {
                        "Cancel replaces the DSH subprocess; the session log is kept."
                    } else {
                        "Enter to send · BYOK · model requests leave this machine · actions require two clicks"
                    }),
            );

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.panel)
            .child(header)
            .children(settings)
            .child(context_bar)
            .children(error_bar)
            .child(transcript)
            .when(!self.mentions.is_empty(), |el| {
                el.child(self.mention_chips(cx))
            })
            .when(self.mention_open, |el| {
                el.child(self.mention_picker(&mention_options, cx))
            })
            .when_some(question_card, |el, card| el.child(card))
            .when_some(pending_action, |el, (message_id, action, failure)| {
                let armed = self.armed == Some(message_id);
                let color = if failure.is_some() || armed {
                    p.danger
                } else {
                    p.warning
                };
                let label = if armed { "Confirm write" } else { "Review & apply" };
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .px(px(10.0))
                        .py(px(7.0))
                        .flex_shrink_0()
                        .bg(color.opacity(0.09))
                        .border_t_1()
                        .border_color(color.opacity(0.45))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(icon(IconName::TriangleAlert, 12.0, color))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(10.5))
                                        .text_color(color)
                                        .child(format!(
                                            "Awaiting confirmation · {}",
                                            action.summary()
                                        )),
                                )
                                .child(
                                    div()
                                        .id(gpui_kit::SharedString::from(format!(
                                            "ai-pending-action-{message_id}"
                                        )))
                                        .flex()
                                        .items_center()
                                        .h(px(24.0))
                                        .px(px(8.0))
                                        .rounded(px(4.0))
                                        .cursor_pointer()
                                        .bg(color.opacity(0.18))
                                        .on_mouse_down(
                                            gpui_kit::MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if armed {
                                                    let accepted = if let Some(handle) = this.handle() {
                                                        this.workbench
                                                            .update(cx, |workbench, cx| {
                                                                workbench.apply_ai_action_tracked(
                                                                    action.clone(),
                                                                    Some((handle, message_id)),
                                                                    cx,
                                                                )
                                                            })
                                                            .unwrap_or(false)
                                                    } else {
                                                        false
                                                    };
                                                    this.armed =
                                                        if accepted { None } else { Some(message_id) };
                                                } else {
                                                    this.armed = Some(message_id);
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.0))
                                                .text_color(color)
                                                .child(label),
                                        ),
                                ),
                        )
                        .when(armed, |el| {
                            el.child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(p.text_muted)
                                    .child(
                                        "Click again to execute. This write cannot be undone.",
                                    ),
                            )
                        }),
                )
            })
            .child(composer)
            .into_any_element()
    }
}

/// Empty means "use the protocol default"; anything else must be a positive
/// whole number of tokens.
fn parse_limit(text: &str, label: &str) -> Result<u32, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    text.parse::<u32>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| format!("{label} must be a positive whole number of tokens"))
}

fn field_row(label: &'static str, input: Entity<TextBox>, p: cairn_ui::theme::Palette) -> AnyElement {
    // Full width, one field per row: these values are long URLs and model ids,
    // and side-by-side boxes truncate them exactly where they differ.
    div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .w_full()
        .min_w_0()
        .child(div().text_size(px(9.5)).text_color(p.text_faint).child(label))
        .child(input)
        .into_any_element()
}

fn welcome(p: cairn_ui::theme::Palette) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(12.0))
        .rounded(px(7.0))
        .bg(p.elevated)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child("Ask about what you are looking at"),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(p.text_muted)
                .child(
                    "Type @ to attach any in-cluster resource by name (for example @ledger or \
                     @payments/ledger). With nothing attached or selected, the cluster summary \
                     and unhealthy pods are attached.",
                ),
        )
        .child(
            div()
                .text_size(px(10.0))
                .text_color(p.text_faint)
                .child(
                    "The model can propose delete / restart / scale. Nothing runs until you \
                     click Review and then Confirm.",
                ),
        )
        .into_any_element()
}

/// The mention index is "Kind name" (and "namespace/name"). A query with a
/// space is therefore a real search, not the end of the token: every term must
/// match one of the composite forms.
fn mention_matches(kind: &str, name: &str, namespace: &str, query: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let kind = kind.to_ascii_lowercase();
    let namespace = namespace.to_ascii_lowercase();
    let composite = format!("{kind} {name}");
    let namespaced = if namespace.is_empty() {
        name.clone()
    } else {
        format!("{namespace}/{name}")
    };
    match query.split_once('/') {
        Some((ns, name_query)) => namespace.contains(ns) && name.contains(name_query.trim()),
        None => query.split_whitespace().all(|term| {
            name.contains(term)
                || kind.contains(term)
                || namespace.contains(term)
                || composite.contains(term)
                || namespaced.contains(term)
        }),
    }
}

fn mention_query(text: &str) -> Option<String> {
    let at = text.rfind('@')?;
    if at > 0 {
        let previous = text[..at].chars().next_back()?;
        if !previous.is_whitespace() {
            return None;
        }
    }
    let query = &text[at + 1..];
    // Spaces are part of the query: the resource index is "Kind name", so
    // `@Pod api` must keep searching instead of closing the picker.
    if query.contains('\n') {
        return None;
    }
    Some(query.to_string())
}

fn remove_mention_token(text: &str) -> String {
    match text.rfind('@') {
        Some(at) => text[..at].trim_end().to_string(),
        None => text.to_string(),
    }
}

/// A small, dependency-free Markdown surface: paragraphs and fenced code.
/// The model's working notes, kept visually separate from the answer. It is
/// shown while streaming and after the turn: an operator deciding whether to
/// trust a proposal needs to see what the assistant looked at.
fn reasoning_block(text: &str, p: cairn_ui::theme::Palette) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .mb(px(6.0))
        .pl(px(8.0))
        .border_l_2()
        .border_color(p.purple.opacity(0.45))
        .child(
            div()
                .text_size(px(9.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(p.purple)
                .child("REASONING"),
        )
        .child(
            div()
                .id("ai-reasoning")
                .max_h(px(220.0))
                .occlude()
                .overflow_y_scroll()
                .text_size(px(10.5))
                .text_color(p.text_muted)
                .child(text.trim().to_string()),
        )
        .into_any_element()
}

fn prose(text: &str, p: cairn_ui::theme::Palette, streaming: bool) -> AnyElement {
    let parts: Vec<&str> = text.split("```").collect();
    let mut blocks: Vec<AnyElement> = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if index % 2 == 1 {
            let (lang, body) = part.split_once('\n').unwrap_or(("", part));
            if lang.trim().eq_ignore_ascii_case("cairn-action") {
                continue;
            }
            let mut lines: Vec<AnyElement> = Vec::new();
            for line in body.trim_end().lines() {
                lines.push(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .font_family(FONT_MONO)
                        .text_size(px(11.0))
                        .text_color(p.text)
                        .child(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line.to_string()
                        })
                        .into_any_element(),
                );
            }
            blocks.push(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .overflow_hidden()
                    .rounded(px(5.0))
                    .bg(p.bg)
                    .border_1()
                    .border_color(p.border_soft)
                    .p(px(8.0))
                    .children(lines)
                    .into_any_element(),
            );
        } else {
            let clean = part.replace("**", "");
            let mut lines: Vec<AnyElement> = Vec::new();
            for line in clean.trim_matches('\n').lines() {
                if line.trim().is_empty() {
                    lines.push(div().h(px(4.0)).into_any_element());
                } else {
                    lines.push(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12.0))
                            .text_color(p.text)
                            .child(line.to_string())
                            .into_any_element(),
                    );
                }
            }
            if !lines.is_empty() {
                blocks.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(lines)
                        .into_any_element(),
                );
            }
        }
    }
    if streaming {
        blocks.push(
            div()
                .text_size(px(12.0))
                .text_color(p.accent)
                .child("▍")
                .into_any_element(),
        );
    }
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .children(blocks)
        .into_any_element()
}

fn action_card(
    message_id: u64,
    action: &ActionProposal,
    applied: bool,
    failure: Option<&str>,
    armed: bool,
    p: cairn_ui::theme::Palette,
    cx: &mut gpui_kit::Context<AssistantView>,
) -> AnyElement {
    let action = action.clone();
    let failed = failure.is_some();
    let label = if applied {
        "Applied"
    } else if failed {
        "Retry"
    } else if armed {
        "Confirm write"
    } else {
        "Review & apply"
    };
    let color = if applied {
        p.success
    } else if failed || armed {
        p.danger
    } else {
        p.warning
    };
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .mt(px(4.0))
        .p(px(9.0))
        .rounded(px(6.0))
        .bg(color.opacity(0.07))
        .border_1()
        .border_color(color.opacity(0.45))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(icon(IconName::TriangleAlert, 12.0, color))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(color)
                        .child(format!("Proposed · {}", action.summary())),
                )
                .child(badge(
                    if applied {
                        "applied"
                    } else if failed {
                        "failed"
                    } else {
                        "not executed"
                    },
                    if applied {
                        p.success
                    } else if failed {
                        p.danger
                    } else {
                        p.text_faint
                    },
                    None,
                )),
        )
        .when(!action.reason.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child(action.reason.clone()),
            )
        })
        .when_some(failure.map(str::to_string), |el, error| {
            el.child(
                div()
                    .text_size(px(10.0))
                    .text_color(p.danger)
                    .child(format!("API error: {error}")),
            )
        })
        .child(
            div()
                .text_size(px(9.5))
                .text_color(p.text_faint)
                .child(
                    "This is a cluster write in the §6.1 emission sense: it cannot be undone. \
                     Confirm only if the target is right.",
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(gpui_kit::SharedString::from(format!("ai-action-{message_id}")))
                        .flex()
                        .items_center()
                        .h(px(24.0))
                        .px(px(8.0))
                        .rounded(px(4.0))
                        .when(applied, |el| el.bg(p.elevated))
                        .when(!applied, |el| el.bg(color.opacity(0.16)))
                        .when(!applied, |el| el.cursor_pointer())
                        .on_mouse_down(
                            gpui_kit::MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if applied {
                                    return;
                                }
                                // The label the operator clicked is the
                                // authority: "Confirm write" always executes.
                                // Comparing against live state made a second
                                // click arm again after any intervening render.
                                if armed {
                                    let accepted = if let Some(handle) = this.handle() {
                                        this.workbench
                                            .update(cx, |workbench, cx| {
                                                workbench.apply_ai_action_tracked(
                                                    action.clone(),
                                                    Some((handle, message_id)),
                                                    cx,
                                                )
                                            })
                                            .unwrap_or(false)
                                    } else {
                                        false
                                    };
                                    // A preflight refusal keeps the button in
                                    // Confirm state. Resetting it made a real
                                    // refusal look like the two states were
                                    // toggling forever.
                                    this.armed = if accepted { None } else { Some(message_id) };
                                } else {
                                    this.armed = Some(message_id);
                                }
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(if applied { p.text_faint } else { color })
                                .child(label),
                        ),
                )
                .when(!applied && armed, |el| {
                    el.child(
                        div()
                            .text_size(px(9.5))
                            .text_color(p.danger)
                            .child("second click executes"),
                    )
                })
                .when(!applied && !armed, |el| {
                    el.child(
                        div()
                            .text_size(px(9.5))
                            .text_color(p.text_faint)
                            .child("first click arms · the status bar shows simulator or live"),
                    )
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{mention_matches, mention_query, remove_mention_token};

    #[test]
    fn mention_query_only_opens_on_a_word_boundary() {
        assert_eq!(mention_query("@led").as_deref(), Some("led"));
        assert_eq!(
            mention_query("@payments/ledger").as_deref(),
            Some("payments/ledger")
        );
        assert_eq!(mention_query("why @api-7f9c").as_deref(), Some("api-7f9c"));
        assert_eq!(mention_query("mail@example.com"), None);
        assert_eq!(mention_query("@led ").as_deref(), Some("led "));
        assert_eq!(mention_query("@Pod api").as_deref(), Some("Pod api"));
    }

    #[test]
    fn multi_word_queries_match_the_kind_name_index() {
        assert!(mention_matches("Pod", "ledger-1", "payments", "pod ledger"));
        assert!(mention_matches("Pod", "ledger-1", "payments", "ledger pod"));
        assert!(mention_matches("Pod", "ledger-1", "payments", "payments ledger"));
        assert!(mention_matches("Service", "ledger", "payments", "payments/ledger"));
        assert!(!mention_matches("Service", "ledger", "payments", "pod ledger"));
        assert!(!mention_matches("Pod", "ledger-1", "payments", "postgres"));
    }

    #[test]
    fn attaching_removes_only_the_mention_token() {
        assert_eq!(remove_mention_token("why is @led"), "why is");
        assert_eq!(remove_mention_token("@led"), "");
        assert_eq!(remove_mention_token("no mention"), "no mention");
    }
}
