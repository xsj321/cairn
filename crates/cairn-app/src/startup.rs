//! What runs before there is a window, and what happens when there never is one.
//!
//! A GUI app that cannot open its window has nowhere to explain itself. Printing
//! to stderr is enough for whoever launched it from a terminal and useless for
//! whoever double-clicked an icon; the console flashes and the process is gone.
//! So a startup failure goes to three places at once: stderr, a log file the
//! user can send, and a message box.
//!
//! The exit is deliberate. GPUI's run loop lives for the lifetime of the app and
//! is only stopped when the last window closes — with zero windows ever opened
//! it would sit there forever, a process with no window and no way back. A
//! failed start must end the process, with a non-zero code so scripts notice.

use std::io::Write;
use std::path::PathBuf;

use gpui_kit::{
    App, AppContext, Bounds, Pixels, Size, TitlebarOptions, Window, WindowBounds, WindowOptions,
    px, size,
};

/// Where a support report should live. Next to the preferences, so a user asked
/// for "the Cairn folder" has one place to look. `CAIRN_LOG_DIR` overrides it,
/// which is what the screenshot script uses to keep runs out of the real
/// profile.
pub fn log_path() -> Option<PathBuf> {
    let dir = if let Some(dir) = std::env::var_os("CAIRN_LOG_DIR") {
        let dir = PathBuf::from(dir);
        if dir.as_os_str().is_empty() {
            return None;
        }
        dir
    } else if let Some(dir) = std::env::var_os("CAIRN_CONFIG_DIR") {
        let dir = PathBuf::from(dir);
        if dir.as_os_str().is_empty() {
            return None;
        }
        dir
    } else {
        #[cfg(windows)]
        let base = std::env::var_os("APPDATA").map(PathBuf::from);
        #[cfg(target_os = "macos")]
        let base = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Library").join("Logs"));
        #[cfg(not(any(windows, target_os = "macos")))]
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")));
        base.map(|dir| dir.join("cairn"))?
    };
    Some(dir.join("startup.log"))
}

/// Append a titled section. Best effort by design: a read-only profile must not
/// stop the report from reaching stderr and the dialog, which is where the user
/// actually reads it.
pub fn append_to_log(title: &str, body: &str) {
    let mut text = format!("== {} {title} ==\n", stamp());
    text.push_str(body);
    text.push('\n');
    append_raw(&text);
}

fn append_raw(text: &str) {
    let Some(path) = log_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    let _ = file.write_all(text.as_bytes());
}

/// Keep the log bounded without a rotation scheme: at startup, a file past the
/// limit is moved aside once. Anything older is worth less than the last run.
const LOG_LIMIT: u64 = 1 << 20;

pub fn init_logging() {
    if let Some(path) = log_path()
        && std::fs::metadata(&path).is_ok_and(|meta| meta.len() > LOG_LIMIT)
    {
        let _ = std::fs::rename(&path, path.with_extension("prev.log"));
    }

    static LOGGER: Logger = Logger;
    let level = match std::env::var("CAIRN_LOG").unwrap_or_default().as_str() {
        "trace" => log::LevelFilter::Trace,
        "debug" => log::LevelFilter::Debug,
        _ => log::LevelFilter::Info,
    };
    // gpui logs the adapter it picked, which is the first thing to know when a
    // window fails to appear. Nothing else installs a logger, but the call is
    // not assumed to succeed: a duplicate logger must not abort startup.
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(level);

    log::info!(
        "cairn {} starting (pid {}, {})",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        if cfg!(debug_assertions) {
            "debug assertions on"
        } else {
            "release"
        }
    );
    if cfg!(debug_assertions) {
        log::warn!(
            "debug assertions are on: gpui will compile its HLSL at startup from the build machine's cargo registry path, so this binary only starts on the machine that built it"
        );
    }
}

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "{} {} {}: {}\n",
            stamp(),
            record.level(),
            record.target(),
            record.args()
        );
        let _ = std::io::stderr().write_all(line.as_bytes());
        append_raw(&line);
    }

    fn flush(&self) {}
}

/// The last few things the operator did, kept so a crash report says *which*
/// action died rather than only where the panic happened.
///
/// A panic and an access violation leave different evidence, and neither names
/// the click that caused it. Twelve short strings cost nothing to keep and are
/// the difference between "it crashed" and "it crashed while switching to
/// context `prod` with the drawer open".
static BREADCRUMBS: std::sync::OnceLock<std::sync::Mutex<std::collections::VecDeque<String>>> =
    std::sync::OnceLock::new();

fn breadcrumbs() -> &'static std::sync::Mutex<std::collections::VecDeque<String>> {
    BREADCRUMBS.get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::new()))
}

