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
    /// Operator-resized column shares of the list width, keyed by kind then
    /// column title. Shares scale with the window and the drawer; an empty map
    /// for a kind keeps the built-in proportional defaults.
    column_fractions: BTreeMap<String, BTreeMap<String, f32>>,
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
    /// Width of the detail drawer in logical pixels, used only after the
    /// operator has dragged the splitter. Until then the drawer starts at half
    /// the content area, which is the usable default on any window size.
    detail_width: f32,
    detail_auto: bool,
    ai_width: f32,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            hidden: BTreeMap::new(),
            column_fractions: BTreeMap::new(),
            prometheus_url: None,
            // Automatic discovery is the useful default: without a configured
            // URL, a cluster running the Prometheus Operator should just work.
            prometheus_auto: true,
            kubeconfig_files: Vec::new(),
            pinned: BTreeSet::new(),
            detail_width: DEFAULT_DETAIL_WIDTH,
            detail_auto: true,
            ai_width: DEFAULT_AI_WIDTH,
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
    // A width written by an older build was necessarily the result of a drag;
    // keep it. A file with the new flag honours the 50 percent default.
    prefs.detail_auto = value
        .get("detail_auto")
        .and_then(|auto| auto.as_bool())
        .unwrap_or(value.get("detail_width").is_none());
    prefs.ai_width = value
        .get("ai_width")
        .and_then(|width| width.as_f64())
        .map(|width| (width as f32).clamp(MIN_AI_WIDTH, 720.0))
        .unwrap_or(DEFAULT_AI_WIDTH);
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
    let custom_fractions = value.get("column_fractions").and_then(|w| w.as_object());
    if let Some(fractions) = custom_fractions {
        for (kind, columns) in fractions {
            let Some(columns) = columns.as_object() else {
                continue;
            };
            let fractions: BTreeMap<String, f32> = columns
                .iter()
                .filter_map(|(title, fraction)| {
                    fraction
                        .as_f64()
                        .map(|fraction| (title.clone(), (fraction as f32).clamp(0.02, 0.9)))
                })
                .collect();
            if !fractions.is_empty() {
                prefs.column_fractions.insert(kind.clone(), fractions);
            }
        }
    } else if let Some(widths) = value.get("column_widths").and_then(|w| w.as_object()) {
        // Older builds stored pixels. Normalise each kind to shares so the
        // operator's relative widths survive while new windows can fill.
        for (kind, columns) in widths {
            let Some(columns) = columns.as_object() else {
                continue;
            };
            let pixels: BTreeMap<String, f32> = columns
                .iter()
                .filter_map(|(title, width)| {
                    width
                        .as_f64()
                        .map(|width| (title.clone(), (width as f32).max(1.0)))
                })
                .collect();
            let total: f32 = pixels.values().sum();
            if total > 0.0 {
                let shares = pixels
                    .into_iter()
                    .map(|(title, width)| (title, (width / total).clamp(0.02, 0.9)))
                    .collect();
                prefs.column_fractions.insert(kind.clone(), shares);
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
    for (kind, columns) in &prefs.column_fractions {
        let mut entry = serde_json::Map::new();
        for (title, fraction) in columns {
            entry.insert(title.clone(), serde_json::json!(fraction));
        }
        widths.insert(kind.clone(), serde_json::Value::Object(entry));
    }
    document.insert(
        "column_fractions".into(),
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
    document.insert("detail_auto".into(), serde_json::json!(prefs.detail_auto));
    document.insert(
        "detail_width".into(),
        serde_json::json!(prefs.detail_width),
    );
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
    prefs.detail_auto = false;
    save(&prefs);
}

pub fn detail_auto() -> bool {
    store()
        .lock()
        .map(|prefs| prefs.detail_auto)
        .unwrap_or(true)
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

pub fn column_fractions(kind: &str) -> BTreeMap<String, f32> {
    store()
        .lock()
        .map(|prefs| prefs.column_fractions.get(kind).cloned().unwrap_or_default())
        .unwrap_or_default()
}

pub fn set_column_fractions(kind: &str, fractions: &BTreeMap<String, f32>) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    let entry: BTreeMap<String, f32> = fractions
        .iter()
        .map(|(title, fraction)| (title.clone(), fraction.clamp(0.02, 0.9)))
        .collect();
    pref_fractions_replace(&mut prefs, kind, entry);
    save(&prefs);
}

fn pref_fractions_replace(prefs: &mut Prefs, kind: &str, entry: BTreeMap<String, f32>) {
    if entry.is_empty() {
        prefs.column_fractions.remove(kind);
    } else {
        prefs.column_fractions.insert(kind.to_string(), entry);
    }
}

pub fn reset_columns(kind: &str) {
    let Ok(mut prefs) = store().lock() else {
        return;
    };
    prefs.hidden.remove(kind);
    prefs.column_fractions.remove(kind);
    save(&prefs);
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};

    #[test]
    fn preferences_round_trip() {
        let prefs = decode(
            r#"{"columns":{"Deployment":["Labels","Images"]},"prometheus_url":"http://localhost:9090","prometheus_auto":false,"kubeconfig_files":["C:////kube////team.yaml"],"pinned":["acme.hello/board"],"detail_width":580,"ai_width":520,"column_fractions":{"Pod":{"Name":0.7,"CPU":0.3}}}"#,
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
        assert_eq!(prefs.column_fractions["Pod"]["Name"], 0.7);
        assert_eq!(prefs.column_fractions["Pod"]["CPU"], 0.3);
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
        assert_eq!(again.column_fractions["Pod"]["Name"], 0.7);
    }

    #[test]
    fn a_broken_or_foreign_file_degrades_to_defaults() {
        assert!(decode("not json").hidden.is_empty());
        assert!(decode(r#"{"windows":{"x":1}}"#).hidden.is_empty());
        assert!(decode(r#"{"columns":{"Pod":"nope"}}"#).hidden.is_empty());
    }
}
