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

use gpui_kit::{Bounds, px, size};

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

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            cairn_ui::theme::init(cx);
            // Scale the workbench for the display it opens on. The configured
            // multiplier wins; zero means automatic, keyed to the logical height.
            let auto = cx
                .primary_display()
                .map(|display| {
                    cairn_ui::theme::auto_scale_for_height(f32::from(
                        display.bounds().size.height,
                    ))
                })
                .unwrap_or(1.0);
            let configured = prefs::ui_scale();
            cairn_ui::theme::set_ui_scale(if configured > 0.0 { configured } else { auto });

            // Size to the display we actually have: an IDE that opens larger than
            // the screen is an IDE whose status bar you never see.
            // A fixed size is useful for documentation screenshots and for
            // environments whose virtual screen is larger than the visible
            // framebuffer: CAIRN_WINDOW=1200x760.
            let requested = std::env::var("CAIRN_WINDOW").ok().and_then(|spec| {
                let (w, h) = spec.split_once('x')?;
                Some(size(px(w.parse::<f32>().ok()?), px(h.parse::<f32>().ok()?)))
            });
            let bounds = Bounds::centered(
                None,
                requested.unwrap_or(size(px(1440.0), px(880.0))),
                cx,
            );

            startup::open_workbench(cx, bounds, requested);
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