/// Record one user-visible action. Called from the paths that can crash.
pub fn note(action: impl Into<String>) {
    let Ok(mut trail) = breadcrumbs().lock() else {
        return;
    };
    if trail.len() == 16 {
        trail.pop_front();
    }
    trail.push_back(format!("{} {}", stamp(), action.into()));
}

fn trail() -> String {
    let Ok(trail) = breadcrumbs().lock() else {
        return String::new();
    };
    if trail.is_empty() {
        return "  (nothing recorded)\n".to_string();
    }
    trail
        .iter()
        .map(|line| format!("  {line}\n"))
        .collect::<String>()
}

/// A panic before the window exists is the same problem as a failed window:
/// nobody sees it. This replaces the default hook, so the message is logged and
/// shown before the process ends.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut body = format!("{info}");
        // Always, not on request: a crash report without a stack is a guess, and
        // the cost is a few kilobytes in a log nobody reads until something
        // breaks.
        body.push_str("\n\nrecent actions:\n");
        body.push_str(&trail());
        body.push_str("\nbacktrace:\n");
        body.push_str(&format!("{}", std::backtrace::Backtrace::force_capture()));
        append_to_log("panic", &body);
        eprintln!("cairn: {body}");
        alert("Cairn stopped unexpectedly", &body);
        previous(info);
    }));
}

/// Open the workbench from the current environment and display.
///
/// Shared by the initial launch and the macOS reopen callback so both compute
/// scale and bounds the same way: the configured multiplier wins, zero means
/// automatic from the logical display height, and `CAIRN_WINDOW` can force a
/// fixed size. Recomputing on reopen matters when the app is reopened on a
/// different display than the one it was closed on.
pub fn open_workbench_from_env(cx: &mut App) {
    let auto = cx
        .primary_display()
        .map(|display| {
            cairn_ui::theme::auto_scale_for_height(f32::from(display.bounds().size.height))
        })
        .unwrap_or(1.0);
    let configured = crate::prefs::ui_scale();
    cairn_ui::theme::set_ui_scale(if configured > 0.0 { configured } else { auto });

    let requested = std::env::var("CAIRN_WINDOW").ok().and_then(|spec| {
        let (w, h) = spec.split_once('x')?;
        Some(size(px(w.parse::<f32>().ok()?), px(h.parse::<f32>().ok()?)))
    });
    let bounds = Bounds::centered(
        None,
        requested.unwrap_or(size(px(1440.0), px(880.0))),
        cx,
    );
    open_workbench(cx, bounds, requested);
}

