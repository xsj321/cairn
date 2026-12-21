//! The workbench: rail, navigation, panes, inspector surfaces.
//!
//! Layout is Freelens' shape — a rail and a navigator on the left, tabs and a
//! content area on the right, a detail drawer over the content, a status bar
//! under everything — because that shape is what a Kubernetes operator already
//! has in their fingers.
use cairn_ui::theme::px;

use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, AnyView, App, AppContext, Context, Entity, FocusHandle, InteractiveElement,
    IntoElement, KeyBinding, MouseButton, Pixels, Point, Render, SharedString, Window,
    WindowControlArea, actions, div, prelude::*,
};
use gpui_kit::assets::IconName;

use cairn_kube::ClusterHandle;
use cairn_ai::ActionProposal;
use cairn_ui::theme::{
    FONT_MONO, FONT_UI, RAIL_WIDTH, SIDEBAR_WIDTH, STATUSBAR_HEIGHT, TABBAR_HEIGHT, TOPBAR_HEIGHT,
    palette,
};
use cairn_ui::widget::{
    TabItem, dot, icon, icon_button, text_box::TextBox, vdivider,
};

use crate::state::{Tab, TabKind, Workspace, mount_pane};
use crate::views;

actions!(
    cairn,
    [
        TogglePalette,
        CloseTab,
        NextTab,
        PrevTab,
        RefreshCluster,
        FocusSearch,
        ToggleSidebar,
        OpenSettings
    ]
);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Cluster,
    Workloads,
    Config,
    Network,
    Storage,
    Access,
    Extend,
}

impl Section {
    fn label(&self) -> &'static str {
        match self {
            Section::Cluster => "Cluster",
            Section::Workloads => "Workloads",
            Section::Config => "Config",
            Section::Network => "Network",
            Section::Storage => "Storage",
            Section::Access => "Access",
            Section::Extend => "Extend",
        }
    }

    fn icon(&self) -> IconName {
        match self {
            Section::Cluster => IconName::LayoutDashboard,
            Section::Workloads => IconName::Boxes,
            Section::Config => IconName::SlidersHorizontal,
            Section::Network => IconName::Network,
            Section::Storage => IconName::HardDrive,
            Section::Access => IconName::Shield,
            Section::Extend => IconName::Blocks,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    None,
    Cluster,
    Namespace,
    /// Pick a context to open in a *new* session, leaving the current one alone.
    AddSession,
}

pub struct Cairn {
    /// The active session's workspace. Parks live in `sessions`.
    pub workspace: Workspace,
    focus: FocusHandle,
    section: Section,
    sidebar_open: bool,
    palette_input: Entity<TextBox>,
    palette_open: bool,
    palette_index: usize,
    /// Search field shared by the cluster and namespace menus. It is cleared
    /// and focused when a menu opens, so typing filters immediately.
    menu_query: Entity<TextBox>,
    menu: Menu,
    /// Whether the pointer is over the cluster pill; drives the full-name hover.
    cluster_hover: bool,
    detail: Option<Entity<views::detail::DetailView>>,
    /// Width of the drawer, remembered across runs. Dragging the left edge
    /// changes it; the content area takes the space back.
    detail_width: f32,
    /// Mouse-down origin and the width it started from, while a drag is active.
    drawer_drag: Option<(f32, f32)>,
    /// AI dock width, dragged from its left edge and remembered across runs.
    ai_width: f32,
    ai_drag: Option<(f32, f32)>,
    ai_open: bool,
    ai_view: Option<Entity<views::assistant::AssistantView>>,
    /// Horizontal offset of the tab strip, driven by its arrows.
    tab_scroll: gpui_kit::ScrollHandle,
    /// Last tab count the strip laid out, used to schedule one follow-up
    /// repaint so the arrow enabled state can see the new max offset.
    tab_count_seen: usize,
    /// Open tab context menu: window-space position and the tab it targets.
    tab_context: Option<(Point<Pixels>, SharedString)>,
    /// Whether the tab overflow list is open.
    tab_overflow: bool,
    toast: Option<(String, u8, Instant)>,
    last_version: u64,
    /// Last connection-status revision seen, so a connection that succeeds or
    /// fails without moving an object still repaints.
    last_status: u64,
    counter: usize,
    /// Kubeconfig contexts, refreshed whenever the cluster menu opens.
    contexts: Vec<cairn_kube::kubeconfig::KubeContext>,
    /// Every open cluster session, including the active one.
    sessions: Vec<SessionSlot>,
    active_session: usize,
    _ticker: gpui_kit::Task<()>,
}

/// Width of the resource-category rail. It expands to show labels next to the
/// icons and remembers that choice in prefs.
pub fn rail_width() -> f32 {
    if crate::prefs::rail_expanded() {
        148.0
    } else {
        RAIL_WIDTH
    }
}

impl Cairn {
    /// Layout width the open AI drawer takes from the workbench at `viewport`
    /// width. Zero while the drawer floats over the page instead of docking.
    pub fn ai_dock_reserved_width(&self, viewport: f32) -> f32 {
        if self.ai_open {
            ai_drawer_metrics(viewport, self.sidebar_open, self.ai_width).reserved
        } else {
            0.0
        }
    }
}

/// The same brand mark the desktop shortcut and taskbar show, drawn in the
/// titlebar so the header and the taskbar agree.
pub fn brand_icon(size: f32) -> AnyElement {
    let image = std::sync::Arc::new(cairn_ui::theme::brand_image());
    gpui_kit::img(image)
        .w(px(size))
        .h(px(size))
        .rounded(px(size * 0.22))
        .into_any_element()
}

/// Number of workbench windows currently open. The reopen callback uses this
/// to avoid stacking a second window when macOS asks us to reopen while one is
/// already visible (the platform callback can fire on plain dock activation).
pub fn window_count(cx: &App) -> usize {
    cx.windows().len()
}

/// Narrowest width the AI drawer can be dragged to.
const AI_DRAWER_MIN_WIDTH: f32 = crate::prefs::MIN_AI_WIDTH;
/// Widest width the AI drawer can be dragged to.
const AI_DRAWER_MAX_WIDTH: f32 = 720.0;
/// A docked drawer never squeezes the page below this width. Tables and
/// overview cards need roughly this much room before their columns turn into
/// clipped strips of characters.
const AI_DOCKED_MAIN_MIN: f32 = 480.0;
/// While floating over the page the drawer leaves at least this much of the
/// page visible beside it, so it never reads as hiding the whole workbench.
const AI_FLOATING_PEEK: f32 = 160.0;

/// Where the AI drawer sits and how wide it is at the current window size.
#[derive(Clone, Copy, Debug, PartialEq)]
struct AiDrawerMetrics {
    /// Effective width of the drawer in logical pixels.
    width: f32,
    /// Bounds a drag must stay inside at this window size.
    min_width: f32,
    max_width: f32,
    /// True while the drawer is a column of the workbench row and the page
    /// gives up layout width for it; false while it floats over the page.
    docked: bool,
    /// Width taken away from the main content. Zero while floating.
    reserved: f32,
}

/// Fit the AI drawer into the workbench the way an editor fits its secondary
/// side bar: while the window is wide enough the drawer docks and the page
/// reflows next to it, shrinking only down to `AI_DOCKED_MAIN_MIN`. A narrower
/// window cannot give the drawer 300 px and still leave a readable page, so
/// the drawer floats above the right edge of the page instead and the page
/// keeps its layout. In both modes the drawer spans the workbench body below
/// the top bar and above the status bar and is resized by dragging its left
/// edge.
fn ai_drawer_metrics(viewport: f32, sidebar_open: bool, requested: f32) -> AiDrawerMetrics {
    ai_drawer_metrics_for(
        viewport,
        cairn_ui::theme::ui_scale(),
        rail_width(),
        sidebar_open,
        requested,
    )
}

/// Side-effect-free form of `ai_drawer_metrics` with the rail width supplied
/// by the caller, so tests do not depend on the operator's rail preference.
/// `viewport` is GPUI's logical width; every dimension Cairn lays out through
/// `px()` is multiplied by the UI scale, so the comparison happens in that
/// scaled space (an effective viewport of `viewport / ui_scale`).
fn ai_drawer_metrics_for(
    viewport: f32,
    ui_scale: f32,
    rail: f32,
    sidebar_open: bool,
    requested: f32,
) -> AiDrawerMetrics {
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    };
    let viewport = viewport / scale;
    let sidebar = if sidebar_open {
        cairn_ui::theme::SIDEBAR_WIDTH
    } else {
        0.0
    };
    let body = (viewport - rail - sidebar).max(0.0);
    let requested = if requested.is_finite() {
        requested.clamp(AI_DRAWER_MIN_WIDTH, AI_DRAWER_MAX_WIDTH)
    } else {
        crate::prefs::DEFAULT_AI_WIDTH
    };
    let docked_max = (body - AI_DOCKED_MAIN_MIN).min(AI_DRAWER_MAX_WIDTH);
    if docked_max >= AI_DRAWER_MIN_WIDTH {
        let width = requested.min(docked_max);
        return AiDrawerMetrics {
            width,
            min_width: AI_DRAWER_MIN_WIDTH,
            max_width: docked_max,
            docked: true,
            reserved: width,
        };
    }
    let min_width = AI_DRAWER_MIN_WIDTH.min((body - 48.0).max(48.0));
    let max_width = (body - AI_FLOATING_PEEK).max(min_width).min(AI_DRAWER_MAX_WIDTH);
    let width = requested.clamp(min_width.min(max_width), max_width);
    AiDrawerMetrics {
        width,
        min_width,
        max_width,
        docked: false,
        reserved: 0.0,
    }
}

/// Width of the page behind the detail drawer: viewport minus the rail, the
/// sidebar and a docked AI drawer. A floating AI drawer covers part of the
/// page without changing this width.
fn content_area_width(
    viewport: f32,
    sidebar_open: bool,
    ai_open: bool,
    ai_width: f32,
) -> f32 {
    let sidebar = if sidebar_open {
        cairn_ui::theme::SIDEBAR_WIDTH
    } else {
        0.0
    };
    let ai = if ai_open {
        ai_drawer_metrics(viewport, sidebar_open, ai_width).reserved
    } else {
        0.0
    };
    (viewport - rail_width() - sidebar - ai).max(320.0)
}

/// The detail drawer overlays the page instead of taking layout width. It
/// defaults to half of that area and can be dragged all the way to its full
/// width.
fn drawer_width_limits(
    viewport: f32,
    sidebar_open: bool,
    ai_open: bool,
    ai_width: f32,
) -> (f32, f32) {
    let parent = content_area_width(viewport, sidebar_open, ai_open, ai_width);
    (parent * 0.5, parent)
}

/// The drag machinery needs a view to render, but resizing has no ghost: the
/// drawer itself follows the pointer. Zero-sized, so it paints nothing.
struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> AnyElement {
        div().w(px(0.0)).h(px(0.0)).into_any_element()
    }
}

/// One row of the cluster / namespace dropdown.
struct MenuRow {
    label: String,
    detail: Option<String>,
    active: bool,
    icon: IconName,
    action: MenuAction,
}

#[derive(Clone)]
enum MenuAction {
    None,
    Demo,
    Context(String),
    Namespace(Option<String>),
    /// Open this source in a new session instead of replacing the current one.
    NewSession(String),
}

/// One cluster session. Exactly one slot — the active one — has `workspace:
/// None`, because its workspace is mounted in `Cairn::workspace`. Visited
/// sessions keep their parked workspace alive (fibers, watches, tabs) so
/// switching back is instant and lossless. Other kubeconfig contexts appear as
/// lazy sessions with no workspace yet; their cluster worker, fibers and AI
/// handle are created only when the operator first switches to them.
struct SessionSlot {
    title: String,
    workspace: Option<Workspace>,
    lazy: Option<cairn_kube::ClusterSource>,
    detail: Option<Entity<views::detail::DetailView>>,
    ai_view: Option<Entity<views::assistant::AssistantView>>,
    ai_open: bool,
    /// Which navigator group was open in this session, so switching back lands
    /// where the operator left off instead of on another cluster's section.
    section: Section,
    last_version: u64,
    last_status: u64,
}

/// One row of the command palette. Commands open a pane; objects open the pane
/// their kind lives in *and* the detail drawer, so `Ctrl+K` + a name is a
/// complete "go to that thing" gesture.
#[derive(Clone)]
struct PaletteHit {
    icon: IconName,
    label: String,
    hint: String,
    target: PaletteTarget,
}

/// One object that matched a palette query, before the list is trimmed to the
/// eight rows the overlay can show.
struct PaletteCandidate {
    score: u8,
    /// 0 for the active session, 1 for a parked one: ties resolve in favour of
    /// what the operator is already looking at.
    rank: u8,
    /// The context name of the session's cluster. Two sessions on one cluster
    /// share it, which is how a duplicate row is spotted.
    cluster: String,
    uid: String,
    hit: PaletteHit,
}

#[derive(Clone)]
enum PaletteTarget {
    Pane(TabKind),
    /// An object, and the session it lives in. A hit from a parked session is
    /// still a valid destination: activating it switches there first.
    Object {
        uid: String,
        kind: &'static str,
        session: usize,
    },
}

