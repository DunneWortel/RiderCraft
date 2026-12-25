#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod build;
mod clangd;
mod cleanup;
mod configuration;
mod coverage;
mod csharp;
mod database;
mod debug;
mod document;
mod docker;
mod dotnet;
mod editing;
mod files;
mod find;
mod git;
mod http;
mod hierarchy;
mod icons;
mod indent;
mod inspections;
mod keymaps;
mod kinds;
mod local_history;
mod lldb;
mod look;
mod lsp;
mod markup;
mod market;
mod mask;
mod offers;
mod packages;
mod paint;
mod panes;
mod processes;
mod timeline;
mod plugins;
mod profiler;
mod publish;
mod question;
mod recent;
mod scratches;
mod search;
mod settings;
mod snapshot;
mod snippets;
mod solution;
mod sources;
mod steps;
mod symbols;
mod terminal;
mod testing;
mod tools;
mod unreal;
mod unreal_link;
mod unreal_log;
mod usages;
mod workspace;

use std::path::PathBuf;

use gpui_kit::component::TitleBar;
use gpui_kit::*;

use workspace::Workspace;

/// For X11. Windows takes the icon from the program, see `build.rs`.
#[cfg(target_os = "linux")]
fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    let png = include_bytes!("../assets/app-icon/ridercraft.png");
    Some(image::load_from_memory(png).ok()?.into_rgba8().into())
}

/// A script that starts this in the background makes it ignore Ctrl+C, and
/// with it all programs that are run from here.
#[cfg(windows)]
fn hear_interrupts() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: *const std::ffi::c_void, add: i32) -> i32;
    }
    // SAFETY: without a handler this only sets a flag of the process.
    unsafe { SetConsoleCtrlHandler(std::ptr::null(), 0) };
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    if std::env::args_os().nth(1).is_some_and(|argument| argument == debug::SERVE) {
        return debugger::serve();
    }
    #[cfg(windows)]
    hear_interrupts();
    // `ridercraft App.sln`, a project, or a folder that holds one.
    let target: Option<PathBuf> =
        std::env::args_os().nth(1).and_then(|a| std::path::absolute(a).ok());

    gpui_kit::application().with_assets(look::Assets).run(move |cx| {
        gpui_kit::init(cx);
        look::apply(cx);
        question::ask_inside(cx);
        let reopens = settings::Settings::of(cx).reopen;
        let target = target.or_else(|| settings::last_solution().filter(|_| reopens));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1360.), px(860.)), cx)),
            window_min_size: Some(size(px(640.), px(400.))),
            #[cfg(target_os = "linux")]
            icon: window_icon(),
            app_id: Some("ridercraft".into()),
            ..TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(options, cx, |window, cx| {
            window.set_window_title("RiderCraft");
            cx.new(|cx| Workspace::new(target, window, cx))
        });
        cx.spawn(async move |_| {
            opened.await.expect("open window");
        })
        .detach();
        cx.activate(true);
    });
}
