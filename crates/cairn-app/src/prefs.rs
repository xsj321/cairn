//! Window preferences that outlive a session: which columns a list shows.
//!
//! Why not in the component tree: hiding a column changes nothing in the
//! cluster, so it is not domain state and must not be published into a context
//! where a pane could depend on it. It belongs to the window, like the theme,
//! and survives restarts on the side.
//!
//! Persistence is deliberately best-effort. If the file cannot be written the
//! toggle still works for this run; a read-only profile must not stop the
//! workbench from opening.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

struct Prefs {
    /// Hidden column titles, keyed by resource kind.
    hidden: BTreeMap<String, BTreeSet<String>>,
    /// Operator-resized column widths, keyed by kind then column title.
    column_widths: BTreeMap<String, BTreeMap<String, f32>>,
    /// Prometheus endpoint for the metrics provider; empty means discovery or
    /// the built-in metrics-server source, depending on `prometheus_auto`.
    prometheus_url: Option<String>,
    /// Look for a Prometheus service in the cluster when no URL is configured.
    prometheus_auto: bool,
    /// Extra kubeconfig files the operator named in Settings, in discovery
    /// order. Paths are kept verbatim so a relative path means the same thing
    /// it did when it was added.
    kubeconfig_files: Vec<String>,
    /// Extension panels pinned to the hotbar, keyed `extension/panel`.
    pinned: BTreeSet<String>,
    /// Width of the detail drawer in logical pixels.
    detail_width: f32,
    ai_width: f32,
    /// Operator UI scale multiplier; 0 means automatic, based on the window size.
    ui_scale: f32,
    /// Short display names for kubeconfig contexts, keyed by context name.
    cluster_aliases: BTreeMap<String, String>,
    /// Whether the resource rail shows labels next to icons.
    rail_expanded: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            hidden: BTreeMap::new(),
            column_widths: BTreeMap::new(),
            prometheus_url: None,
            // Automatic discovery is the useful default: without a configured
            // URL, a cluster running the Prometheus Operator should just work.
            prometheus_auto: true,
            kubeconfig_files: Vec::new(),
            pinned: BTreeSet::new(),
            detail_width: DEFAULT_DETAIL_WIDTH,
            ai_width: DEFAULT_AI_WIDTH,
            ui_scale: 0.0,
            cluster_aliases: BTreeMap::new(),
            rail_expanded: true,
        }
    }
}

/// The drawer fits a 1280-wide window with the sidebar open and still leaves
/// room for a table. Wider than this and the content area starts clipping.
pub const DEFAULT_DETAIL_WIDTH: f32 = 440.0;
/// Below this the metadata rows wrap into unreadable columns.
pub const MIN_DETAIL_WIDTH: f32 = 320.0;
/// The AI dock's default width and floor. Below the floor the composer wraps
/// into unreadable fragments; above 720 the table disappears.
pub const DEFAULT_AI_WIDTH: f32 = 420.0;
pub const MIN_AI_WIDTH: f32 = 300.0;

static PREFS: OnceLock<Mutex<Prefs>> = OnceLock::new();

fn store() -> &'static Mutex<Prefs> {
    PREFS.get_or_init(|| Mutex::new(load()))
}

/// Where the preferences live. `CAIRN_CONFIG_DIR` pins it, which is what the
/// screenshot script uses so a run cannot disturb the operator's own settings.
fn config_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CAIRN_CONFIG_DIR") {
        let dir = PathBuf::from(dir);
        if dir.as_os_str().is_empty() {
            return None;
        }
        return Some(dir.join("ui.json"));
    }
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library").join("Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    base.map(|dir| dir.join("cairn").join("ui.json"))
}

