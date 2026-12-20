//! Cairn — a Kubernetes IDE.
//!
//! The window is a workbench over a running composition: a cluster component, a
//! catalog component and one fiber per open pane. Nothing in the process is
//! rebuilt when a pane opens or closes; the runtime reverts what the pane
//! installed and the rest keeps running.

mod app;
mod port_forward;
mod prefs;
mod startup;
mod state;
mod views;

fn main() {
    // This binary stays a console-subsystem executable so `--version`,
    // `--diagnose` and `--help` keep working synchronously from a terminal.
    // A plain launch (double-click) has no CLI argument; Windows created a
    // console for it anyway, so hide and release that console before the
    // window appears. The shell's own console is untouched because this
    // process only detaches itself.
    #[cfg(windows)]
    if std::env::args_os().len() == 1 {
        hide_own_console();
    }

    // Before anything else: a failure from here on has somewhere to go.
    startup::install_panic_hook();
    startup::init_logging();
    // Discovery runs before the window exists, and every caller of it
    // (settings, the session menu, the cluster component) must see the files
    // the operator named in a previous run.
    prefs::apply_kubeconfig_files();

    if let Some(argument) = std::env::args().nth(1) {
        match argument.as_str() {
            "--version" | "-V" => {
                println!("Cairn {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--diagnose" => {
                // Deliberately does not open a window: this is what a user runs
                // when the window will not open, so it must not depend on one.
                println!("{}", startup::diagnose());
                return;
            }
            "--help" | "-h" => {
                println!(
                    "Cairn {}\n\n\
                     Usage: Cairn [--diagnose] [--version]\n\n  \
                     --diagnose  print renderer and environment details, no window\n  \
                     --version   print the version\n\n\
                     Environment:\n  \
                     CAIRN_CONNECT=demo   use the simulated cluster\n  \
                     CAIRN_WINDOW=WxH     open windowed at that size\n  \
                     CAIRN_LOG=debug      more logging (startup.log next to the prefs)",
                    env!("CARGO_PKG_VERSION")
                );
                return;
            }
            _ => {}
        }
    }

    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    // Follow the macOS convention: closing the last window leaves the process
    // alive in the dock (GPUI's default QuitMode::Explicit on macOS), and
    // clicking the icon again must bring the workbench back. GPUI calls this
    // callback from applicationShouldHandleReopen: only when no windows are
    // visible, so rebuild one using the same scale/bounds logic as launch. The
    // guard avoids a duplicate if reopen races with a still-closing window.
    // Registered on `Application` (not `App`) because run() consumes it — hence
    // binding before run().
    app.on_reopen(|cx| {
        if crate::app::window_count(cx) == 0 {
            startup::open_workbench_from_env(cx);
        }
    });
    app.run(|cx| {
        gpui_kit::init(cx);
        cairn_ui::theme::init(cx);
        startup::open_workbench_from_env(cx);
    });
}

/// Hide the console Windows allocated for this console-subsystem process, then
/// detach from it. Doing both matters: hiding avoids a visible flash, detaching
/// lets the console close instead of staying alive next to the window.
#[cfg(windows)]
fn hide_own_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleWindow() -> *mut core::ffi::c_void;
        fn GetConsoleProcessList(processes: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(window: *mut core::ffi::c_void, command: i32) -> i32;
    }
    const SW_HIDE: i32 = 0;
    unsafe {
        let console = GetConsoleWindow();
        if console.is_null() {
            return;
        }
        // If a shell is attached, this is the terminal's console, not one
        // Windows created for a double-click. Leaving it alone keeps the
        // operator's own window visible; only a console owned solely by this
        // process is ours to hide and close.
        let mut processes = [0u32; 2];
        if GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) <= 1 {
            ShowWindow(console, SW_HIDE);
            FreeConsole();
        }
    }
}