impl Cairn {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Cairn {
        // Which cluster the app opens on is decided once, before any component
        // is loaded. `CAIRN_CONNECT` pins it when set: `auto`/`current` follows
        // kubectl, any other value names a context. Without it the kubeconfig's
        // current context is used, and with no context at all the app starts
        // disconnected — a normal build must never open on simulated objects.
        let discovery = cairn_kube::kubeconfig::discover_report();
        for error in &discovery.errors {
            // The settings page shows these too, but a startup log is what makes
            // "no cluster" diagnosable from a user's `startup.log` alone.
            eprintln!("cairn: kubeconfig: {error}");
        }
        let contexts = discovery.contexts;
        let requested = std::env::var("CAIRN_CONNECT").ok();
        let explicit = requested
            .as_deref()
            .map(str::trim)
            .filter(|spec| !spec.is_empty());
        let current = cairn_kube::kubeconfig::current_context_name()
            .or_else(|| contexts.first().map(|candidate| candidate.name.clone()));
        // `demo` is an escape hatch for screenshots and the live-demo script. It
        // has to be spelled out: nothing reaches the simulator by accident.
        let (source, notice) = match explicit {
            Some(spec) if spec.eq_ignore_ascii_case("demo") => {
                (cairn_kube::ClusterSource::Demo, None)
            }
            _ => {
                let wanted = match explicit {
                    Some(spec)
                        if spec.eq_ignore_ascii_case("auto")
                            || spec.eq_ignore_ascii_case("current") =>
                    {
                        current
                    }
                    Some(spec) => Some(spec.to_string()),
                    None => current,
                };
                let chosen = wanted.and_then(|name| {
                    contexts
                        .iter()
                        .find(|candidate| candidate.name == name)
                        .cloned()
                });
                match chosen {
                    Some(context) => (cairn_kube::ClusterSource::from_context(&context), None),
                    None => (
                        cairn_kube::ClusterSource::None,
                        explicit.map(|spec| {
                            format!(
                                "CAIRN_CONNECT={spec}: no matching kubeconfig context; starting disconnected"
                            )
                        }),
                    ),
                }
            }
        };
        let session_title = source.label();
        // Open every other connectable kubeconfig context as a background
        // session now, so switching clusters later does not pay the
        // credential/discovery/first-sync cost again. Sessions whose context
        // cannot be reached still show up and report their own status; the
        // connection thread gives up after five retries. The simulator is an
        // isolated mode, so it never opens real clusters in the background.
        let lazy_sessions: Vec<SessionSlot> = if matches!(
            source,
            cairn_kube::ClusterSource::Kubeconfig { .. }
        ) {
            contexts
                .iter()
                .filter(|context| context.name != session_title)
                .map(|context| SessionSlot {
                    title: context.name.clone(),
                    workspace: None,
                    lazy: Some(cairn_kube::ClusterSource::from_context(context)),
                    detail: None,
                    ai_view: None,
                    ai_open: false,
                    section: Section::Cluster,
                    last_version: 0,
                    last_status: 0,
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut sessions = vec![SessionSlot {
            title: session_title.clone(),
            workspace: None,
            lazy: None,
            detail: None,
            ai_view: None,
            ai_open: false,
            section: Section::Cluster,
            last_version: 0,
            last_status: 0,
        }];
        sessions.extend(lazy_sessions);
        let workspace = Workspace::new(source);
        let palette_input = cx.new(|cx| TextBox::new("Type a command, resource or object…", cx));
        let menu_query = cx.new(|cx| TextBox::new("Search clusters or namespaces…", cx));

        cx.bind_keys(vec![
            KeyBinding::new("ctrl-k", TogglePalette, None),
            KeyBinding::new("ctrl-p", TogglePalette, None),
            KeyBinding::new("ctrl-w", CloseTab, None),
            KeyBinding::new("ctrl-tab", NextTab, None),
            KeyBinding::new("ctrl-shift-tab", PrevTab, None),
            KeyBinding::new("f5", RefreshCluster, None),
            KeyBinding::new("ctrl-b", ToggleSidebar, None),
            KeyBinding::new("ctrl-,", OpenSettings, None),
        ]);

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        // A single pump: the store is versioned, and the window re-renders only
        // when something actually changed. No per-view subscription to leak.
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(220))
                    .await;
                let alive = this
                    .update(cx, |view, cx| {
                        // Two revisions, because a connection can change state
                        // without any object moving: it can fail, or come up on
                        // an empty cluster.
                        let version = view.workspace.store_version();
                        let status = view
                            .workspace
                            .cluster()
                            .map(|handle| handle.status_rev())
                            .unwrap_or(0);
                        if version != view.last_version || status != view.last_status {
                            view.last_version = version;
                            view.last_status = status;
                            cx.notify();
                        }
                        if let Some((_, _, at)) = &view.toast {
                            if at.elapsed() > Duration::from_secs(4) {
                                view.toast = None;
                                cx.notify();
                            }
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        let mut view = Cairn {
            workspace,
            focus,
            section: Section::Cluster,
            sidebar_open: true,
            palette_input,
            palette_open: false,
            palette_index: 0,
            menu_query,
            menu: Menu::None,
            cluster_hover: false,
            detail: None,
            detail_width: crate::prefs::detail_width(),
            drawer_drag: None,
            ai_width: crate::prefs::ai_width(),
            ai_drag: None,
            ai_open: false,
            ai_view: None,
            tab_scroll: gpui_kit::ScrollHandle::new(),
            tab_count_seen: 0,
            tab_context: None,
            tab_overflow: false,
            toast: None,
            last_version: 0,
            last_status: 0,
            counter: 0,
            contexts,
            sessions,
            active_session: 0,
            _ticker: ticker,
        };
        // The palette owns a list, so it owns the arrow keys and Enter. Wiring
        // these on the field (rather than on the overlay) keeps focus in the
        // input while the selection moves.
        let palette_weak = cx.entity().downgrade();
        view.palette_input.update(cx, |input, _| {
            // Every one of these is dispatched from inside the field's own
            // update, and the field is leased until that returns. Reading or
            // writing it here panics — gpui reports it as a double lease and a
            // panic raised inside the field's dispatch aborts the process
            // instead of unwinding to the window loop. The query therefore
            // travels with the callback and the work happens after the frame.
            let submit = palette_weak.clone();
            input.set_on_submit(Box::new(move |text, window, cx| {
                let query = text.to_string();
                let submit = submit.clone();
                window.defer(cx, move |window, cx| {
                    let _ = submit.update(cx, |this, cx| this.palette_submit(query, window, cx));
                });
            }));
            let up = palette_weak.clone();
            input.set_on_up(Box::new(move |_, cx| {
                let up = up.clone();
                cx.defer(move |cx| {
                    let _ = up.update(cx, |this, cx| this.palette_step(-1, cx));
                });
            }));
            let down = palette_weak.clone();
            input.set_on_down(Box::new(move |_, cx| {
                let down = down.clone();
                cx.defer(move |cx| {
                    let _ = down.update(cx, |this, cx| this.palette_step(1, cx));
                });
            }));
            let changed = palette_weak.clone();
            input.set_on_change(Box::new(move |_, _, cx| {
                let _ = changed.update(cx, |this, cx| {
                    this.palette_index = 0;
                    cx.notify();
                });
            }));
            let cancel = palette_weak;
            input.set_on_cancel(Box::new(move |window, cx| {
                let cancel = cancel.clone();
                window.defer(cx, move |window, cx| {
                    let _ = cancel.update(cx, |this, cx| {
                        this.palette_open = false;
                        this.focus.focus(window, cx);
                        cx.notify();
                    });
                });
            }));
        });
        view.open(TabKind::Overview, window, cx);
        // Debug hook: start with the palette open on a query, so screenshots
        // and the live-demo script can exercise search without synthesising
        // keystrokes. Empty means "leave it closed".
        if let Ok(query) = std::env::var("CAIRN_PALETTE") {
            if !query.trim().is_empty() {
                view.palette_open = true;
                view.palette_input
                    .update(cx, |input, cx| input.set_text(query, cx));
                view.focus_palette(window, cx);
            }
        }
        // Debug hook: open a second session at startup (`demo` or a context
        // name), so the hotbar can be exercised in screenshots.
        if let Ok(spec) = std::env::var("CAIRN_EXTRA_SESSION") {
            let spec = spec.trim().to_string();
            if !spec.is_empty() {
                let source = if spec.eq_ignore_ascii_case("demo") {
                    Some(cairn_kube::ClusterSource::Demo)
                } else {
                    view.contexts
                        .iter()
                        .find(|context| context.name == spec)
                        .map(cairn_kube::ClusterSource::from_context)
                };
                if let Some(source) = source {
                    view.open_session(source, cx);
                    // Optional pane in the *new* session, so a screenshot can
                    // prove that switching carries each session's own tabs.
                    if let Ok(spec) = std::env::var("CAIRN_EXTRA_PANE") {
                        if let Some(kind) = TabKind::parse(&spec) {
                            view.open(kind, window, cx);
                        }
                    }
                    view.switch_session(0, cx);
                }
            }
        }
        // Debug hook: switch to a session after a delay, to exercise the swap
        // in a real window (screenshots, smoke tests).
        if let Ok(index) = std::env::var("CAIRN_SWITCH_SESSION") {
            if let Ok(index) = index.trim().parse::<usize>() {
                let delay = std::env::var("CAIRN_SWITCH_DELAY_MS")
                    .ok()
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .unwrap_or(1500);
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(delay))
                        .await;
                    let _ = this.update(cx, |this, cx| this.switch_session(index, cx));
                })
                .detach();
            }
        }
        // Only an explicit request that matched nothing needs a word: the
        // disconnected state is already visible in the pill and the overview.
        if let Some(message) = notice {
            eprintln!("cairn: {message}");
            view.toast(message, 2, cx);
        }
        if let Ok(pane) = std::env::var("CAIRN_PANE") {
            for kind in pane.split(',').filter_map(TabKind::parse) {
                view.open(kind, window, cx);
            }
        }
        if std::env::var("CAIRN_EXEC_FIRST").is_ok() {
            if let Some(cluster) = view.workspace.cluster() {
                if let Some(pod) = cluster.store().list("Pod", None).into_iter().next() {
                    view.open(
                        TabKind::Terminal {
                            namespace: pod.namespace.clone().unwrap_or_default(),
                            pod: pod.name.clone(),
                        },
                        window,
                        cx,
                    );
                }
            }
        }
        if let Ok(name) = std::env::var("CAIRN_SELECT") {
            if let Some(cluster) = view.workspace.cluster() {
                let kind = std::env::var("CAIRN_SELECT_KIND").unwrap_or_else(|_| "Pod".into());
                let resource = cluster
                    .store()
                    .list(
                        Box::leak(kind.into_boxed_str()),
                        view.workspace.namespace.clone().as_deref(),
                    )
                    .into_iter()
                    .find(|r| r.name.contains(&name));
                if let Some(resource) = resource {
                    view.select(Some(resource.uid.clone()), cx);
                }
            }
        }
        view
    }

    // ---- navigation ------------------------------------------------------

    pub fn toggle_ai(&mut self, cx: &mut Context<Self>) {
        self.ai_open = !self.ai_open;
        cx.notify();
    }

    pub fn close_ai(&mut self, cx: &mut Context<Self>) {
        self.ai_open = false;
        cx.notify();
    }

    pub fn open(&mut self, kind: TabKind, window: &mut Window, cx: &mut Context<Self>) {
        self.open_with_seed(kind, None, None, false, window, cx);
    }

    fn open_with_seed(
        &mut self,
        kind: TabKind,
        seed_target: Option<String>,
        seed_forward: Option<(u16, u16)>,
        seed_auto_start: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::startup::note(format!("open pane {}", kind.key()));
        // The chat renderer is a dock, not a page: opening its manifest panel
        // toggles the Copilot-style right column instead of replacing the
        // operator's current tab.
        if let TabKind::ExtensionPanel { renderer, .. } = &kind {
            if renderer_opens_chat_dock(renderer) {
                self.ai_open = true;
                cx.notify();
                return;
            }
        }
        // A declarative panel's title lives in its manifest, not in the link
        // that opened it: `CAIRN_PANE=panel:ext/id` and a palette entry both
        // arrive with at best the panel id. One lookup keeps the tab strip and
        // the navigator saying the same thing.
        let mut kind = kind;
        if let TabKind::ExtensionPanel {
            extension,
            panel,
            title,
            ..
        } = &mut kind
        {
            if let Some(declared) = self
                .workspace
                .extensions
                .specs
                .iter()
                .find(|spec| &spec.manifest.name == extension)
                .and_then(|spec| spec.manifest.panels.iter().find(|p| &p.id == panel))
            {
                *title = declared.title.clone();
            }
        }
        // Keep the navigator in step with what was opened, the way an IDE does.
        self.section = match &kind {
            TabKind::Overview
            | TabKind::Events
            | TabKind::Resources {
                kind: "Node" | "Namespace",
                ..
            } => Section::Cluster,
            TabKind::Resources { kind, .. } => match *kind {
                "ConfigMap" | "Secret" | "HorizontalPodAutoscaler" => Section::Config,
                "Service" | "Ingress" | "EndpointSlice" => Section::Network,
                "PersistentVolumeClaim" | "PersistentVolume" | "StorageClass" => Section::Storage,
                "ServiceAccount" | "Role" | "ClusterRole" | "RoleBinding" => Section::Access,
                _ => Section::Workloads,
            },
            TabKind::Helm | TabKind::Catalog | TabKind::Composition | TabKind::Extensions => {
                Section::Extend
            }
            TabKind::PortForwards => Section::Network,
            TabKind::Create => self.section,
            TabKind::ExtensionPanel { .. } => Section::Extend,
            _ => self.section,
        };
        let key = kind.key();
        // A seeded auto-start forward opens its own pane/fiber even if another
        // port-forward tab is already open; its target and ports are part of
        // the new pane's configuration, and each tunnel owns its own inverse.
        if !seed_auto_start {
            if let Some(index) = self.workspace.has_tab(&key) {
                self.workspace.active = Some(self.workspace.tabs[index].id.clone());
                cx.notify();
                return;
            }
        }
        let weak = cx.entity().downgrade();
        // This constructor runs while the workbench entity is leased (at
        // startup, before it is even inserted). Hand the coeffects down as
        // owned values instead of letting a pane read back into its parent:
        // that read is a double-lease panic, and a panic in dispatch aborts.
        let seed = views::PaneSeed {
            cluster: self.workspace.cluster(),
            namespace: self.workspace.namespace.clone(),
            target: seed_target,
            forward_local: seed_forward.map(|(local, _)| local),
            forward_remote: seed_forward.map(|(_, remote)| remote),
            forward_auto_start: seed_auto_start,
        };
        let view = views::create(&kind, seed, weak, self.workspace.ctx.clone(), window, cx);
        self.push_tab(kind, view, cx);
    }

    /// Add an already-built pane as a tab and retire it with the workspace.
    fn push_tab(&mut self, kind: TabKind, view: gpui_kit::AnyView, cx: &mut Context<Self>) {
        let key = kind.key();
        self.counter += 1;
        let id = format!("pane-{}-{}", self.counter, key.replace(':', "-"));
        let fiber = mount_pane(&self.workspace, &id);
        let title = kind.title();
        let pinned = matches!(kind, TabKind::Overview);
        self.workspace.tabs.push(Tab {
            id: id.clone(),
            kind,
            title,
            view,
            fiber,
            pinned,
        });
        self.workspace.active = Some(id);
        cx.notify();
    }

    /// A session that has never shown a pane lands on the cluster overview
    /// instead of an empty workbench. A session with remembered tabs is left
    /// exactly where the operator left it.
    fn ensure_default_tab(&mut self, cx: &mut Context<Self>) {
        if !self.workspace.tabs.is_empty() {
            return;
        }
        crate::startup::note("open pane overview (default for empty session)");
        self.section = Section::Cluster;
        let weak = cx.entity().downgrade();
        let view = views::overview(weak, self.workspace.ctx.clone(), cx);
        self.push_tab(TabKind::Overview, view, cx);
    }

    pub fn close(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.workspace.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        if self.workspace.tabs[index].pinned {
            return;
        }
        let tab = self.workspace.tabs.remove(index);
        if let Some(fiber) = tab.fiber {
            // Closing a pane is an unload: everything it installed is reverted.
            fiber.retire();
        }
        if self.workspace.active.as_deref() == Some(id) {
            self.workspace.active = self
                .workspace
                .tabs
                .get(index.saturating_sub(0).min(self.workspace.tabs.len().saturating_sub(1)))
                .map(|t| t.id.clone());
        }
        cx.notify();
    }

    pub fn select(&mut self, uid: Option<String>, cx: &mut Context<Self>) {
        match uid {
            Some(uid) => {
                let weak = cx.entity().downgrade();
                let ctx = self.workspace.ctx.clone();
                let view = cx.new(|cx| views::detail::DetailView::new(weak, ctx, uid, cx));
                self.detail = Some(view);
            }
            None => self.detail = None,
        }
        cx.notify();
    }

    pub fn toast(&mut self, message: impl Into<String>, level: u8, cx: &mut Context<Self>) {
        self.toast = Some((message.into(), level, Instant::now()));
        cx.notify();
    }

    /// Mount another session. Nothing is torn down: the outgoing workspace is
    /// parked with its fibers, tabs, drawer and assistant intact, and the
    /// incoming one resumes exactly where it was.
    fn switch_session(&mut self, index: usize, cx: &mut Context<Self>) {
        if index == self.active_session || index >= self.sessions.len() {
            return;
        }
        let incoming = match self.sessions[index].workspace.take() {
            Some(workspace) => workspace,
            None => match self.sessions[index].lazy.take() {
                Some(source) => {
                    crate::startup::note(format!("mount session {}", source.label()));
                    Workspace::new(source)
                }
                None => return,
            },
        };
        let outgoing = std::mem::replace(&mut self.workspace, incoming);

        let old = self.active_session;
        let old_detail = self.detail.take();
        let old_ai = self.ai_view.take();
        self.sessions[old].workspace = Some(outgoing);
        self.sessions[old].lazy = None;
        self.sessions[old].last_version = self.last_version;
        self.sessions[old].last_status = self.last_status;
        self.sessions[old].detail = old_detail;
        self.sessions[old].ai_view = old_ai;
        self.sessions[old].ai_open = self.ai_open;
        self.sessions[old].section = self.section;

        self.last_version = self.sessions[index].last_version;
        self.last_status = self.sessions[index].last_status;
        self.detail = self.sessions[index].detail.take();
        self.ai_view = self.sessions[index].ai_view.take();
        self.ai_open = self.sessions[index].ai_open;
        self.section = self.sessions[index].section;
        self.sessions[index].lazy = None;
        self.active_session = index;
        self.menu = Menu::None;
        self.ensure_default_tab(cx);
        cx.notify();
    }

    /// Session chips are the only place a cluster is named, so two sessions on
    /// the same context must not read as one. Append an ordinal only when the
    /// base name is already taken.
    fn unique_session_title(&self, base: &str, skip_active: bool) -> String {
        let existing: Vec<String> = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(index, _)| !(skip_active && *index == self.active_session))
            .map(|(_, slot)| slot.title.clone())
            .collect();
        dedupe_session_title(&existing, base)
    }