fn decode(text: &str) -> Prefs {
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return Prefs::default(),
    };
    let mut prefs = Prefs::default();
    prefs.prometheus_url = value
        .get("prometheus_url")
        .and_then(|url| url.as_str())
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string);
    prefs.prometheus_auto = value
        .get("prometheus_auto")
        .and_then(|auto| auto.as_bool())
        .unwrap_or(true);
    prefs.kubeconfig_files = value
        .get("kubeconfig_files")
        .and_then(|files| files.as_array())
        .map(|files| {
            files
                .iter()
                .filter_map(|file| file.as_str())
                .map(str::trim)
                .filter(|file| !file.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    prefs.detail_width = value
        .get("detail_width")
        .and_then(|width| width.as_f64())
        .map(|width| (width as f32).clamp(320.0, 900.0))
        .unwrap_or(DEFAULT_DETAIL_WIDTH);
    prefs.ai_width = value
        .get("ai_width")
        .and_then(|width| width.as_f64())
        .map(|width| (width as f32).clamp(MIN_AI_WIDTH, 720.0))
        .unwrap_or(DEFAULT_AI_WIDTH);
    prefs.ui_scale = value
        .get("ui_scale")
        .and_then(|scale| scale.as_f64())
        .map(|scale| {
            let scale = scale as f32;
            if scale <= 0.0 {
                0.0
            } else {
                scale.clamp(0.75, 2.0)
            }
        })
        .unwrap_or(0.0);
    prefs.rail_expanded = value
        .get("rail_expanded")
        .and_then(|expanded| expanded.as_bool())
        .unwrap_or(true);
    if let Some(aliases) = value.get("cluster_aliases").and_then(|a| a.as_object()) {
        for (context, alias) in aliases {
            if let Some(alias) = alias.as_str().map(str::trim).filter(|a| !a.is_empty()) {
                prefs.cluster_aliases.insert(context.clone(), alias.to_string());
            }
        }
    }
    prefs.pinned = value
        .get("pinned")
        .and_then(|pinned| pinned.as_array())
        .map(|pinned| {
            pinned
                .iter()
                .filter_map(|panel| panel.as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if let Some(columns) = value.get("columns").and_then(|c| c.as_object()) {
        for (kind, titles) in columns {
            let set: BTreeSet<String> = titles
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if !set.is_empty() {
                prefs.hidden.insert(kind.clone(), set);
            }
        }
    }
    if let Some(widths) = value.get("column_widths").and_then(|w| w.as_object()) {
        for (kind, columns) in widths {
            let Some(columns) = columns.as_object() else {
                continue;
            };
            let widths: BTreeMap<String, f32> = columns
                .iter()
                .filter_map(|(title, width)| {
                    width
                        .as_f64()
                        .map(|width| (title.clone(), (width as f32).clamp(48.0, 560.0)))
                })
                .collect();
            if !widths.is_empty() {
                prefs.column_widths.insert(kind.clone(), widths);
            }
        }
    }
    prefs
}

fn encode(prefs: &Prefs) -> String {
    let mut columns = serde_json::Map::new();
    for (kind, titles) in &prefs.hidden {
        if titles.is_empty() {
            continue;
        }
        columns.insert(
            kind.clone(),
            serde_json::Value::Array(
                titles
                    .iter()
                    .map(|title| serde_json::Value::String(title.clone()))
                    .collect(),
            ),
        );
    }
    let mut document = serde_json::Map::new();
    document.insert(
        "columns".into(),
        serde_json::Value::Object(columns),
    );
    let mut widths = serde_json::Map::new();
    for (kind, columns) in &prefs.column_widths {
        let mut entry = serde_json::Map::new();
        for (title, width) in columns {
            entry.insert(title.clone(), serde_json::json!(width));
        }
        widths.insert(kind.clone(), serde_json::Value::Object(entry));
    }
    document.insert(
        "column_widths".into(),
        serde_json::Value::Object(widths),
    );
    if let Some(url) = &prefs.prometheus_url {
        document.insert(
            "prometheus_url".into(),
            serde_json::Value::String(url.clone()),
        );
    }
    document.insert(
        "prometheus_auto".into(),
        serde_json::Value::Bool(prefs.prometheus_auto),
    );
    if !prefs.kubeconfig_files.is_empty() {
        document.insert(
            "kubeconfig_files".into(),
            serde_json::Value::Array(
                prefs
                    .kubeconfig_files
                    .iter()
                    .map(|file| serde_json::Value::String(file.clone()))
                    .collect(),
            ),
        );
    }
    document.insert("ai_width".into(), serde_json::json!(prefs.ai_width));
    document.insert(
        "detail_width".into(),
        serde_json::json!(prefs.detail_width),
    );
    document.insert("ui_scale".into(), serde_json::json!(prefs.ui_scale));
    document.insert(
        "rail_expanded".into(),
        serde_json::Value::Bool(prefs.rail_expanded),
    );
    if !prefs.cluster_aliases.is_empty() {
        let aliases: serde_json::Map<String, serde_json::Value> = prefs
            .cluster_aliases
            .iter()
            .map(|(context, alias)| (context.clone(), serde_json::Value::String(alias.clone())))
            .collect();
        document.insert(
            "cluster_aliases".into(),
            serde_json::Value::Object(aliases),
        );
    }
    if !prefs.pinned.is_empty() {
        document.insert(
            "pinned".into(),
            serde_json::Value::Array(
                prefs
                    .pinned
                    .iter()
                    .map(|panel| serde_json::Value::String(panel.clone()))
                    .collect(),
            ),
        );
    }
    serde_json::Value::Object(document).to_string()
}

fn load() -> Prefs {
    let Some(path) = config_path() else {
        return Prefs::default();
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => decode(&text),
        Err(_) => Prefs::default(),
    }
}

fn save(prefs: &Prefs) {
    let Some(path) = config_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, encode(prefs));
}

/// The Prometheus endpoint the operator configured, if any.
pub fn prometheus_url() -> Option<String> {
    store()
        .lock()
        .ok()
        .and_then(|prefs| prefs.prometheus_url.clone())
}

pub fn set_prometheus_url(url: Option<String>) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    prefs.prometheus_url = url
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty());
    save(&prefs);
}

pub fn prometheus_auto() -> bool {
    store()
        .lock()
        .map(|prefs| prefs.prometheus_auto)
        .unwrap_or(true)
}

pub fn set_prometheus_auto(auto: bool) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    prefs.prometheus_auto = auto;
    save(&prefs);
}

pub fn kubeconfig_files() -> Vec<String> {
    store()
        .lock()
        .map(|prefs| prefs.kubeconfig_files.clone())
        .unwrap_or_default()
}

pub fn set_kubeconfig_files(files: Vec<String>) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    let mut unique: Vec<String> = Vec::new();
    for file in files {
        let file = file.trim().to_string();
        if !file.is_empty() && !unique.contains(&file) {
            unique.push(file);
        }
    }
    prefs.kubeconfig_files = unique;
    save(&prefs);
    drop(prefs);
    apply_kubeconfig_files();
}