/// Open the workbench, or say why it could not be opened and exit.
///
/// There is no retry here. The only knob GPUI exposes for a renderer that fails
/// (`GPUI_DISABLE_DIRECT_COMPOSITION`) is read from the environment while the
/// window is created, and the one moment it is safe to write the environment is
/// before the platform starts — which is this function's caller, not this
/// function. The message points at it instead of pretending to try.
pub fn open_workbench(cx: &mut App, bounds: Bounds<Pixels>, requested: Option<Size<Pixels>>) {
    let options = || WindowOptions {
        window_bounds: Some(match requested {
            Some(_) => WindowBounds::Windowed(bounds),
            None => WindowBounds::Maximized(bounds),
        }),
        titlebar: Some(TitlebarOptions {
            title: Some("Cairn".into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        ..Default::default()
    };
    let build = |window: &mut Window, cx: &mut App| {
        cx.new(|cx| crate::app::Cairn::new(window, cx))
    };
    match gpui_kit::open_window(options(), cx, build) {
        Ok(_) => log::info!("window opened"),
        Err(error) => fail("failed to open window", &format!("{error:#}")),
    }
}

fn fail(context: &str, chain: &str) -> ! {
    let log = log_path();
    append_to_log(context, chain);
    eprintln!("cairn: {context}: {chain}");
    let body = format!(
        "Cairn could not create its window.\n\n\
         {chain}\n\n\
         Cairn draws with Direct3D 11 through GPUI, so this is the GPU layer. \
         It needs a display driver with Direct3D 11 support; a virtual machine, \
         a Remote Desktop session, or a machine with only the Microsoft Basic \
         Display Adapter fails here.\n\n\
         Things worth trying:\n\
         - install or update the graphics driver\n\
         - run on the physical desktop instead of over Remote Desktop\n\
         - start with GPUI_DISABLE_DIRECT_COMPOSITION=1 to rule out \
         DirectComposition\n\n\
         Details were written to:\n{}",
        log.map(|path| path.display().to_string())
            .unwrap_or_else(|| "(no writable profile directory)".to_string())
    );
    alert("Cairn could not start", &body);
    std::process::exit(1);
}

/// A message box for the person in front of the screen, and nothing for a
/// script. `CAIRN_NO_DIALOG=1` keeps automation from blocking on it.
pub fn alert(title: &str, body: &str) {
    if std::env::var_os("CAIRN_NO_DIALOG").is_some() {
        return;
    }
    #[cfg(windows)]
    win::message_box(title, body);
    #[cfg(not(windows))]
    let _ = (title, body);
}

/// Everything a support request needs, without opening a window.
pub fn diagnose() -> String {
    let mut lines = vec![
        format!("Cairn {}", env!("CARGO_PKG_VERSION")),
        format!(
            "profile: {} (debug assertions {})",
            if cfg!(debug_assertions) { "debug" } else { "release" },
            if cfg!(debug_assertions) { "on" } else { "off" }
        ),
    ];
    lines.push(if cfg!(debug_assertions) {
        "shaders: compiled at startup from $CARGO_MANIFEST_DIR/src/shaders.hlsl — this build only starts on the machine that produced it".to_string()
    } else {
        "shaders: embedded at build time".to_string()
    });
    lines.push(format!(
        "exe: {}",
        std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|error| format!("<unavailable: {error}>"))
    ));
    lines.push(format!(
        "log: {}",
        log_path()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "<no writable profile directory>".to_string())
    ));
    lines.push(format!(
        "cluster: {}",
        std::env::var("CAIRN_CONNECT").unwrap_or_else(|_| "kubeconfig".to_string())
    ));
    lines.push(format!(
        "window: {}",
        std::env::var("CAIRN_WINDOW").unwrap_or_else(|_| "maximized".to_string())
    ));

    #[cfg(windows)]
    {
        lines.push(format!(
            "session: {}, screen {}x{}",
            if win::metric(win::SM_REMOTESESSION) != 0 {
                "remote (RDP)"
            } else {
                "local"
            },
            win::metric(win::SM_CXSCREEN),
            win::metric(win::SM_CYSCREEN)
        ));
        let mut dlls = Vec::new();
        for dll in ["d3d11.dll", "dxgi.dll", "dcomp.dll", "d3dcompiler_47.dll"] {
            dlls.push(format!(
                "{dll} {}",
                if win::library_present(dll) {
                    "ok"
                } else {
                    "MISSING"
                }
            ));
        }
        lines.push(format!("directx: {}", dlls.join(", ")));
    }
    #[cfg(not(windows))]
    lines.push("session: not Windows".to_string());

    lines.join("\n")
}

/// `2026-12-02 08:41:07Z`, so a log the user mails in can be lined up with
/// whatever else happened. UTC on purpose: no timezone database, no DST rules.
fn stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    pub const SM_CXSCREEN: i32 = 0;
    pub const SM_CYSCREEN: i32 = 1;
    pub const SM_REMOTESESSION: i32 = 0x1000;

    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;
    const MB_SETFOREGROUND: u32 = 0x0001_0000;
    const MB_TOPMOST: u32 = 0x0004_0000;

    // Raw bindings rather than the `windows` crate: three calls do not justify
    // a dependency, and these are stable since Windows 2000.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(hwnd: *mut c_void, text: *const u16, caption: *const u16, flags: u32) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(path: *const u16) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }

    pub fn message_box(title: &str, body: &str) {
        let title = wide(title);
        let body = wide(body);
        // SAFETY: both strings are NUL-terminated and outlive the call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                body.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
            );
        }
    }

    pub fn metric(index: i32) -> i32 {
        // SAFETY: GetSystemMetrics has no preconditions.
        unsafe { GetSystemMetrics(index) }
    }

    /// Whether a DLL can be loaded at all. This is not "is DirectX present":
    /// it answers the narrower question a support report asks — does the OS
    /// have the module, or is the machine missing a component outright.
    pub fn library_present(name: &str) -> bool {
        let name = wide(name);
        // SAFETY: the name is NUL-terminated; a handle we own is released.
        unsafe {
            let module = LoadLibraryW(name.as_ptr());
            if module.is_null() {
                return false;
            }
            FreeLibrary(module);
            true
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::stamp;

    #[test]
    fn the_stamp_looks_like_a_utc_timestamp() {
        let stamp = stamp();
        assert_eq!(stamp.len(), 20, "{stamp}");
        assert!(stamp.ends_with('Z'), "{stamp}");
        let (date, time) = stamp.split_once(' ').expect("date and time");
        let date: Vec<&str> = date.split('-').collect();
        assert_eq!(date.len(), 3, "{stamp}");
        assert_eq!(date[0].len(), 4, "{stamp}");
        let time: Vec<&str> = time.split(':').collect();
        assert_eq!(time.len(), 3, "{stamp}");
        // A year before 2024 means the civil-date arithmetic went wrong: this
        // test would only run on a machine whose clock is already broken.
        assert!(date[0] >= "2024", "{stamp}");
    }
}