    /// Open a cluster in its own session, next to whatever is already open.
    fn open_session(&mut self, source: cairn_kube::ClusterSource, cx: &mut Context<Self>) {
        let title = self.unique_session_title(&source.label(), false);
        self.sessions.push(SessionSlot {
            title,
            workspace: None,
            lazy: Some(source),
            detail: None,
            ai_view: None,
            ai_open: false,
            section: Section::Cluster,
            last_version: 0,
            last_status: 0,
        });
        let index = self.sessions.len() - 1;
        self.switch_session(index, cx);
        cx.notify();
    }

    fn close_session(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.sessions.len() <= 1 || index >= self.sessions.len() {
            return;
        }
        if index == self.active_session {
            let next = if index + 1 < self.sessions.len() {
                index + 1
            } else {
                index - 1
            };
            self.switch_session(next, cx);
        }
        let mut slot = self.sessions.remove(index);
        if index < self.active_session {
            self.active_session -= 1;
        }
        if let Some(mut workspace) = slot.workspace.take() {
            // Closing a session is an unload: every pane, watch and extension
            // it installed is reverted before the context goes away.
            workspace.shutdown();
        }
        cx.notify();
    }

    /// Point the metrics provider at a Prometheus endpoint, or let it discover
    /// one. Only the prometheus entry changes; the cluster, the panes and the
    /// extensions keep running.
    pub fn set_prometheus_settings(
        &mut self,
        url: Option<String>,
        auto: bool,
        cx: &mut Context<Self>,
    ) {
        crate::startup::note(format!(
            "metrics provider: {} (auto discovery {})",
            url.as_deref().unwrap_or("built-in"),
            if auto { "on" } else { "off" }
        ));
        self.workspace.set_prometheus_settings(url, auto);
        cx.notify();
    }

    /// Pin or unpin an extension panel on the hotbar. UI preference only: the
    /// extension keeps running, and the tab it would open is still available
    /// under Extend.
    pub fn set_panel_pinned(&mut self, key: &str, pinned: bool, cx: &mut Context<Self>) {
        crate::prefs::set_panel_pinned(key, pinned);
        cx.notify();
    }

    /// Switch the cluster component's configuration. The loader rebuilds the
    /// fiber, every pane reacts, and nothing else in the process is disturbed.
    pub fn connect(&mut self, source: cairn_kube::ClusterSource, cx: &mut Context<Self>) {
        let label = source.label();
        crate::startup::note(format!("connect to {label}"));
        self.workspace.set_cluster_source(source);
        let title = self.unique_session_title(&label, true);
        self.sessions[self.active_session].title = title;
        // Reconnecting a session that has never shown a pane lands on the
        // overview; a session with open tabs keeps its remembered page.
        self.ensure_default_tab(cx);
        // The connection is started on a worker, so the handle exists before it
        // knows anything. Report what it is doing right now rather than
        // claiming success the first request has not earned yet.
        let message = match self.workspace.cluster() {
            Some(handle) => {
                let status = handle.status();
                match (status.connected, status.error) {
                    (_, Some(error)) => (format!("{label}: {error}"), 2),
                    (true, None) => (format!("connected to {label}"), 1),
                    (false, None) => (format!("connecting to {label}…"), 1),
                }
            }
            None => match self.workspace.cluster_failure() {
                Some(error) => (format!("{label}: {error}"), 2),
                None => (format!("connected to {label}"), 1),
            },
        };
        self.toast(message.0, message.1, cx);
        self.last_version = 0;
        self.last_status = 0;
        cx.notify();
    }

    pub fn cluster(&self) -> Option<ClusterHandle> {
        self.workspace.cluster()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.workspace.runtime.refresh_all();
        self.last_version = 0;
        cx.notify();
    }