/// Hand the named files to the kubeconfig reader. This is process discovery
/// configuration; the active cluster fiber does not depend on it, so changing
/// it never reconnects a session.
pub fn apply_kubeconfig_files() {
    let files = kubeconfig_files()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    cairn_kube::kubeconfig::set_extra_files(files);
}

pub fn detail_width() -> f32 {
    store()
        .lock()
        .map(|prefs| prefs.detail_width)
        .unwrap_or(DEFAULT_DETAIL_WIDTH)
}

pub fn set_detail_width(width: f32) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    prefs.detail_width = width.clamp(MIN_DETAIL_WIDTH, 900.0);
    save(&prefs);
}

pub fn ai_width() -> f32 {
    store()
        .lock()
        .map(|prefs| prefs.ai_width)
        .unwrap_or(DEFAULT_AI_WIDTH)
}

pub fn set_ai_width(width: f32) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    prefs.ai_width = width.clamp(MIN_AI_WIDTH, 720.0);
    save(&prefs);
}

/// Operator UI scale; 0 means automatic.
pub fn ui_scale() -> f32 {
    store().lock().map(|prefs| prefs.ui_scale).unwrap_or(0.0)
}

pub fn set_ui_scale(scale: f32) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    prefs.ui_scale = if scale <= 0.0 {
        0.0
    } else {
        scale.clamp(0.75, 2.0)
    };
    save(&prefs);
}

/// Short display name the operator gave to a cluster context, if any.
pub fn cluster_alias(context: &str) -> Option<String> {
    store()
        .lock()
        .ok()
        .and_then(|prefs| prefs.cluster_aliases.get(context).cloned())
}