    /// The drawer and its resize handle. The handle is a sibling of the view,
    /// not part of it: the drag mutates `Cairn`, and nesting it in the detail
    /// view would make the two entities borrow each other during dispatch.
    fn drawer(
        &self,
        detail: Entity<views::detail::DetailView>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let viewport = f32::from(window.viewport_size().width);
        let (min_width, max_width) = drawer_width_limits(
            viewport,
            self.sidebar_open,
            self.ai_open,
            self.ai_width,
        );
        let parent =
            content_area_width(viewport, self.sidebar_open, self.ai_open, self.ai_width);
        let default_width = parent * 0.5;
        let width = if self.detail_width <= 0.0 {
            default_width
        } else {
            self.detail_width
        }
        .clamp(min_width, max_width);
        let handle = div()
            .id("drawer-resize")
            .absolute()
            .left(px(-4.0))
            .top(px(0.0))
            .w(px(12.0))
            .h_full()
            // Without a background the strip is not hit-testable, so the
            // mouse-down fell through to the drawer text and started a text
            // selection while the splitter moved.
            .occlude()
            .bg(p.panel)
            .cursor(gpui_kit::CursorStyle::ResizeLeftRight)
            .hover(|style| style.bg(p.accent_soft))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    // Focus elsewhere so a text selection made by the same
                    // press does not leave the OS selection popup over the
                    // splitter while it is being dragged.
                    window.focus(&this.focus, cx);
                    let viewport = f32::from(window.viewport_size().width);
                    let parent = content_area_width(
                        viewport,
                        this.sidebar_open,
                        this.ai_open,
                        this.ai_width,
                    );
                    let (min_width, max_width) = drawer_width_limits(
                        viewport,
                        this.sidebar_open,
                        this.ai_open,
                        this.ai_width,
                    );
                    let current = if this.detail_width <= 0.0 {
                        parent * 0.5
                    } else {
                        this.detail_width
                    }
                    .clamp(min_width, max_width);
                    this.drawer_drag =
                        Some((f32::from(event.position.x), current));
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.drawer_drag.take().is_some() && this.detail_width > 0.0 {
                        crate::prefs::set_detail_width(this.detail_width);
                    }
                    cx.notify();
                }),
            )
            .on_drag(0.0f32, |_, _, _, cx| cx.new(|_| DragGhost))
            .on_drag_move::<f32>(
                cx.listener(|this, event: &gpui_kit::DragMoveEvent<f32>, window, cx| {
                    let Some((origin, start)) = this.drawer_drag else {
                        return;
                    };
                    // Dragging the left edge right makes the drawer narrower,
                    // so the delta is inverted.
                    let delta = origin - f32::from(event.event.position.x);
                    let (min, max) = drawer_width_limits(
                        f32::from(window.viewport_size().width),
                        this.sidebar_open,
                        this.ai_open,
                        this.ai_width,
                    );
                    let next = (start + delta).clamp(min, max);
                    if (next - this.detail_width).abs() > 0.5 {
                        this.detail_width = next;
                        // Persist while dragging: the pointer is usually over
                        // the drawer or content when released, so the handle
                        // itself does not receive that mouse-up event.
                        crate::prefs::set_detail_width(next);
                        cx.notify();
                    }
                }),
            );

        div()
            .id("detail-drawer")
            .absolute()
            .top(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .occlude()
            .flex()
            .flex_col()
            .w(px(width))
            .h_full()
            .child(views::detail::panel(detail, cx))
            // Last and absolute: the strip straddles the border, painting over
            // the first pixels of the drawer but never taking layout space.
            .child(handle)
            .into_any_element()
    }

    /// The object currently open in the detail drawer, if any. The assistant
    /// panel attaches this object's YAML to the prompt.
    pub fn selected_uid(&self, cx: &App) -> Option<String> {
        self.detail
            .as_ref()
            .map(|detail| detail.read(cx).uid().to_string())
    }

    /// Check that a proposal still refers to the exact cluster object it was
    /// captured against. A cluster switch, delete+recreate (new UID) or any
    /// object update (new resourceVersion) makes the confirmation stale.
    fn action_binding_problem(
        action: &ActionProposal,
        info: &cairn_kube::ClusterInfo,
        resource: &cairn_kube::object::Resource,
    ) -> Option<String> {
        let Some(binding) = action.binding.as_ref() else {
            return Some("proposal is not bound to a cluster state".into());
        };
        if binding.cluster != info.identity() {
            return Some("proposal was created against a different cluster".into());
        }
        if binding.uid.is_empty() || binding.uid != resource.uid {
            return Some("target object was replaced or no longer exists".into());
        }
        if let Some(expected) = binding.resource_version.as_deref() {
            let current = resource
                .raw
                .get("metadata")
                .and_then(|metadata| metadata.get("resourceVersion"))
                .and_then(|version| version.as_str());
            if current != Some(expected) {
                return Some("target object changed since the proposal was created".into());
            }
        }
        None
    }

    /// Execute a mutation the model proposed. The operator has already
    /// confirmed it in the panel; this function only validates and dispatches.
    ///
    /// On a live cluster this is a real `DELETE` / merge-patch: an emission in
    /// the paper's §6.1 sense, not an undoable effect. On the simulator it
    /// mutates the in-memory store and says so.
    pub fn apply_ai_action(&mut self, action: ActionProposal, cx: &mut Context<Self>) -> bool {
        self.apply_ai_action_tracked(action, None, cx)
    }

    /// Same, but reports the outcome back to the AI message that proposed it.
    /// A live write is marked `applied` only after the API server accepts it;
    /// a rejection marks the card failed instead of leaving a false success.
    pub fn apply_ai_action_tracked(
        &mut self,
        action: ActionProposal,
        tracked: Option<(cairn_ai::AiHandle, u64)>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Err(error) = action.validate() {
            self.toast(format!("refused: {error}"), 2, cx);
            return false;
        }
        let Some(cluster) = self.workspace.cluster() else {
            self.toast("no cluster attached", 2, cx);
            return false;
        };
        let Some(resource) = cluster.store().get_by(
            &action.resource,
            action.namespace.as_deref(),
            &action.name,
        ) else {
            self.toast(
                format!(
                    "{} {}{} is not in the current store",
                    action.resource,
                    action
                        .namespace
                        .as_deref()
                        .map(|ns| format!("{ns}/"))
                        .unwrap_or_default(),
                    action.name
                ),
                2,
                cx,
            );
            return false;
        };
        let Some(api) = cairn_kube::api::api_for(resource.kind) else {
            self.toast(format!("no API path for {}", resource.kind), 2, cx);
            return false;
        };
        if api.namespaced && resource.namespace.is_none() {
            self.toast(
                format!("{} needs a namespace; refusing an ambiguous write", resource.kind),
                2,
                cx,
            );
            return false;
        }
        if let Some(reason) = Self::action_binding_problem(&action, &cluster.info(), &resource) {
            if let Some((handle, message_id)) = &tracked {
                handle.mark_failed(*message_id, reason.clone());
            }
            self.toast(format!("refused: {reason}"), 2, cx);
            return false;
        }
        let path = format!(
            "{}/{}",
            api.path(resource.namespace.as_deref()),
            resource.name
        );
        let uid = resource.uid.clone();
        let label = action.summary();
        let store = cluster.store();
        let action_name = action.action.to_ascii_lowercase();

        match action_name.as_str() {
            "delete" => {
                if let Some(client) = cluster.client() {
                    let weak = cx.entity().downgrade();
                    let tracked = tracked.clone();
                    cx.spawn(async move |_, cx| {
                        let result = cx
                            .background_executor()
                            .spawn(async move { client.delete(&path) })
                            .await;
                        if let Some((handle, message_id)) = &tracked {
                            match &result {
                                Ok(()) => handle.mark_applied(*message_id),
                                Err(error) => {
                                    handle.mark_failed(*message_id, error.to_string())
                                }
                            }
                        }
                        let _ = weak.update(cx, |this, cx| match result {
                            Ok(()) => {
                                this.toast(format!("{label} · deleted"), 1, cx);
                                this.select(None, cx);
                            }
                            Err(error) => {
                                this.toast(format!("delete failed: {error}"), 2, cx)
                            }
                        });
                    })
                    .detach();
                } else {
                    store.remove(&uid);
                    if let Some((handle, message_id)) = &tracked {
                        handle.mark_applied(*message_id);
                    }
                    self.toast(format!("{label} · applied to the simulator"), 1, cx);
                }
            }
            "restart" => {
                let now = cairn_kube::object::rfc3339_now();
                if let Some(client) = cluster.client() {
                    let weak = cx.entity().downgrade();
                    let tracked = tracked.clone();
                    cx.spawn(async move |_, cx| {
                        let patch = serde_json::json!({
                            "spec": {"template": {"metadata": {"annotations": {
                                "kubectl.kubernetes.io/restartedAt": now
                            }}}}
                        });
                        let result = cx
                            .background_executor()
                            .spawn(async move { client.merge_patch(&path, &patch) })
                            .await;
                        if let Some((handle, message_id)) = &tracked {
                            match &result {
                                Ok(_) => handle.mark_applied(*message_id),
                                Err(error) => {
                                    handle.mark_failed(*message_id, error.to_string())
                                }
                            }
                        }
                        let _ = weak.update(cx, |this, cx| match result {
                            Ok(_) => this.toast(format!("{label} · rollout restarted"), 1, cx),
                            Err(error) => {
                                this.toast(format!("restart failed: {error}"), 2, cx)
                            }
                        });
                    })
                    .detach();
                } else if let Some(resource) = store.get(&uid) {
                    let mut value = resource.raw.as_ref().clone();
                    value["spec"]["template"]["metadata"]["annotations"]
                        ["kubectl.kubernetes.io/restartedAt"] = serde_json::json!(now);
                    if let Some(next) = cairn_kube::object::Resource::parse(resource.kind, value) {
                        store.upsert(next);
                    }
                    if let Some((handle, message_id)) = &tracked {
                        handle.mark_applied(*message_id);
                    }
                    self.toast(format!("{label} · applied to the simulator"), 1, cx);
                }
            }
            "scale" => {
                let target = action.replicas.unwrap_or(1);
                let scale_path = format!("{path}/scale");
                if let Some(client) = cluster.client() {
                    let weak = cx.entity().downgrade();
                    let tracked = tracked.clone();
                    cx.spawn(async move |_, cx| {
                        let patch = serde_json::json!({"spec": {"replicas": target}});
                        let result = cx
                            .background_executor()
                            .spawn(async move { client.merge_patch(&scale_path, &patch) })
                            .await;
                        if let Some((handle, message_id)) = &tracked {
                            match &result {
                                Ok(_) => handle.mark_applied(*message_id),
                                Err(error) => {
                                    handle.mark_failed(*message_id, error.to_string())
                                }
                            }
                        }
                        let _ = weak.update(cx, |this, cx| match result {
                            Ok(_) => this.toast(format!("{label}"), 1, cx),
                            Err(error) => this.toast(format!("scale failed: {error}"), 2, cx),
                        });
                    })
                    .detach();
                } else if let Some(resource) = store.get(&uid) {
                    let mut value = resource.raw.as_ref().clone();
                    value["spec"]["replicas"] = serde_json::json!(target);
                    value["status"]["replicas"] = serde_json::json!(target);
                    value["status"]["readyReplicas"] = serde_json::json!(target);
                    value["status"]["availableReplicas"] = serde_json::json!(target);
                    if let Some(next) = cairn_kube::object::Resource::parse(resource.kind, value) {
                        store.upsert(next);
                    }
                    if let Some((handle, message_id)) = &tracked {
                        handle.mark_applied(*message_id);
                    }
                    self.toast(format!("{label} · applied to the simulator"), 1, cx);
                }
            }
            other => {
                self.toast(format!("unsupported action `{other}`"), 2, cx);
                return false;
            }
        }
        self.last_version = 0;
        true
    }

    // ---- sections --------------------------------------------------------

    fn base_nav_items(&self) -> Vec<(IconName, &'static str, TabKind)> {
        match self.section {
            Section::Cluster => vec![
                (IconName::Gauge, "Overview", TabKind::Overview),
                (IconName::Server, "Nodes", TabKind::Resources { kind: "Node", namespace: None }),
                (IconName::Folder, "Namespaces", TabKind::Resources { kind: "Namespace", namespace: None }),
                (IconName::Bell, "Events", TabKind::Events),
            ],
            Section::Workloads => vec![
                (IconName::Box, "Pods", TabKind::Resources { kind: "Pod", namespace: None }),
                (IconName::Layers, "Deployments", TabKind::Resources { kind: "Deployment", namespace: None }),
                (IconName::Database, "Stateful Sets", TabKind::Resources { kind: "StatefulSet", namespace: None }),
                (IconName::Server, "Daemon Sets", TabKind::Resources { kind: "DaemonSet", namespace: None }),
                (IconName::Copy, "Replica Sets", TabKind::Resources { kind: "ReplicaSet", namespace: None }),
                (IconName::Play, "Jobs", TabKind::Resources { kind: "Job", namespace: None }),
                (IconName::Clock, "Cron Jobs", TabKind::Resources { kind: "CronJob", namespace: None }),
            ],
            Section::Config => vec![
                (IconName::FileText, "Config Maps", TabKind::Resources { kind: "ConfigMap", namespace: None }),
                (IconName::KeyRound, "Secrets", TabKind::Resources { kind: "Secret", namespace: None }),
                (IconName::Gauge, "Autoscalers", TabKind::Resources { kind: "HorizontalPodAutoscaler", namespace: None }),
            ],
            Section::Network => vec![
                (IconName::Network, "Services", TabKind::Resources { kind: "Service", namespace: None }),
                (IconName::Globe, "Ingresses", TabKind::Resources { kind: "Ingress", namespace: None }),
                (IconName::GitBranch, "Endpoint Slices", TabKind::Resources { kind: "EndpointSlice", namespace: None }),
                (IconName::PlugZap, "Port forwards", TabKind::PortForwards),
            ],
            Section::Storage => vec![
                (IconName::HardDrive, "Claims", TabKind::Resources { kind: "PersistentVolumeClaim", namespace: None }),
                (IconName::Database, "Volumes", TabKind::Resources { kind: "PersistentVolume", namespace: None }),
                (IconName::Layers, "Storage Classes", TabKind::Resources { kind: "StorageClass", namespace: None }),
            ],
            Section::Access => vec![
                (IconName::Users, "Service Accounts", TabKind::Resources { kind: "ServiceAccount", namespace: None }),
                (IconName::KeyRound, "Roles", TabKind::Resources { kind: "Role", namespace: None }),
                (IconName::Shield, "Cluster Roles", TabKind::Resources { kind: "ClusterRole", namespace: None }),
                (IconName::GitBranch, "Role Bindings", TabKind::Resources { kind: "RoleBinding", namespace: None }),
            ],
            Section::Extend => vec![
                (IconName::Package, "Helm", TabKind::Helm),
                (IconName::Blocks, "Catalog", TabKind::Catalog),
                (IconName::Workflow, "Composition", TabKind::Composition),
                (IconName::Blocks, "Extensions", TabKind::Extensions),
            ],
        }
    }

    /// Navigator entries for the current section. Extension panels are appended
    /// under Extend; the renderer is resolved by `views::create`, so the
    /// navigator never names a vendor.
    fn nav_items(&self) -> Vec<(IconName, String, TabKind)> {
        let mut items: Vec<(IconName, String, TabKind)> = self
            .base_nav_items()
            .into_iter()
            .map(|(icon_name, label, kind)| (icon_name, label.to_string(), kind))
            .collect();
        if self.section == Section::Extend {
            for panel in self.workspace.panels().into_iter().filter(|p| p.enabled) {
                let icon = panel_icon(&panel.panel.icon);
                let title = panel.panel.title.clone();
                let renderer = panel.panel.renderer_id().to_string();
                items.push((
                    icon,
                    title.clone(),
                    TabKind::ExtensionPanel {
                        extension: panel.extension,
                        panel: panel.panel.id,
                        title,
                        renderer,
                    },
                ));
            }
        }
        items
    }

    // ---- palette ---------------------------------------------------------

    fn palette_items(&self) -> Vec<(IconName, String, TabKind)> {
        let mut items = vec![
            (IconName::Gauge, "Cluster overview".to_string(), TabKind::Overview),
            (IconName::Blocks, "Catalog".to_string(), TabKind::Catalog),
            (IconName::Package, "Helm releases".to_string(), TabKind::Helm),
            (IconName::Workflow, "Composition".to_string(), TabKind::Composition),
            (IconName::Settings, "Settings".to_string(), TabKind::Settings),
            (IconName::Bell, "Events".to_string(), TabKind::Events),
            (IconName::FilePlus, "New resource (YAML)".to_string(), TabKind::Create),
            (IconName::PlugZap, "Port forwards".to_string(), TabKind::PortForwards),
        ];
        for kind in [
            "Pod", "Deployment", "StatefulSet", "DaemonSet", "Service", "Ingress", "ConfigMap",
            "Secret", "Node", "Namespace", "PersistentVolumeClaim", "Event",
        ] {
            items.push((
                IconName::Box,
                crate::state::plural(kind),
                TabKind::Resources { kind, namespace: None },
            ));
        }
        // Anything else this cluster serves (custom resources).
        for kind in cairn_kube::api::discovered_kinds() {
            items.push((
                IconName::Box,
                crate::state::plural(kind),
                TabKind::Resources { kind, namespace: None },
            ));
        }
        for panel in self.workspace.panels().into_iter().filter(|p| p.enabled) {
            let icon = panel_icon(&panel.panel.icon);
            let title = panel.panel.title.clone();
            let renderer = panel.panel.renderer_id().to_string();
            items.push((
                icon,
                title.clone(),
                TabKind::ExtensionPanel {
                    extension: panel.extension,
                    panel: panel.panel.id,
                    title,
                    renderer,
                },
            ));
        }
        items
    }

    /// Every session that has a live store, with its chip title and the
    /// identity of the cluster behind it. The palette searches all of them,
    /// because "where is that deployment" should not depend on which cluster tab
    /// happens to be in front. Two sessions on the same context share one
    /// identity, which is how a duplicate row is recognised.
    fn palette_stores(&self) -> Vec<(usize, String, String, std::sync::Arc<cairn_kube::Store>)> {
        let mut stores = Vec::with_capacity(self.sessions.len());
        for (index, slot) in self.sessions.iter().enumerate() {
            let cluster = if index == self.active_session {
                self.workspace.cluster()
            } else {
                slot.workspace
                    .as_ref()
                    .and_then(|workspace| workspace.cluster())
            };
            if let Some(cluster) = cluster {
                stores.push((
                    index,
                    slot.title.clone(),
                    cluster.info().name.clone(),
                    cluster.store(),
                ));
            }
        }
        stores
    }

    /// Commands first, then objects from every session's live store. One
    /// character is still a command search; object matching starts at two so
    /// that typing does not scan every object in every cluster on the first
    /// keystroke.
    fn palette_hits(&self, query: &str) -> Vec<PaletteHit> {
        let q = query.trim().to_lowercase();
        let mut hits: Vec<PaletteHit> = self
            .palette_items()
            .into_iter()
            .map(|(icon, label, kind)| PaletteHit {
                icon,
                label,
                hint: "Go to".to_string(),
                target: PaletteTarget::Pane(kind),
            })
            .filter(|hit| q.is_empty() || hit.label.to_lowercase().contains(&q))
            .collect();

        if q.chars().count() < 2 {
            return hits;
        }
        let mut objects: Vec<PaletteCandidate> = Vec::new();
        // With more than one session open, every hit says which one it lives in
        // — including the current one, so the list reads as a map rather than a
        // mix of labelled and unlabelled rows.
        let multi_session = self.sessions.len() > 1;
        for (session, title, cluster, store) in self.palette_stores() {
            let active = session == self.active_session;
            for resource in store.list_all() {
                let namespace = resource.namespace.clone().unwrap_or_default();
                let Some(score) = palette_match_score(
                    &resource.name,
                    resource.kind,
                    &namespace,
                    &resource.labels,
                    &q,
                ) else {
                    continue;
                };
                let where_ = if namespace.is_empty() {
                    resource.kind.to_string()
                } else {
                    format!("{} · {}", resource.kind, namespace)
                };
                let hint = if multi_session {
                    format!("{where_} · {title}")
                } else {
                    where_
                };
                objects.push(PaletteCandidate {
                    score,
                    // The active session wins ties, so typing a name never makes
                    // the operator jump away from the cluster in front of them
                    // unless the object really is elsewhere.
                    rank: if active { 0 } else { 1 },
                    cluster: cluster.clone(),
                    uid: resource.uid.clone(),
                    hit: PaletteHit {
                        icon: icon_for_kind(resource.kind),
                        label: resource.name.clone(),
                        hint,
                        target: PaletteTarget::Object {
                            uid: resource.uid.clone(),
                            kind: resource.kind,
                            session,
                        },
                    },
                });
            }
        }
        objects.sort_by(|a, b| {
            a.score
                .cmp(&b.score)
                .then_with(|| a.rank.cmp(&b.rank))
                .then_with(|| a.hit.label.to_lowercase().cmp(&b.hit.label.to_lowercase()))
        });
        // Eight object slots, and no single session may take more than four:
        // eight matches from the tab in front is a worse answer than four from
        // it plus four from the cluster the operator forgot was open. Leftover
        // matches top the list up when the other sessions have nothing to say.
        const SLOTS: usize = 8;
        const PER_SESSION: usize = 4;
        let mut seen: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        let mut per_session: std::collections::HashMap<usize, usize> =
            std::collections::HashMap::new();
        let mut picked: Vec<PaletteHit> = Vec::new();
        let mut leftovers: Vec<PaletteHit> = Vec::new();
        for candidate in objects {
            // The same cluster opened twice holds the same object twice: one
            // answer, not two. Keying on (cluster, uid) and not uid alone keeps
            // two *different* clusters that happen to name an object alike.
            if !seen.insert((candidate.cluster, candidate.uid)) {
                continue;
            }
            let session = match &candidate.hit.target {
                PaletteTarget::Object { session, .. } => *session,
                PaletteTarget::Pane(_) => 0,
            };
            let used = per_session.entry(session).or_insert(0);
            if *used < PER_SESSION && picked.len() < SLOTS {
                *used += 1;
                picked.push(candidate.hit);
            } else {
                leftovers.push(candidate.hit);
            }
        }
        for hit in leftovers {
            if picked.len() >= SLOTS {
                break;
            }
            picked.push(hit);
        }
        hits.extend(picked);
        hits
    }

    /// Focus the palette field. Without this, opening the palette left focus on
    /// the workbench and every keystroke went to the shortcut handler instead
    /// of the search box.
    fn focus_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.palette_input.read(cx).focus().clone();
        handle.focus(window, cx);
    }

    fn palette_step(&mut self, delta: isize, cx: &mut Context<Self>) {        let query = self.palette_input.read(cx).text().to_string();
        // The list shows at most ten rows; keep the selection inside them so
        // Enter never picks a row the operator cannot see.
        let len = self.palette_hits(&query).len().min(10);
        self.palette_index = if len == 0 {
            0
        } else {
            let current = self.palette_index.min(len - 1) as isize;
            (current + delta).clamp(0, len as isize - 1) as usize
        };
        cx.notify();
    }

    fn palette_submit(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let hits = self.palette_hits(&query);
        if hits.is_empty() {
            return;
        }
        let index = self.palette_index.min(hits.len() - 1);
        if let Some(hit) = hits.into_iter().nth(index) {
            self.activate_palette_hit(hit, window, cx);
        }
    }

    fn activate_palette_hit(
        &mut self,
        hit: PaletteHit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette_open = false;
        self.focus.focus(window, cx);
        match hit.target {
            PaletteTarget::Pane(kind) => self.open(kind, window, cx),
            PaletteTarget::Object {
                uid,
                kind,
                session,
            } => {
                // A hit from another session is a complete gesture: land in that
                // session, show the list the object belongs to, open the drawer.
                if session != self.active_session {
                    self.switch_session(session, cx);
                }
                self.open(TabKind::Resources { kind, namespace: None }, window, cx);
                self.select(Some(uid), cx);
            }
        }
    }
}

pub(crate) fn panel_icon(name: &str) -> IconName {
    match name {
        "bot" => IconName::Bot,
        "message" | "chat" => IconName::BotMessageSquare,
        _ => IconName::Blocks,
    }
}

/// Whether a panel renderer is the host's right-hand chat dock rather than a
/// regular tab. Any extension that declares `cairn.chat` gets the dock, so a
/// pinned AI panel lands where the operator expects the assistant.
fn renderer_opens_chat_dock(renderer: &str) -> bool {
    renderer == "cairn.chat"
}

/// Resolve a pinned preference key (`extension/panel`) to the live manifest
/// entry that should appear on the hotbar. Disabled extensions and stale keys
/// are skipped instead of rendering a dead chip.
fn find_pinned_panel<'a>(
    key: &str,
    panels: &'a [cairn_ext::PanelEntry],
) -> Option<&'a cairn_ext::PanelEntry> {
    let (extension, panel_id) = key.split_once('/')?;
    panels
        .iter()
        .find(|p| p.enabled && p.extension == extension && p.panel.id == panel_id)
}

/// What the status bar shows as the version: the application version compiled
/// into this build. The store's object revision counter is a repaint pump, not
/// a version number, and must never be presented as one.
fn app_version_label() -> String {
    format!("v{}", env!("CARGO_PKG_VERSION"))
}

/// Give a session a title that is unique among the ones already open. Two
/// connections to the same context must be distinguishable in the hotbar.
fn dedupe_session_title(existing: &[String], base: &str) -> String {
    if !existing.iter().any(|title| title == base) {
        return base.to_string();
    }
    let mut ordinal = 2;
    loop {
        let candidate = format!("{base} ({ordinal})");
        if !existing.iter().any(|title| title == &candidate) {
            return candidate;
        }
        ordinal += 1;
    }
}

/// How well one object matches a palette query. Lower scores sort first;/// `None` means it does not match at all. Kept pure so the ranking can be
/// tested without a window.
fn palette_match_score(
    name: &str,
    kind: &str,
    namespace: &str,
    labels: &std::collections::BTreeMap<String, String>,
    query: &str,
) -> Option<u8> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return None;
    }
    let name = name.to_lowercase();
    let kind_lower = kind.to_lowercase();
    let plural = crate::state::plural(kind).to_lowercase();
    if name == query {
        return Some(0);
    }
    if name.starts_with(&query) {
        return Some(1);
    }
    if name.contains(&query) {
        return Some(2);
    }
    // A kind can be typed by its name, its plural, or the same short alias the
    // sidebar accepts (`svc`, `deploy`, `cm`).
    let alias_matches = crate::state::canonical_kind(&query)
        .map(|canonical| canonical == kind)
        .unwrap_or(false);
    if kind_lower == query || plural == query || alias_matches {
        return Some(3);
    }
    if kind_lower.contains(&query) || plural.contains(&query) {
        return Some(4);
    }
    if !namespace.is_empty() && namespace.to_lowercase().contains(&query) {
        return Some(5);
    }
    if labels.iter().any(|(key, value)| {
        key.to_lowercase().contains(&query) || value.to_lowercase().contains(&query)
    }) {
        return Some(6);
    }
    None
}

/// The icon a resource kind wears in lists, tabs and search results.
fn icon_for_kind(kind: &str) -> IconName {    match kind {
        "Pod" => IconName::Box,
        "Deployment" => IconName::Layers,
        "StatefulSet" => IconName::Database,
        "DaemonSet" => IconName::Server,
        "ReplicaSet" => IconName::Copy,
        "Job" | "CronJob" => IconName::Play,
        "Service" => IconName::Network,
        "Ingress" => IconName::Globe,
        "ConfigMap" => IconName::FileText,
        "Secret" => IconName::KeyRound,
        "Node" => IconName::Server,
        "Namespace" => IconName::Folder,
        "Event" => IconName::Bell,
        "PersistentVolumeClaim" | "PersistentVolume" => IconName::HardDrive,
        "ServiceAccount" | "Role" | "ClusterRole" | "RoleBinding" => IconName::Shield,
        "HorizontalPodAutoscaler" => IconName::Gauge,
        _ => IconName::Box,
    }
}

impl Render for Cairn {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::env::var("CAIRN_DEBUG").is_ok() {
            eprintln!(
                "debug: bounds={:?} viewport={:?} scale={:?}",
                window.bounds(),
                window.viewport_size(),
                window.scale_factor()
            );
        }
        // Auto UI scale follows the logical display height, so moving the
        // window onto a 4K or 1080p display re-scales the workbench without a
        // restart. An explicit setting is left alone.
        if crate::prefs::ui_scale() <= 0.0 {
            let logical_height = window
                .display(cx)
                .map(|display| f32::from(display.bounds().size.height))
                .unwrap_or_else(|| f32::from(window.viewport_size().height));
            let auto = cairn_ui::theme::auto_scale_for_height(logical_height);
            if (cairn_ui::theme::ui_scale() - auto).abs() > 0.001 {
                cairn_ui::theme::set_ui_scale(auto);
            }
        }
        let p = palette(cx);
        let cluster = self.workspace.cluster();
        let info = cluster.as_ref().map(|c| c.info().clone());
        let status = self.workspace.connection_status().unwrap_or_default();
        let ns_label = self.workspace.namespace_label();
        let ai_open = self.ai_open;
        let viewport_width = f32::from(window.viewport_size().width);
        let ai_metrics = ai_drawer_metrics(viewport_width, self.sidebar_open, self.ai_width);
        let toast = self
            .toast
            .clone()
            .filter(|(_, _, at)| at.elapsed() < std::time::Duration::from_secs(4));

        // The window owns its size: `viewport_size()` is already in logical
        // pixels and GPUI applies the display scale when it lays out and draws.
        // Dividing by scale_factor a second time (the old high-DPI workaround)
        // shrank the whole workbench to 1/scale of the window. Filling the
        // parent instead keeps the chrome correct at any size and any DPI, and
        // lets the layout engine reflow after a resize/maximize even when no
        // view was marked dirty.
        div()
            .relative()
            .flex()
            .items_start()
            .justify_start()
            .size_full()
            .bg(p.bg)
            .font_family(FONT_UI)
            .text_color(p.text)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .bg(p.bg)
                    .text_color(p.text)
                    .font_family(FONT_UI)
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|this, _: &TogglePalette, window, cx| {
                        this.palette_open = !this.palette_open;
                        this.palette_index = 0;
                        if this.palette_open {
                            this.palette_input.update(cx, |input, cx| input.set_text("", cx));
                            this.focus_palette(window, cx);
                        } else {
                            this.focus.focus(window, cx);
                        }
                        cx.notify();
                    }))
                    .on_action(cx.listener(|this, _: &CloseTab, _, cx| {
                        if let Some(active) = this.workspace.active.clone() {
                            this.close(&active, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &NextTab, _, cx| {
                        if let Some(active) = &this.workspace.active {
                            if let Some(index) = this.workspace.tabs.iter().position(|t| &t.id == active) {
                                let next = (index + 1) % this.workspace.tabs.len().max(1);
                                this.workspace.active = this.workspace.tabs.get(next).map(|t| t.id.clone());
                                cx.notify();
                            }
                        }
                    }))
                    .on_action(cx.listener(|this, _: &PrevTab, _, cx| {
                        if let Some(active) = &this.workspace.active {
                            if let Some(index) = this.workspace.tabs.iter().position(|t| &t.id == active) {
                                let prev = index.saturating_sub(1);
                                this.workspace.active = this.workspace.tabs.get(prev).map(|t| t.id.clone());
                                cx.notify();
                            }
                        }
                    }))
                    .on_action(cx.listener(|this, _: &RefreshCluster, _, cx| this.refresh(cx)))
                    .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                        this.open(TabKind::Settings, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                        this.sidebar_open = !this.sidebar_open;
                        cx.notify();
                    }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    // The topbar is painted after this, not above it in layout:
                    // its popovers have to be able to overflow the content.
                    .pt(px(TOPBAR_HEIGHT))
                    .child(self.rail(cx))
                    .when(self.sidebar_open, |el| el.child(self.sidebar(cx)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(self.session_bar(cx))
                            .child(self.tabstrip(cx))
                            .child(
                                div()
                                    .relative()
                                    .flex()
                                    .flex_row()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .overflow_hidden()
                                    .child(self.content(window, cx))
                                    .when_some(self.detail.clone(), |el, detail| {
                                        el.child(self.drawer(detail, window, cx))
                                    })
                                    // A floating AI drawer lives inside the
                                    // content box, so it covers only the page
                                    // below the session bar and tab strip.
                                    .when(ai_open && !ai_metrics.docked, |el| {
                                        el.child(self.ai_dock(window, cx))
                                    }),
                            ),
                    )
                    .when(ai_open && ai_metrics.docked, |el| {
                        el.child(self.ai_dock(window, cx))
                    }),
            )
                    .child(self.statusbar(cx))
                    // Absolute and last, so the cluster and namespace menus it
                    // hosts paint over the workbench. Doing this with
                    // `deferred` painted correctly but crashed the release
                    // build the moment a menu was dismissed by a rebuild.
                    .child(
                        div()
                            .absolute()
                            .top(px(0.0))
                            .left(px(0.0))
                            .right(px(0.0))
                            .child(self.topbar(
                                info.as_ref(),
                                &ns_label,
                                status,
                                viewport_width,
                                cx,
                            )),
                    )
                    .when_some(self.tab_context_menu(cx), |el, menu| el.child(menu))
                    .when(self.palette_open, |el| el.child(self.palette(window, cx))),
            )
            .when_some(toast, |el, (message, level, _)| {
                el.child(
                    div()
                        .absolute()
                        .bottom(px(46.0))
                        .left(px(0.0))
                        .right(px(0.0))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .max_w(px(560.0))
                                .px(px(14.0))
                                .py(px(8.0))
                                .rounded(px(6.0))
                                .bg(p.elevated)
                                .border_1()
                                .border_color(if level >= 2 { p.danger } else { p.success })
                                .text_size(px(11.0))
                                .text_color(p.text)
                                .child(message),
                        ),
                )
            })
    }
}

// ---- the chrome ------------------------------------------------------------