pub fn set_cluster_alias(context: &str, alias: Option<String>) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    let alias = alias
        .map(|alias| alias.trim().to_string())
        .filter(|alias| !alias.is_empty());
    match alias {
        Some(alias) => {
            prefs.cluster_aliases.insert(context.to_string(), alias);
        }
        None => {
            prefs.cluster_aliases.remove(context);
        }
    }
    save(&prefs);
}

pub fn rail_expanded() -> bool {
    store()
        .lock()
        .map(|prefs| prefs.rail_expanded)
        .unwrap_or(true)
}

pub fn set_rail_expanded(expanded: bool) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    prefs.rail_expanded = expanded;
    save(&prefs);
}

pub fn pinned_panels() -> BTreeSet<String> {
    store()
        .lock()
        .map(|prefs| prefs.pinned.clone())
        .unwrap_or_default()
}

pub fn set_panel_pinned(key: &str, pinned: bool) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    if pinned {
        prefs.pinned.insert(key.to_string());
    } else {
        prefs.pinned.remove(key);
    }
    save(&prefs);
}

/// The columns the operator has hidden for this kind.
pub fn hidden_columns(kind: &str) -> BTreeSet<String> {
    store()
        .lock()
        .map(|prefs| prefs.hidden.get(kind).cloned().unwrap_or_default())
        .unwrap_or_default()
}

pub fn set_column_hidden(kind: &str, title: &str, hidden: bool) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    let entry = prefs.hidden.entry(kind.to_string()).or_default();
    if hidden {
        entry.insert(title.to_string());
    } else {
        entry.remove(title);
    }
    if entry.is_empty() {
        prefs.hidden.remove(kind);
    }
    save(&prefs);
}

pub fn column_widths(kind: &str) -> BTreeMap<String, f32> {
    store()
        .lock()
        .map(|prefs| prefs.column_widths.get(kind).cloned().unwrap_or_default())
        .unwrap_or_default()
}

pub fn set_column_width(kind: &str, title: &str, width: f32) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    let entry = prefs.column_widths.entry(kind.to_string()).or_default();
    entry.insert(title.to_string(), width.clamp(48.0, 560.0));
    save(&prefs);
}

pub fn reset_columns(kind: &str) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    prefs.hidden.remove(kind);
    prefs.column_widths.remove(kind);
    save(&prefs);
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};

    #[test]
    fn preferences_round_trip() {
        let prefs = decode(
            r#"{"columns":{"Deployment":["Labels","Images"]},"prometheus_url":"http://localhost:9090","prometheus_auto":false,"kubeconfig_files":["C:////kube////team.yaml"],"pinned":["acme.hello/board"],"detail_width":580,"ai_width":520,"column_widths":{"Pod":{"Name":280,"CPU":90}}}"#,
        );
        assert_eq!(
            prefs.prometheus_url.as_deref(),
            Some("http://localhost:9090")
        );
        assert!(!prefs.prometheus_auto);
        assert_eq!(prefs.kubeconfig_files.len(), 1);
        assert!(prefs.pinned.contains("acme.hello/board"));
        assert_eq!(prefs.detail_width, 580.0);
        assert_eq!(prefs.ai_width, 520.0);
        assert_eq!(prefs.column_widths["Pod"]["Name"], 280.0);
        assert_eq!(prefs.column_widths["Pod"]["CPU"], 90.0);
        assert_eq!(
            prefs.hidden.get("Deployment").map(|set| set.len()),
            Some(2)
        );
        let text = encode(&prefs);
        let again = decode(&text);
        assert_eq!(
            again.hidden.get("Deployment"),
            prefs.hidden.get("Deployment")
        );
        assert_eq!(again.kubeconfig_files, prefs.kubeconfig_files);
        assert_eq!(again.pinned, prefs.pinned);
        assert!(!again.prometheus_auto);
        assert_eq!(again.detail_width, 580.0);
        assert_eq!(again.ai_width, 520.0);
        assert_eq!(again.column_widths["Pod"]["Name"], 280.0);
    }

    #[test]
    fn a_broken_or_foreign_file_degrades_to_defaults() {
        assert!(decode("not json").hidden.is_empty());
        assert!(decode(r#"{"windows":{"x":1}}"#).hidden.is_empty());
        assert!(decode(r#"{"columns":{"Pod":"nope"}}"#).hidden.is_empty());
    }
}