impl Cairn {
    fn topbar(
        &self,
        info: Option<&cairn_kube::ClusterInfo>,
        namespace_label: &str,
        status: cairn_kube::ConnectionStatus,
        viewport: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let connected = status.connected && info.is_some();
        // A handle that exists but has neither connected nor failed is still
        // trying: the first pass is on a worker, and calling that "disconnected"
        // would be wrong for as long as a slow cluster takes to answer.
        let connecting = info.is_some() && status.is_connecting();
        let name = info.map(|i| i.name.clone()).unwrap_or_else(|| "disconnected".into());
        let alias = crate::prefs::cluster_alias(&name);
        let display_name = alias.clone().unwrap_or_else(|| name.clone());
        let server = info.map(|i| i.server.clone()).unwrap_or_default();
        let namespace = namespace_label.to_string();
        // The header has to fit every control without overlapping at narrow
        // widths. Shed the least important pieces first: the server URL, then
        // the brand wordmark, then the palette and settings buttons; the
        // cluster, namespace and AI controls always stay reachable.
        // Every header control is drawn through `px()`, which multiplies by the
        // UI scale, so breakpoints compare against the effective width in
        // those same units.
        let ui_scale = cairn_ui::theme::ui_scale();
        let logical_viewport = viewport / if ui_scale > 0.0 { ui_scale } else { 1.0 };
        let show_server = logical_viewport >= 1080.0;
        let brand_wordmark = logical_viewport >= 940.0;
        let show_header_tools = logical_viewport >= 760.0;
        let cluster_max_width = if logical_viewport < 1000.0 { 180.0 } else { 280.0 };
        let namespace_max_width = if logical_viewport < 1000.0 {
            120.0
        } else if logical_viewport < 1120.0 {
            160.0
        } else if logical_viewport < 1280.0 {
            240.0
        } else {
            360.0
        };

        // The whole header is the drag surface; every interactive child below
        // occludes it so the OS hit test lands on the control instead of
        // HTCAPTION. Without that a titlebar button would only drag the window.
        div()
            .window_control_area(WindowControlArea::Drag)
            .flex()
            .flex_row()
            .items_center()
            .h(px(TOPBAR_HEIGHT))
            .flex_shrink_0()
            // AppKit always draws the traffic lights in the top-left, even
            // when the titlebar is transparent, and GPUI exposes no API to
            // hide them. On macOS start the brand mark past their standard
            // width; on other platforms the native chrome is already gone
            // and the usual inset is enough.
            .pl(px(if cfg!(target_os = "macos") { 76.0 } else { 12.0 }))
            .pr(px(12.0))
            .gap(px(10.0))
            .bg(p.panel)
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .when(brand_wordmark, |el| el.w(px(if self.sidebar_open {
                        SIDEBAR_WIDTH - 14.0
                    } else {
                        132.0
                    })))
                    .child(brand_icon(22.0))
                    .when(brand_wordmark, |el| el.child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Cairn"),
                    )),
            )
            .child(div().flex_1().min_w(px(8.0)))
            // Centre group: cluster, server, namespace. Aligned as one cluster
            // of controls with uniform spacing rather than scattered pills.
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .child(
                                div()
                                    .id("cluster-pill")
                            .occlude()
                            .relative()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .h(px(28.0))
                            .max_w(px(cluster_max_width))
                            .min_w_0()
                            .px(px(9.0))
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if this.cluster_hover != *hovered {
                                    this.cluster_hover = *hovered;
                                    cx.notify();
                                }
                            }))
                            .rounded(px(6.0))
                            .bg(p.elevated)
                            .border_1()
                            .border_color(p.border)
                            .cursor_pointer()
                            .hover(|s| s.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                let next = if this.menu == Menu::Cluster { Menu::None } else { Menu::Cluster };
                                if next == Menu::Cluster {
                                    this.contexts = cairn_kube::kubeconfig::discover();
                                }
                                this.open_menu(next, window, cx);
                            }))
                            .child(dot(
                                if connected {
                                    p.success
                                } else if connecting {
                                    p.warning
                                } else {
                                    p.danger
                                },
                                7.0,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .child(display_name.clone()),
                            )
                            .when(!status.sync.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(8.5))
                                        .text_color(p.text_faint)
                                        .child(status.sync.clone()),
                                )
                            })
                            .when_some(info, |el, info| {
                                // The one thing a demo must never do is look like a real
                                // connection. Say which source is feeding every pane.
                                let demo = info.provider == "demo";
                                el.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(3.0))
                                        .bg(if demo { p.warning } else { p.success })
                                        .child(
                                            div()
                                                .text_size(px(8.5))
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(gpui_kit::rgb(0x0b0e13))
                                                .child(if demo { "DEMO" } else { "LIVE" }),
                                        ),
                                )
                            })
                            .child(icon(IconName::ChevronDown, 12.0, p.text_faint))
                            .when(self.cluster_hover && self.menu != Menu::Cluster, |el| {
                                el.child(
                                    div()
                                        .id("cluster-full-name")
                                        .absolute()
                                        .top(px(32.0))
                                        .left(px(0.0))
                                        .px(px(8.0))
                                        .py(px(5.0))
                                        .rounded(px(5.0))
                                        .bg(p.elevated)
                                        .border_1()
                                        .border_color(p.border)
                                        .text_size(px(11.0))
                                        .text_color(p.text)
                                        .whitespace_nowrap()
                                        .occlude()
                                        .child(name.clone()),
                                )
                            }),
                    )
                    // Anchored to the pill it belongs to, painted above the
                    // workbench: `deferred` is what stops the content below from
                    // drawing over the open menu.
                    .when(self.menu == Menu::Cluster, |el| {
                        el.child(self.menu_overlay(cx))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(10.5))
                    .font_family(FONT_MONO)
                    .text_color(p.text_faint)
                    .when(!show_server, |el| el.hidden())
                    .child(server),
            )
            .child(
                div()
                    .flex()
                    .child(
                        div()
                            .id("namespace-pill")
                            .occlude()
                            .relative()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .h(px(30.0))
                            .px(px(11.0))
                            .min_w_0()
                            .rounded(px(7.0))
                            .bg(p.accent_soft)
                            .border_1()
                            .border_color(p.accent)
                            .cursor_pointer()
                            .hover(|s| s.border_color(p.accent).bg(p.hover))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                let next = if this.menu == Menu::Namespace { Menu::None } else { Menu::Namespace };
                                this.open_menu(next, window, cx);
                            }))
                            .child(icon(IconName::Folder, 13.0, p.accent))
                            .child(
                                div()
                                    .min_w_0()
                                    .max_w(px(namespace_max_width))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(namespace),
                            )
                            .child(icon(IconName::ChevronDown, 12.0, p.accent))
                            .when(self.menu == Menu::Namespace, |el| {
                                el.child(self.menu_overlay(cx))
                            }),
                    ),
            ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("ai-toggle")
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    // A muted single-colour bot glyph was easy to miss among
                    // the other header buttons. A gradient sparkle pill is
                    // unmistakable in both the idle and open states.
                    .w(px(34.0))
                    .h(px(26.0))
                    .flex_shrink_0()
                    .gap(px(3.0))
                    .rounded(px(13.0))
                    .bg(gpui_kit::linear_gradient(
                        135.0,
                        gpui_kit::linear_color_stop(gpui_kit::Rgba::from(gpui_kit::rgb(0x4c8dff)), 0.0),
                        gpui_kit::linear_color_stop(gpui_kit::Rgba::from(gpui_kit::rgb(0xa371f7)), 1.0),
                    ))
                    .when(self.ai_open, |el| el.border_1().border_color(p.accent))
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle_ai(cx)),
                    )
                    .child(icon(
                        IconName::Sparkles,
                        14.0,
                        gpui_kit::rgb(0xffffff),
                    ))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(gpui_kit::rgb(0xffffff))
                            .child("AI"),
                    ),
            )
            .when(show_header_tools, |el| el.child(icon_button(
                "palette-open",
                IconName::Search,
                "Command palette",
                p.text_muted,
                cx.listener(|this, _, window, cx| {
                    this.palette_open = true;
                    this.palette_index = 0;
                    this.palette_input.update(cx, |input, cx| input.set_text("", cx));
                    this.focus_palette(window, cx);
                    cx.notify();
                }),
            )))
            .when(show_header_tools, |el| el.child(icon_button(
                "settings-open",
                IconName::Settings,
                "Settings",
                p.text_muted,
                cx.listener(|this, _, window, cx| this.open(TabKind::Settings, window, cx)),
            )))
            // Custom window controls: on Windows and Linux the native
            // titlebar is hidden, so these are the only way to minimise,
            // zoom and close. macOS already draws its traffic lights at the
            // top-left, so a second set here would duplicate them.
            .when(!cfg!(target_os = "macos"), |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .ml(px(4.0))
                        .child(
                            div()
                                .id("win-min")
                                .occlude()
                                .window_control_area(WindowControlArea::Min)
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(30.0))
                                .h(px(26.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover))
                                .on_click(|_, window, _| window.minimize_window())
                                .child(icon(IconName::Minus, 13.0, p.text_muted)),
                        )
                        .child(
                            div()
                                .id("win-max")
                                .occlude()
                                .window_control_area(WindowControlArea::Max)
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(30.0))
                                .h(px(26.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover))
                                .on_click(|_, window, _| window.zoom_window())
                                .child(icon(IconName::Square, 12.0, p.text_muted)),
                        )
                        .child(
                            div()
                                .id("win-close")
                                .occlude()
                                .window_control_area(WindowControlArea::Close)
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(30.0))
                                .h(px(26.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(p.danger))
                                .on_click(|_, window, _| window.remove_window())
                                .child(icon(IconName::X, 14.0, p.text_muted)),
                        ),
                )
            })
    }

    /// Open a topbar menu with a clean search field focused. Switching menus
    /// must not leave the previous query filtering the new one.
    fn open_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = menu;
        if menu != Menu::None {
            self.menu_query.update(cx, |input, cx| input.set_text("", cx));
            let focus = self.menu_query.read(cx).focus().clone();
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn menu_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {        let p = palette(cx);
        let current = self.workspace.cluster().map(|c| c.info().clone());

        let query = self.menu_query.read(cx).text().trim().to_lowercase();
        let matches = |label: &str, detail: Option<&str>| {
            query.is_empty()
                || label.to_lowercase().contains(&query)
                || detail
                    .map(|detail| detail.to_lowercase().contains(&query))
                    .unwrap_or(false)
        };
        // The cluster menu is a real switch, not a link to Settings: it lists
        // every context this machine has and connects to the one you pick.
        let mut rows: Vec<MenuRow> = match self.menu {
            Menu::Cluster => {
                let mut rows = Vec::new();
                if matches("cairn-demo", Some("simulated cluster · in memory")) {
                    rows.push(MenuRow {
                        label: "cairn-demo".into(),
                        detail: Some("simulated cluster · in memory".into()),
                        active: current
                            .as_ref()
                            .map(|info| info.provider == "demo")
                            .unwrap_or(false),
                        icon: IconName::Play,
                        action: MenuAction::Demo,
                    });
                }
                for context in &self.contexts {
                    let alias = crate::prefs::cluster_alias(&context.name);
                    let label = alias.clone().unwrap_or_else(|| context.name.clone());
                    let detail = if alias.is_some() {
                        format!("{} · {}", context.name, context.server)
                    } else {
                        context.server.clone()
                    };
                    if !matches(&label, Some(&detail)) {
                        continue;
                    }
                    rows.push(MenuRow {
                        label,
                        detail: Some(detail),
                        active: current
                            .as_ref()
                            .map(|info| info.name == context.name)
                            .unwrap_or(false),
                        icon: IconName::Server,
                        action: MenuAction::Context(context.name.clone()),
                    });
                }
                rows
            }
            Menu::AddSession => {
                let mut rows = Vec::new();
                if matches("cairn-demo", Some("simulated cluster · in memory")) {
                    rows.push(MenuRow {
                        label: "cairn-demo".into(),
                        detail: Some("simulated cluster · in memory".into()),
                        active: false,
                        icon: IconName::Play,
                        action: MenuAction::NewSession("demo".into()),
                    });
                }
                for context in &self.contexts {
                    let alias = crate::prefs::cluster_alias(&context.name);
                    let label = alias.clone().unwrap_or_else(|| context.name.clone());
                    let detail = if alias.is_some() {
                        format!("{} · {}", context.name, context.server)
                    } else {
                        context.server.clone()
                    };
                    if !matches(&label, Some(&detail)) {
                        continue;
                    }
                    rows.push(MenuRow {
                        label,
                        detail: Some(detail),
                        active: false,
                        icon: IconName::Server,
                        action: MenuAction::NewSession(context.name.clone()),
                    });
                }
                rows
            }
            Menu::Namespace => {
                let mut rows = Vec::new();
                if query.is_empty() {
                    rows.push(MenuRow {
                        label: "All namespaces".into(),
                        detail: None,
                        active: self.workspace.namespaces.is_empty(),
                        icon: IconName::Folder,
                        action: MenuAction::Namespace(None),
                    });
                }
                if let Some(cluster) = self.workspace.cluster() {
                    for ns in cluster.store().namespaces() {
                        if !matches(&ns, None) {
                            continue;
                        }
                        rows.push(MenuRow {
                            label: ns.clone(),
                            detail: None,
                            active: self.workspace.namespaces.contains(&ns),
                            icon: IconName::Folder,
                            action: MenuAction::Namespace(Some(ns)),
                        });
                    }
                }
                rows
            }
            Menu::None => Vec::new(),
        };
        if rows.is_empty() {
            let label = if self.contexts.is_empty() && self.menu != Menu::Namespace {
                "No kubeconfig contexts found".to_string()
            } else {
                "No matches".to_string()
            };
            let detail = if label.starts_with("No kubeconfig") {
                Some("set KUBECONFIG or add a file in Settings".to_string())
            } else {
                None
            };
            rows.push(MenuRow {
                label,
                detail,
                active: false,
                icon: IconName::Search,
                action: MenuAction::None,
            });
        }
        div()
            .id("menu-overlay")
            .occlude()
            .absolute()
            // Relative to the pill that opened it: the wrapper around each pill
            // is the containing block, so the menu drops from the button the
            // operator clicked instead of floating at a fixed offset.
            .top(px(34.0))
            .when(
                self.menu == Menu::Namespace || self.menu == Menu::AddSession,
                |el| el.right(px(0.0)),
            )
            .when(
                self.menu != Menu::Namespace && self.menu != Menu::AddSession,
                |el| el.left(px(0.0)),
            )
            .w(px(360.0))
            .rounded(px(8.0))
            .bg(p.elevated)
            .border_1()
            .border_color(p.border)
            .p(px(5.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = Menu::None;
                cx.notify();
            }))
            .child(
                div()
                    .px(px(3.0))
                    .pb(px(4.0))
                    .child(self.menu_query.clone()),
            )
            .child(
                div()
                    .id("menu-list")
                    .occlude()
                    .max_h(px(340.0))
                    .overflow_y_scroll()
                    .children(rows.into_iter().enumerate().map(|(index, row)| {
                        let MenuRow {
                            label,
                            detail,
                            active,
                            icon: row_icon,
                            action,
                        } = row;
                        let action_for_click = action.clone();
                        div()
                            .id(SharedString::from(format!("mi-{index}")))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .h(px(30.0))
                            .px(px(8.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .when(active, |el| el.bg(p.accent_soft))
                            .hover(|s| s.bg(p.hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    // Multi-select is the point of this menu:
                                    // a namespace row toggles and the menu stays
                                    // open. Everything else is one-shot.
                                    let keep_open =
                                        matches!(&action_for_click, MenuAction::Namespace(_));
                                    if !keep_open {
                                        this.menu = Menu::None;
                                    }
                                    match action_for_click.clone() {
                                        MenuAction::None => {}
                                        MenuAction::Namespace(namespace) => {
                                            let mut selected = this.workspace.namespaces.clone();
                                            match namespace {
                                                None => selected.clear(),
                                                Some(ns) => {
                                                    if !selected.remove(&ns) {
                                                        selected.insert(ns);
                                                    }
                                                }
                                            }
                                            this.workspace.set_namespaces(selected);
                                        }
                                        MenuAction::NewSession(name) => {
                                            cx.on_next_frame(window, move |this, window, cx| {
                                                this.open_session_by_name(name, window, cx);
                                            });
                                        }
                                        source @ (MenuAction::Demo
                                        | MenuAction::Context(_)) => {
                                            let weak = cx.entity().downgrade();
                                            cx.defer(move |cx| {
                                                let _ = weak.update(cx, |this, cx| {
                                                    this.connect_from_menu(source, cx);
                                                });
                                            });
                                        }
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .min_w_0()
                                    .flex_1()
                                    .child(icon(row_icon, 12.0, p.text_muted))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .min_w_0()
                                            .truncate()
                                            .child(label),
                                    ),
                            )
                            .when_some(detail, |el, detail| {
                                el.child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(p.text_faint)
                                        .max_w(px(150.0))
                                        .truncate()
                                        .child(detail),
                                )
                            })
                            .when(active, |el| {
                                el.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.accent)
                                        .child("\u{2713}"),
                                )
                            })
                    })),
            )
    }

    /// Apply the two menu actions that change which cluster is connected.
    ///
    /// Kept out of the row's handler because they replace the mounted
    /// workspace: every pane is retired, including the menu that dispatched the
    /// click. Doing that inside the dispatch crashed release builds (a silent
    /// access violation, no panic, no log line), so it runs after the frame.
    fn connect_from_menu(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        match action {
            MenuAction::Demo => self.connect(cairn_kube::ClusterSource::Demo, cx),
            MenuAction::Context(name) => {
                if self
                    .workspace
                    .cluster()
                    .map(|cluster| cluster.info().name == name)
                    .unwrap_or(false)
                {
                    return;
                }
                if let Some(index) = self
                    .sessions
                    .iter()
                    .position(|slot| {
                        slot.title == name && (slot.workspace.is_some() || slot.lazy.is_some())
                    })
                {
                    self.switch_session(index, cx);
                    return;
                }
                let found = cairn_kube::kubeconfig::discover()
                    .into_iter()
                    .find(|candidate| candidate.name == name);
                match found {
                    Some(context) => {
                        self.toast(format!("connecting to {name}\u{2026}"), 1, cx);
                        self.connect(cairn_kube::ClusterSource::from_context(&context), cx);
                    }
                    None => self.toast(
                        format!("context {name} is no longer available"),
                        2,
                        cx,
                    ),
                }
            }
            _ => {}
        }
    }

    /// Open a session from the `+` menu, by context name.
    fn open_session_by_name(
        &mut self,
        name: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = if name.eq_ignore_ascii_case("demo") {
            Some(cairn_kube::ClusterSource::Demo)
        } else {
            cairn_kube::kubeconfig::discover()
                .into_iter()
                .find(|candidate| candidate.name == name)
                .map(|context| cairn_kube::ClusterSource::from_context(&context))
        };
        match source {
            Some(source) => self.open_session(source, cx),
            None => self.toast(format!("context {name} is no longer available"), 2, cx),
        }
    }

    fn rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let expanded = crate::prefs::rail_expanded();
        let sections = [
            Section::Cluster,
            Section::Workloads,
            Section::Config,
            Section::Network,
            Section::Storage,
            Section::Access,
            Section::Extend,
        ];
        div()
            .id("section-rail")
            .occlude()
            .flex()
            .flex_col()
            .items_center()
            .w(px(rail_width()))
            .h_full()
            .flex_shrink_0()
            .py(px(8.0))
            .px(px(6.0))
            .gap(px(2.0))
            .bg(p.bg)
            .border_r_1()
            .border_color(p.border)
            .children(sections.into_iter().map(|section| {
                let active = self.section == section;
                div()
                    .id(SharedString::from(format!("rail-{}", section.label())))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_start()
                    .gap(px(9.0))
                    .w_full()
                    .h(px(36.0))
                    .when(expanded, |el| el.px(px(10.0)))
                    .when(!expanded, |el| el.justify_center())
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .when(active, |el| el.bg(p.accent_soft).text_color(p.text))
                    .when(!active, |el| el.hover(|s| s.bg(p.hover)))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        this.section = section;
                        cx.notify();
                    }))
                    .child(icon(
                        section.icon(),
                        16.0,
                        if active { p.accent } else { p.text_faint },
                    ))
                    .when(expanded, |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(if active { p.text } else { p.text_muted })
                                .child(section.label()),
                        )
                    })
            }))
            .child(div().flex_1())
            .child(
                div()
                    .id("rail-toggle")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .w_full()
                    .h(px(32.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                        crate::prefs::set_rail_expanded(!crate::prefs::rail_expanded());
                        cx.notify();
                    }))
                    .child(icon(
                        if expanded { IconName::ChevronLeft } else { IconName::ChevronRight },
                        14.0,
                        p.text_faint,
                    ))
                    .when(expanded, |el| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(p.text_faint)
                                .child("Collapse"),
                        )
                    }),
            )
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let store = self.workspace.cluster().map(|c| c.store());
        let active_key = self
            .workspace
            .active_tab()
            .map(|t| t.kind.key())
            .unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .w(px(SIDEBAR_WIDTH))
            .flex_shrink_0()
            .bg(p.panel)
            .border_r_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(34.0))
                    .px(px(12.0))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(p.text_faint)
                            .child(self.section.label().to_uppercase()),
                    )
                    .child(icon(IconName::Ellipsis, 13.0, p.text_faint)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .px(px(6.0))
                    .children(self.nav_items().into_iter().map(|(icon_name, label, kind)| {
                        let key = kind.key();
                        let active = key == active_key;
                        let count = match &kind {
                            TabKind::Resources { kind, .. } => {
                                store.as_ref().map(|s| s.count(kind)).unwrap_or(0)
                            }
                            _ => 0,
                        };
                        div()
                            .id(SharedString::from(format!("nav-{label}")))
                            .flex()
                            .items_center()
                            .gap(px(9.0))
                            .h(px(30.0))
                            .px(px(9.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .when(active, |el| el.bg(p.elevated))
                            .hover(|s| s.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                                this.open(kind.clone(), window, cx);
                            }))
                            .child(icon(icon_name, 13.0, if active { p.accent } else { p.text_faint }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(if active { p.text } else { p.text_muted })
                                    .child(label),
                            )
                            .when(count > 0, |el| {
                                el.child(
                                    div()
                                        .text_size(px(9.5))
                                        .font_family(FONT_MONO)
                                        .text_color(p.text_faint)
                                        .child(count.to_string()),
                                )
                            })
                    })),
            )
            .child(div().flex_1())
            .child(div().px(px(10.0)).pb(px(8.0)).child(self.cluster_card(cx)))
    }

    fn cluster_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let summary = self.workspace.summary();
        let (pods_running, pods_total, failing) = summary
            .map(|s| (s.pods_running, s.pods_total, s.pods_failing))
            .unwrap_or((0, 0, 0));
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(8.0))
            .rounded(px(6.0))
            .bg(p.elevated)
            .border_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_faint)
                            .child("PODS"),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_family(FONT_MONO)
                            .text_color(p.text_muted)
                            .child(format!("{pods_running}/{pods_total}")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .h(px(4.0))
                    .w_full()
                    .rounded(px(2.0))
                    .bg(p.border)
                    .child(
                        div()
                            .h(px(4.0))
                            .rounded(px(2.0))
                            .bg(if failing > 0 { p.warning } else { p.success })
                            .flex_grow(if pods_total > 0 {
                                (pods_running as f32 / pods_total as f32).max(0.001)
                            } else {
                                0.0
                            }),
                    ),
            )
    }

    /// Tab context menu, rendered from the page root so it paints above the
    /// workbench content instead of being occluded by the active tab.
    fn tab_context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (position, id) = self.tab_context.clone()?;
        let p = palette(cx);
        let weak_close = cx.entity().downgrade();
        let weak_others = cx.entity().downgrade();
        let weak_all = cx.entity().downgrade();
        let close_id = id.clone();
        let others_ids: Vec<String> = self
            .workspace
            .tabs
            .iter()
            .filter(|tab| !tab.pinned && tab.id != id.as_ref())
            .map(|tab| tab.id.clone())
            .collect();
        let all_ids: Vec<String> = self
            .workspace
            .tabs
            .iter()
            .filter(|tab| !tab.pinned)
            .map(|tab| tab.id.clone())
            .collect();
        let menu = div()
            .id("tab-context-menu")
            .occlude()
            .w(px(190.0))
            .p(px(4.0))
            .rounded(px(8.0))
            .bg(p.elevated)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.tab_context = None;
                cx.notify();
            }))
            .child(
                div()
                    .id("tab-context-close")
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(11.5))
                    .text_color(p.text)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_close.update(cx, |this, cx| {
                            this.tab_context = None;
                            this.close(&close_id, cx);
                        });
                    })
                    .child("Close tab"),
            )
            .child(
                div()
                    .id("tab-context-others")
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(11.5))
                    .text_color(p.text)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_others.update(cx, |this, cx| {
                            this.tab_context = None;
                            for id in &others_ids {
                                this.close(id, cx);
                            }
                        });
                    })
                    .child("Close others"),
            )
            .child(
                div()
                    .id("tab-context-all")
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(11.5))
                    .text_color(p.text)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_all.update(cx, |this, cx| {
                            this.tab_context = None;
                            for id in &all_ids {
                                this.close(id, cx);
                            }
                        });
                    })
                    .child("Close all"),
            );
        Some(
            gpui_kit::anchored()
                .position(position)
                .snap_to_window()
                .child(menu)
                .into_any_element(),
        )
    }

    /// The multi-cluster hotbar: one chip per live session plus the extension
    /// panels pinned from the Extensions page. A chip is a whole context kept
    /// alive, not a filter over one connection.
    fn session_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let count = self.sessions.len();
        let chips: Vec<AnyElement> = self
            .sessions
            .iter()
            .enumerate()
            .map(|(index, slot)| {
                let active = index == self.active_session;
                let weak_switch = cx.entity().downgrade();
                let weak_close = cx.entity().downgrade();
                let title = slot.title.clone();
                div()
                    .id(SharedString::from(format!("session-{index}")))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(22.0))
                    .px(px(8.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .when(active, |el| el.bg(p.elevated))
                    .hover(|style| style.bg(p.hover))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ =
                            weak_switch.update(cx, |this, cx| this.switch_session(index, cx));
                    })
                    .child(dot(if active { p.success } else { p.text_faint }, 5.0))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(if active { p.text } else { p.text_muted })
                            .child(title),
                    )
                    .when(count > 1, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("session-close-{index}")))
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(14.0))
                                .h(px(14.0))
                                .rounded(px(3.0))
                                .text_size(px(11.0))
                                .text_color(p.text_faint)
                                .hover(|style| {
                                    style.bg(p.danger).text_color(gpui_kit::rgb(0x0b0e13))
                                })
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = weak_close
                                        .update(cx, |this, cx| this.close_session(index, cx));
                                })
                                .child("×"),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        // Extension panels the operator pinned. They are destinations, not
        // sessions: clicking one opens its tab in the active session, and a
        // pinned entry whose extension is disabled simply does not render.
        let pinned_keys = crate::prefs::pinned_panels();
        let panels = self.workspace.panels();
        let pinned: Vec<AnyElement> = pinned_keys
            .iter()
            .filter_map(|key| {
                let entry = find_pinned_panel(key, &panels)?;
                let title = entry.panel.title.clone();
                let icon_name = panel_icon(&entry.panel.icon);
                let extension = entry.extension.clone();
                let panel = entry.panel.id.clone();
                let renderer = entry.panel.renderer_id().to_string();
                let key = key.clone();
                let weak_close = cx.entity().downgrade();
                Some(
                    // The chip is a container without a handler: the title
                    // area opens and the × unpins. Nesting both handlers made
                    // the parent capture the click first, so × opened the tab
                    // instead of removing it.
                    div()
                        .id(SharedString::from(format!("pinned-{key}")))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .h(px(22.0))
                        .px(px(7.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(p.hover))
                        .child(
                            div()
                                .id(SharedString::from(format!("open-{key}")))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .on_mouse_down(MouseButton::Left, cx.listener({
                                    let extension = extension.clone();
                                    let panel = panel.clone();
                                    let title = title.clone();
                                    let renderer = renderer.clone();
                                    move |this, _, window, cx| {
                                        this.open(
                                            TabKind::ExtensionPanel {
                                                extension: extension.clone(),
                                                panel: panel.clone(),
                                                title: title.clone(),
                                                renderer: renderer.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    }
                                }))
                                .child(icon(icon_name, 11.0, p.cyan))
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(p.text_muted)
                                        .child(title),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("unpin-{key}")))
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(13.0))
                                .h(px(13.0))
                                .rounded(px(3.0))
                                .text_size(px(10.0))
                                .text_color(p.text_faint)
                                .hover(|style| style.bg(p.danger).text_color(p.text))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let _ = weak_close.update(cx, |this, cx| {
                                        this.set_panel_pinned(&key, false, cx);
                                    });
                                })
                                .child("×"),
                        )
                        .into_any_element(),
                )
            })
            .collect();

        div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .h(px(28.0))
            .px(px(8.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_soft)
            .children(chips)
            .when(!pinned.is_empty(), |el| {
                el.child(div().w(px(1.0)).h(px(14.0)).bg(p.border_soft).mx(px(3.0)))
            })
            .children(pinned)
            .child(div().flex_1())
            .child(
                div()
                    .relative()
                    .child(
                        div()
                            .id("session-add")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .hover(|style| style.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, cx.listener(
                                |this, _, window, cx| {
                                    let next = if this.menu == Menu::AddSession {
                                        Menu::None
                                    } else {
                                        Menu::AddSession
                                    };
                                    if next == Menu::AddSession {
                                        this.contexts = cairn_kube::kubeconfig::discover();
                                    }
                                    this.open_menu(next, window, cx);
                                },
                            ))
                            .child(icon(IconName::Plus, 12.0, p.text_faint)),
                    )
                    .when(self.menu == Menu::AddSession, |el| {
                        el.child(self.menu_overlay(cx))
                    }),
            )
    }

    fn tabstrip(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs: Vec<TabItem> = self
            .workspace
            .tabs
            .iter()
            .map(|tab| {
                TabItem::new(
                    tab.id.clone(),
                    tab.title.clone(),
                    kind_icon(&tab.kind),
                    kind_color_for(&tab.kind, palette(cx)),
                )
                .pinned_maybe(tab.pinned)
            })
            .collect();
        if self.tab_count_seen != tabs.len() {
            self.tab_count_seen = tabs.len();
            // `max_offset` is only known after layout. Repaint once so the
            // arrows do not stay dim after a tab first overflows the strip.
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(30))
                    .await;
                let _ = weak.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        let active = self.workspace.active.clone();
        let weak_select = cx.entity().downgrade();
        let weak_close = weak_select.clone();
        let weak_context = cx.entity().downgrade();
        let weak_overflow = cx.entity().downgrade();
        let tab_palette = palette(cx);
        let all_tabs: Vec<(SharedString, String, bool)> = self
            .workspace
            .tabs
            .iter()
            .map(|tab| {
                (
                    SharedString::from(tab.id.clone()),
                    tab.title.clone(),
                    tab.id == active.as_deref().unwrap_or(""),
                )
            })
            .collect();
        let overflow = self.tab_overflow.then(|| {
            let p = tab_palette;
            let weak = cx.entity().downgrade();
            let ids = all_tabs.clone();
            div()
                .id("tabs-overflow-menu")
                .occlude()
                .absolute()
                .top(px(TABBAR_HEIGHT))
                .right(px(44.0))
                .w(px(260.0))
                .max_h(px(320.0))
                .overflow_y_scroll()
                .p(px(4.0))
                .rounded(px(8.0))
                .bg(p.elevated)
                .border_1()
                .border_color(p.border)
                .shadow_lg()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.tab_overflow = false;
                    cx.notify();
                }))
                .children(ids.into_iter().map(move |(id, title, is_active)| {
                    let weak = weak.clone();
                    let select_id = id.clone();
                    div()
                        .id(SharedString::from(format!("overflow-{id}")))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .h(px(28.0))
                        .px(px(8.0))
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .when(is_active, |el| el.bg(p.accent_soft))
                        .hover(|style| style.bg(p.hover))
                        .text_size(px(12.0))
                        .text_color(p.text)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(title),
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.workspace.active = Some(select_id.to_string());
                                this.tab_overflow = false;
                                cx.notify();
                            });
                        })
                }))
        });
        let tab_scroll = self.tab_scroll.clone();
        let tabs_weak = cx.entity().downgrade();
        let offset = f32::from(tab_scroll.offset().x);
        let max_offset = f32::from(tab_scroll.max_offset().x);
        let can_left = offset > 1.0;
        let can_right = offset < max_offset - 1.0;
        let arrow = |id: &'static str, icon_name: IconName, enabled: bool, delta: f32, scroll: gpui_kit::ScrollHandle| {
            let weak = tabs_weak.clone();
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .w(px(20.0))
                .h(px(TABBAR_HEIGHT))
                .flex_shrink_0()
                .text_color(if enabled { tab_palette.text_muted } else { tab_palette.text_faint.opacity(0.35) })
                .when(enabled, |el| {
                    el.cursor_pointer().hover(|style| style.bg(tab_palette.hover))
                })
                .on_mouse_down(
                    gpui_kit::MouseButton::Left,
                    move |_, _, cx| {
                        if !enabled {
                            return;
                        }
                        let current = f32::from(scroll.offset().x);
                        let max = f32::from(scroll.max_offset().x);
                        let next = (current + delta).clamp(0.0, max);
                        scroll.set_offset(gpui_kit::point(px(next), px(0.0)));
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    },
                )
                .child(cairn_ui::widget::icon(icon_name, 11.0, if enabled { tab_palette.text_muted } else { tab_palette.text_faint.opacity(0.35) }))
        };
        div()
            .relative()
            .flex()
            .flex_row()
            .items_end()
            .min_w_0()
            .bg(palette(cx).bg)
            .child(arrow("tabs-left", IconName::ChevronLeft, can_left, -160.0, tab_scroll.clone()))
            .child(
                div()
                    .id("tab-scroll")
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .child(cairn_ui::widget::tab_strip(
                        cx,
                        &tabs,
                        active.as_deref(),
                        move |id: SharedString, _window: &mut Window, cx: &mut App| {
                            let _ = weak_select.update(cx, |this, cx| {
                                this.workspace.active = Some(id.to_string());
                                cx.notify();
                            });
                        },
                        move |id: SharedString, _window: &mut Window, cx: &mut App| {
                            let _ = weak_close.update(cx, |this, cx| {
                                this.close(&id, cx);
                            });
                        },
                        move |id: SharedString, position: Point<Pixels>, _window: &mut Window, cx: &mut App| {
                            let _ = weak_context.update(cx, |this, cx| {
                                this.tab_context = Some((position, id));
                                cx.notify();
                            });
                        },
                    )),
            )
            .child(arrow("tabs-right", IconName::ChevronRight, can_right, 160.0, tab_scroll))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(TABBAR_HEIGHT))
                    .pr(px(8.0))
                    .gap(px(2.0))
                    .child(
                        div()
                            .id("tabs-overflow")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .hover(|style| style.bg(palette(cx).hover))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = weak_overflow.update(cx, |this, cx| {
                                    this.tab_overflow = !this.tab_overflow;
                                    cx.notify();
                                });
                            })
                            .child(icon(IconName::Ellipsis, 14.0, palette(cx).text_faint)),
                    )
                    .child(icon_button(
                        "refresh-all",
                        IconName::RefreshCw,
                        "Refresh",
                        palette(cx).text_faint,
                        cx.listener(|this, _, _, cx| this.refresh(cx)),
                    )),
            )
            .when_some(overflow, |el, menu| el.child(menu))
    }

    /// The Copilot-style right drawer. While the window is wide enough it
    /// docks as a column of the workbench row and the page reflows next to
    /// it; on a narrow window it floats over the right edge of the page so
    /// the page keeps a readable layout. Either way its left edge is a drag
    /// handle and the width is remembered.
    fn ai_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.ai_view.is_none() {
            let weak = cx.entity().downgrade();
            let core = self.workspace.ctx.clone();
            self.ai_view = Some(cx.new(|cx| {
                views::assistant::AssistantView::new(weak, core, cx)
            }));
        }
        let metrics = ai_drawer_metrics(
            f32::from(window.viewport_size().width),
            self.sidebar_open,
            self.ai_width,
        );
        let width = metrics.width;
        let p = palette(cx);
        let view = self.ai_view.clone().expect("AI view created");
        let handle = div()
            .id("ai-resize")
            .absolute()
            .left(px(-4.0))
            .top(px(0.0))
            .w(px(12.0))
            .h_full()
            .occlude()
            .bg(p.panel)
            .cursor(gpui_kit::CursorStyle::ResizeLeftRight)
            .hover(|style| style.bg(p.accent_soft))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    // Focus elsewhere so a text selection made by the same
                    // press does not leave the OS selection popup over the
                    // splitter while it is being dragged.
                    window.focus(&this.focus, cx);
                    let metrics = ai_drawer_metrics(
                        f32::from(window.viewport_size().width),
                        this.sidebar_open,
                        this.ai_width,
                    );
                    this.ai_drag = Some((f32::from(event.position.x), metrics.width));
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.ai_drag.take().is_some() {
                        crate::prefs::set_ai_width(this.ai_width);
                    }
                    cx.notify();
                }),
            )
            .on_drag(0.0f32, |_, _, _, cx| cx.new(|_| DragGhost))
            .on_drag_move::<f32>(
                cx.listener(|this, event: &gpui_kit::DragMoveEvent<f32>, window, cx| {
                    let Some((origin, start)) = this.ai_drag else {
                        return;
                    };
                    // Dragging the left edge right makes the drawer narrower,
                    // so the delta is inverted.
                    let delta = origin - f32::from(event.event.position.x);
                    let metrics = ai_drawer_metrics(
                        f32::from(window.viewport_size().width),
                        this.sidebar_open,
                        this.ai_width,
                    );
                    let next = (start + delta).clamp(metrics.min_width, metrics.max_width);
                    if (next - this.ai_width).abs() > 0.5 {
                        this.ai_width = next;
                        // Persist while dragging: the pointer is usually over
                        // the drawer or content when released, so the handle
                        // itself does not receive that mouse-up event.
                        crate::prefs::set_ai_width(next);
                        cx.notify();
                    }
                }),
            );

        let dock = div()
            .id("ai-dock")
            .flex()
            .flex_col()
            .w(px(width))
            .h_full()
            .min_h_0()
            .bg(p.bg)
            .border_l_1()
            .border_color(p.border)
            .child(view)
            .child(handle);
        if metrics.docked {
            dock.relative().flex_shrink_0().into_any_element()
        } else {
            // Floating: painted above the page, anchored to the workbench
            // body's right edge. The handle straddles its left border.
            dock.absolute()
                .top(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .occlude()
                .into_any_element()
        }
    }

    fn content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let active = self.workspace.active.clone();
        let view: Option<AnyView> = active.as_ref().and_then(|id| {
            self.workspace
                .tabs
                .iter()
                .find(|t| &t.id == id)
                .map(|t| t.view.clone())
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(p.bg)
            .when_some(view, |el, view| el.child(view))
            .when_none(&self.workspace.active.clone(), |el| {
                el.child(cairn_ui::widget::empty(
                    IconName::Boxes,
                    "No pane open",
                    "Press ⌘K and pick a resource",
                ))
            })
    }

    fn statusbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let summary = self.workspace.summary();
        let fibers = self.workspace.runtime.live_fibers().len();
        let active_fibers = self
            .workspace
            .runtime
            .live_fibers()
            .iter()
            .filter(|f| f.is_active())
            .count();
        let info = self.workspace.cluster().map(|c| c.info().clone());
        let cluster_name = info
            .as_ref()
            .map(|i| {
                crate::prefs::cluster_alias(&i.name).unwrap_or_else(|| i.name.clone())
            })
            .unwrap_or_else(|| "—".into());
        let namespace = self.workspace.namespace_label();
        let tab_title = self
            .workspace
            .active_tab()
            .map(|t| t.title.clone())
            .unwrap_or_default();
        div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(STATUSBAR_HEIGHT))
            .flex_shrink_0()
            .px(px(10.0))
            .gap(px(10.0))
            .bg(p.panel)
            .border_t_1()
            .border_color(p.border)
            .text_size(px(10.5))
            .text_color(p.text_muted)
            .child(dot(
                match self.workspace.connection_status() {
                    Some(status) if status.connected => p.success,
                    Some(status) if status.is_connecting() => p.warning,
                    _ => p.danger,
                },
                6.0,
            ))
            .child(
                div()
                    .max_w(px(150.0))
                    .truncate()
                    .text_color(p.text)
                    .child(cluster_name),
            )
            .child(div().text_color(p.text_faint).child("·"))
            .child(div().child(
                info.map(|i| if i.version.is_empty() { "connecting…".to_string() } else { i.version })
                    .unwrap_or_else(|| "—".into()),
            ))
            .child(vdivider())
            .child(
                div()
                    .max_w(px(130.0))
                    .truncate()
                    .child(namespace),
            )
            .when(!tab_title.is_empty(), |el| {
                el.child(div().text_color(p.text_faint).child("·"))
                    .child(
                        div()
                            .max_w(px(180.0))
                            .truncate()
                            .text_color(p.text)
                            .child(tab_title),
                    )
            })
            .child(vdivider())
            .child(div().child(format!(
                "{} nodes · {} pods · {} namespaces",
                summary.map(|s| s.nodes_total).unwrap_or(0),
                summary.map(|s| s.pods_total).unwrap_or(0),
                summary.map(|s| s.namespaces).unwrap_or(0),
            )))
            .when(summary.map(|s| s.pods_failing).unwrap_or(0) > 0, |el| {
                el.child(
                    div()
                        .text_color(p.danger)
                        .child(format!("{} failing", summary.map(|s| s.pods_failing).unwrap_or(0))),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when_some(
                        self.workspace
                            .connection_status()
                            .and_then(|s| s.error)
                            .or_else(|| self.workspace.cluster_failure()),
                        |el, error| el.text_color(p.danger).child(error),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(icon(IconName::Workflow, 11.0, p.text_faint))
                    .child(format!("{active_fibers}/{fibers} fibers")),
            )
            .child(vdivider())
            .child(div().font_family(FONT_MONO).child(app_version_label()))
    }

    fn palette(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let query = self.palette_input.read(cx).text().to_string();
        let hits = self.palette_hits(&query);
        let selected = if hits.is_empty() {
            0
        } else {
            self.palette_index.min(hits.len() - 1)
        };

        div()
            .id("palette-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui_kit::rgba(0x00000099))
            .flex()
            .flex_col()
            .items_center()
            .pt(px(96.0))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                this.palette_open = false;
                this.focus.focus(window, cx);
                cx.notify();
            }))
            .child(
                div()
                    .w(px(560.0))
                    .rounded(px(10.0))
                    .bg(p.elevated)
                    .border_1()
                    .border_color(p.border)
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(12.0))
                            .py(px(10.0))
                            .border_b_1()
                            .border_color(p.border_soft)
                            .child(icon(IconName::Search, 14.0, p.text_faint))
                            .child(div().flex_1().child(self.palette_input.clone()))
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .font_family(FONT_MONO)
                                    .text_color(p.text_faint)
                                    .child("↑↓ · enter"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .py(px(4.0))
                            .max_h(px(360.0))
                            .overflow_hidden()
                            .when(hits.is_empty(), |el| {
                                el.child(
                                    div()
                                        .px(px(12.0))
                                        .py(px(10.0))
                                        .text_size(px(11.5))
                                        .text_color(p.text_faint)
                                        .child("No commands or objects match"),
                                )
                            })
                            .children(hits.iter().take(10).enumerate().map(
                                |(index, hit)| {
                                    let hit = hit.clone();
                                    let icon_name = hit.icon;
                                    let label = hit.label.clone();
                                    let hint = hit.hint.clone();
                                    let is_selected = index == selected;
                                    div()
                                        .id(SharedString::from(format!("pi-{index}")))
                                        .flex()
                                        .items_center()
                                        .gap(px(9.0))
                                        .h(px(32.0))
                                        .px(px(12.0))
                                        .cursor_pointer()
                                        .when(is_selected, |el| el.bg(p.accent_soft))
                                        .hover(|s| s.bg(p.hover))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, window, cx| {
                                                this.activate_palette_hit(hit.clone(), window, cx);
                                            }),
                                        )
                                        .child(icon(icon_name, 13.0, p.text_muted))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.0))
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(9.5))
                                                .font_family(FONT_MONO)
                                                .text_color(p.text_faint)
                                                .child(hint),
                                        )
                                },
                            )),
                    )
                    .when(self.sessions.len() > 1, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .px(px(12.0))
                                .py(px(6.0))
                                .border_t_1()
                                .border_color(p.border_soft)
                                .text_size(px(9.5))
                                .font_family(FONT_MONO)
                                .text_color(p.text_faint)
                                .child(format!(
                                    "{} sessions · objects are searched in every one",
                                    self.sessions.len()
                                )),
                        )
                    }),
            )
    }
}

fn kind_icon(kind: &TabKind) -> IconName {
    match kind {
        TabKind::Overview => IconName::Gauge,
        TabKind::Catalog => IconName::Blocks,
        TabKind::Resources { kind, .. } => icon_for_kind(kind),
        TabKind::Logs { .. } => IconName::ScrollText,
        TabKind::Terminal { .. } => IconName::SquareTerminal,
        TabKind::Create => IconName::FilePlus,
        TabKind::PortForwards => IconName::PlugZap,
        TabKind::Events => IconName::Bell,
        TabKind::Helm => IconName::Package,
        TabKind::Composition => IconName::Workflow,
        TabKind::Extensions => IconName::Blocks,
        TabKind::ExtensionPanel { .. } => IconName::Bot,
        TabKind::Settings => IconName::Settings,
    }
}

fn kind_color_for(kind: &TabKind, p: cairn_ui::Palette) -> gpui_kit::Rgba {
    match kind {
        TabKind::Overview => p.accent,
        TabKind::Catalog => p.purple,
        TabKind::Resources { kind, .. } => match *kind {
            "Pod" => p.accent,
            "Node" | "Namespace" => p.success,
            "Secret" | "ConfigMap" => p.orange,
            "Service" | "Ingress" => p.cyan,
            _ => p.text_muted,
        },
        TabKind::Logs { .. } | TabKind::Terminal { .. } => p.cyan,
        TabKind::Create => p.success,
        TabKind::PortForwards => p.cyan,
        TabKind::Events => p.warning,
        TabKind::Helm => p.purple,
        TabKind::Composition => p.purple,
        TabKind::Extensions => p.purple,
        TabKind::ExtensionPanel { .. } => p.cyan,
        TabKind::Settings => p.text_muted,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Cairn, ai_drawer_metrics_for, app_version_label, dedupe_session_title, find_pinned_panel,
        palette_match_score, renderer_opens_chat_dock,
    };
    use cairn_ai::{ActionBinding, ActionProposal};
    use cairn_kube::ClusterInfo;
    use cairn_kube::object::Resource;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn duplicate_session_titles_get_an_ordinal() {
        assert_eq!(dedupe_session_title(&[], "docker-desktop"), "docker-desktop");
        assert_eq!(
            dedupe_session_title(&["docker-desktop".to_string()], "docker-desktop"),
            "docker-desktop (2)"
        );
        assert_eq!(
            dedupe_session_title(&["a".to_string(), "a (2)".to_string()], "a"),
            "a (3)"
        );
    }

    fn score(name: &str, kind: &str, namespace: &str, query: &str) -> Option<u8> {
        palette_match_score(name, kind, namespace, &BTreeMap::new(), query)
    }

    #[test]
    fn an_exact_name_outranks_a_prefix_and_a_substring() {
        assert_eq!(score("api", "Service", "default", "api"), Some(0));
        assert_eq!(score("api-gateway", "Service", "default", "api"), Some(1));
        assert_eq!(score("payments-api", "Service", "default", "api"), Some(2));
    }

    #[test]
    fn a_kind_can_be_typed_by_name_plural_or_alias() {
        assert_eq!(score("web", "Deployment", "default", "deployment"), Some(3));
        assert_eq!(score("web", "Deployment", "default", "deployments"), Some(3));
        assert_eq!(score("web", "Deployment", "default", "deploy"), Some(3));
        assert_eq!(score("kubernetes", "Service", "default", "svc"), Some(3));
        assert_eq!(score("db", "ConfigMap", "default", "cm"), Some(3));
    }

    #[test]
    fn a_name_match_beats_the_kind_the_query_also_names() {
        // "pod" names a kind, but an object actually called `pod` is closer.
        assert_eq!(score("pod", "ConfigMap", "default", "pod"), Some(0));
        assert_eq!(score("pod-web", "ConfigMap", "default", "pod"), Some(1));
    }

    #[test]
    fn namespace_and_labels_still_match_last() {
        assert_eq!(score("web", "Deployment", "payments", "payments"), Some(5));
        let mut labels = BTreeMap::new();
        labels.insert("app".to_string(), "ledger".to_string());
        assert_eq!(
            palette_match_score("web", "Deployment", "default", &labels, "ledger"),
            Some(6)
        );
    }

    #[test]
    fn an_unrelated_query_matches_nothing() {
        assert_eq!(score("web", "Deployment", "default", "zzz"), None);
        assert_eq!(score("web", "Deployment", "default", ""), None);
    }
    #[test]
    fn an_action_binding_rejects_other_clusters_and_stale_objects() {
        let resource = Resource::parse(
            "Pod",
            json!({
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": {
                    "name": "api-0",
                    "namespace": "payments",
                    "uid": "uid-live",
                    "resourceVersion": "42"
                }
            }),
        )
        .expect("resource");
        let info = ClusterInfo::demo();
        let mut action: ActionProposal = serde_json::from_value(json!({
            "action": "delete",
            "resource": "Pod",
            "namespace": "payments",
            "name": "api-0"
        }))
        .unwrap();
        assert!(Cairn::action_binding_problem(&action, &info, &resource).is_some());

        action.binding = Some(ActionBinding {
            cluster: info.identity(),
            uid: "uid-live".into(),
            resource_version: Some("42".into()),
        });
        assert!(Cairn::action_binding_problem(&action, &info, &resource).is_none());

        action.binding.as_mut().unwrap().cluster = "other-cluster".into();
        assert!(Cairn::action_binding_problem(&action, &info, &resource)
            .unwrap()
            .contains("different cluster"));
        action.binding.as_mut().unwrap().cluster = info.identity();

        action.binding.as_mut().unwrap().uid = "uid-old".into();
        assert!(Cairn::action_binding_problem(&action, &info, &resource)
            .unwrap()
            .contains("replaced"));
        action.binding.as_mut().unwrap().uid = "uid-live".into();

        action.binding.as_mut().unwrap().resource_version = Some("41".into());
        assert!(Cairn::action_binding_problem(&action, &info, &resource)
            .unwrap()
            .contains("changed"));
    }

    fn panel_entry(extension: &str, panel: &str, enabled: bool) -> cairn_ext::PanelEntry {
        cairn_ext::PanelEntry {
            extension: extension.into(),
            panel: cairn_ext::PanelSpec {
                id: panel.into(),
                title: panel.into(),
                icon: "bot".into(),
                renderer: "cairn.chat".into(),
                view: String::new(),
            },
            enabled,
        }
    }

    #[test]
    fn a_pinned_key_resolves_only_to_an_enabled_manifest_panel() {
        let panels = vec![
            panel_entry("cairn.ai.assistant", "assistant", true),
            panel_entry("acme.off", "board", false),
        ];
        let entry = find_pinned_panel("cairn.ai.assistant/assistant", &panels)
            .expect("the AI assistant panel must resolve");
        assert_eq!(entry.extension, "cairn.ai.assistant");
        assert_eq!(entry.panel.title, "assistant");
        assert!(
            find_pinned_panel("acme.off/board", &panels).is_none(),
            "a disabled extension must not appear on the hotbar"
        );
        assert!(find_pinned_panel("missing/panel", &panels).is_none());
        assert!(find_pinned_panel("not-a-key", &panels).is_none());
    }

    #[test]
    fn the_chat_renderer_opens_the_ai_dock() {
        assert!(renderer_opens_chat_dock("cairn.chat"));
        assert!(!renderer_opens_chat_dock("cairn.view"));
        assert!(!renderer_opens_chat_dock("acme.custom"));
    }

    #[test]
    fn the_statusbar_version_is_the_application_version() {
        // The store's revision counter increments on every object update; it
        // is not a release version and must not leak into the status bar.
        assert_eq!(
            app_version_label(),
            format!("v{}", env!("CARGO_PKG_VERSION")),
            "the status bar must show the compiled application version"
        );
        assert!(!app_version_label().is_empty());
    }

    #[test]
    fn ai_drawer_docks_while_the_page_keeps_a_readable_width() {
        // 1707 logical px with rail (148) and sidebar (184) open leaves the
        // page 1375 px: enough for the default 420 px drawer and a 955 px page.
        let wide = ai_drawer_metrics_for(1707.0, 1.0, 148.0, true, 420.0);
        assert!(wide.docked);
        assert_eq!(wide.width, 420.0);
        assert_eq!(wide.reserved, 420.0);
        assert!(1707.0 - 148.0 - 184.0 - wide.reserved >= 480.0);

        // A wider preference is capped so the page never drops below 480 px,
        // which is exactly what used to collapse the content into slivers.
        let capped = ai_drawer_metrics_for(1440.0, 1.0, 148.0, true, 720.0);
        assert!(capped.docked);
        assert_eq!(capped.width, 1440.0 - 148.0 - 184.0 - 480.0);
        assert_eq!(capped.max_width, capped.width);
        assert_eq!(capped.reserved, capped.max_width);
        assert!(capped.max_width >= capped.min_width);
    }

    #[test]
    fn ai_drawer_floats_instead_of_crushing_a_narrow_page() {
        // 900 px with rail and sidebar open leaves 568 px: too little for a
        // 300 px dock plus a 480 px page, so the drawer floats over the page
        // and reserves no layout width.
        let narrow = ai_drawer_metrics_for(900.0, 1.0, 148.0, true, 420.0);
        assert!(!narrow.docked);
        assert_eq!(narrow.reserved, 0.0);
        assert_eq!(narrow.width, 568.0 - 160.0);
        assert_eq!(narrow.max_width, 568.0 - 160.0);
        assert_eq!(narrow.min_width, 300.0);

        // With the sidebar collapsed 100 px more of the window belongs to the
        // page, so the drawer docks again and caps itself at 372 px.
        let without_sidebar = ai_drawer_metrics_for(1000.0, 1.0, 148.0, false, 420.0);
        assert!(without_sidebar.docked);
        assert_eq!(without_sidebar.width, 372.0);
        assert_eq!(without_sidebar.reserved, 372.0);
    }

    #[test]
    fn ai_drawer_width_stays_bounded_at_extreme_window_sizes() {
        for viewport in [320.0f32, 480.0, 640.0, 900.0, 1130.0, 1707.0, 3840.0] {
            for sidebar in [false, true] {
                for requested in [0.0f32, 300.0, 420.0, 720.0, f32::NAN] {
                    let metrics =
                        ai_drawer_metrics_for(viewport, 1.0, 148.0, sidebar, requested);
                    assert!(
                        metrics.width.is_finite(),
                        "viewport {viewport} sidebar {sidebar} requested {requested}"
                    );
                    assert!(
                        metrics.width >= metrics.min_width - 0.01,
                        "viewport {viewport} sidebar {sidebar} requested {requested}"
                    );
                    assert!(
                        metrics.width <= metrics.max_width + 0.01,
                        "viewport {viewport} sidebar {sidebar} requested {requested}"
                    );
                    assert!(metrics.min_width <= metrics.max_width + 0.01);
                    assert!(metrics.max_width <= 720.0 + 0.01);
                    if metrics.docked {
                        assert_eq!(metrics.reserved, metrics.width);
                    } else {
                        assert_eq!(metrics.reserved, 0.0);
                    }
                }
            }
        }
    }

    #[test]
    fn ai_drawer_accounts_for_the_ui_scale() {
        // Component sizes are multiplied by the UI scale (1.333 on a 1440p
        // display), so the drawer must measure the window in those units too.
        // Maximized 1707 logical px behaves like 1280 unscaled px: it docks at
        // the default 420 px and leaves the page 948 - 420 = 528 px.
        let maximized = ai_drawer_metrics_for(1707.0, 1.333, 148.0, true, 420.0);
        assert!(maximized.docked);
        assert_eq!(maximized.width, 420.0);
        assert_eq!(maximized.reserved, 420.0);
        assert!(1707.0 / 1.333 - 148.0 - 184.0 - maximized.reserved >= 480.0);

        // A 1130 px window behaves like 847 px unscaled: the page would fall
        // to 115 px next to a 300 px dock, so the drawer floats instead and
        // leaves 160 px of the page visible beside it.
        let narrow = ai_drawer_metrics_for(1130.0, 1.333, 148.0, true, 420.0);
        assert!(!narrow.docked);
        assert_eq!(narrow.reserved, 0.0);
        assert!((narrow.width - (1130.0 / 1.333 - 148.0 - 184.0 - 160.0)).abs() < 0.01);
        assert!(narrow.width >= 300.0);
    }

}
