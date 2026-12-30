#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

/// A shortcut with ⌘ on macOS and with Ctrl on other systems.
macro_rules! secondary {
    ($key:literal) => { if cfg!(target_os = "macos") { concat!("cmd-", $key) } else { concat!("ctrl-", $key) } };
}

#[cfg(all(feature = "engine-gpui", feature = "engine-fast"))]
compile_error!("Choose one engine: use `--no-default-features` with `engine-fast`.");

mod act;
#[allow(clippy::print_stdout, clippy::print_stderr, reason = "the benchmark prints its result")]
mod bench;
mod cards;
mod chart;
mod charts;
mod cluster;
mod commands;
mod denied;
mod dock;
mod drawer;
mod edit;
mod forms;
mod forwards;
mod helm;
mod icons;
mod import;
mod list;
mod logs;
mod metrics;
mod overview;
mod place;
mod preferences;
mod repositories;
mod shell;
mod store;
mod terminal;
mod theme;
#[cfg(target_os = "macos")]
mod tray;
mod ui;

use std::borrow::Cow;
use std::io::IsTerminal as _;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;
use tracing::level_filters::LevelFilter;
use tracing::warn;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;

#[cfg(all(target_os = "linux", feature = "mimalloc"))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The icons of Freelens, then the ones of GPUI Kit.
struct Assets;

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        fn icon(path: &str) -> Option<&'static [u8]> {
            match path {
                $(concat!("icons/", $name, ".svg") => Some(include_bytes!(concat!("../../../assets/icons/", $name, ".svg"))),)*
                _ => None,
            }
        }
    };
}

icons!(
    "arrow-spinner", "configuration", "crane", "group", "helm", "install", "kube", "license", "logout", "nodes",
    "notice", "push_off", "push_pin", "spinner", "ssh", "storage", "terminal", "user", "users", "wheel", "workloads",
    // Glyphs of the Material Icons font for the menus, which take only drawings.
    "autorenew", "history", "refresh", "bug_report", "create", "delete", "delete_forever", "delete_sweep", "edit", "insert_drive_file", "open_in_browser", "open_with", "pageview",
    "pause_circle_filled", "play_arrow", "play_circle_filled", "play_circle_outline", "star", "stop", "subject",
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match icon(path) {
            Some(bytes) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

const FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/Roboto-Light.ttf"),
    include_bytes!("../../../assets/fonts/Roboto-LightItalic.ttf"),
    include_bytes!("../../../assets/fonts/Roboto-Regular.ttf"),
    include_bytes!("../../../assets/fonts/Roboto-Bold.ttf"),
    include_bytes!("../../../assets/fonts/MaterialIcons-Regular.ttf"),
    include_bytes!("../../../assets/fonts/RobotoMonoNerdFont-Regular.ttf"),
];

fn options(cx: &App) -> WindowOptions {
    WindowOptions {
        #[cfg(target_os = "linux")]
        app_id: Some("rens".into()),
        #[cfg(target_os = "linux")]
        icon: Some(std::sync::Arc::new(image::load_from_memory(include_bytes!("../../../assets/app/rens.png")).expect("Rens icon").into_rgba8())),
        window_bounds: Some(WindowBounds::centered(None, size(px(1440.), px(900.)), cx)),
        titlebar: Some(TitlebarOptions {
            title: Some("Rens".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.), px(13.))),
        }),
        ..Default::default()
    }
}

/// The options of a window with the top bar of Rens. On Linux it also has the buttons of the window,
/// so the desktop must not add a title bar above it.
fn options_with_bar(cx: &App) -> WindowOptions {
    let mut options = WindowOptions { window_decorations: cfg!(target_os = "linux").then_some(WindowDecorations::Client), ..options(cx) };
    if let Some(place) = &store::store(cx).read(cx).state.window {
        let (display, bounds) = place::again(place, cx);
        (options.display_id, options.window_bounds) = (display, Some(bounds));
    }
    options
}

/// Why the app could not start.
struct Refused(SharedString);

impl Global for Refused {}

/// Tells why the app could not start. It has no settings and no theme.
struct Refusal;

impl Render for Refusal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quit = Button::new("quit").primary().label("Quit").on_click(|_, _, cx| cx.quit());
        let text = div().id("reason").flex_1().overflow_y_scroll().child(cx.global::<Refused>().0.clone());
        div().size_full().flex().flex_col().gap(px(16.)).p(px(24.)).pt(px(48.)).bg(cx.theme().background).text_color(cx.theme().foreground).child(text).child(div().flex().justify_end().child(quit))
    }
}

fn open_refusal(cx: &mut App) {
    // A shortcut and a click on the Dock come here again.
    if !cx.windows().is_empty() {
        return;
    }
    let options = WindowOptions { window_bounds: Some(WindowBounds::centered(None, size(px(480.), px(220.)), cx)), ..options(cx) };
    let made = |window: &mut Window, cx: &mut App| {
        window.on_window_should_close(cx, |_, cx| {
            cx.quit();
            true
        });
        cx.new(|_| Refusal)
    };
    gpui_kit::open_window(options, cx, made).detach_and_log_err(cx);
}

/// Opens the window of the app.
fn open_main(cx: &mut App) {
    if cx.has_global::<Refused>() {
        return open_refusal(cx);
    }
    gpui_kit::open_window(options_with_bar(cx), cx, |window, cx| cx.new(|cx| shell::Shell::new(window, cx))).detach_and_log_err(cx);
}

/// Rens writes its messages to stderr. `RENS_LOG` sets the level, such as `debug`.
/// Messages of the libraries stay out, because they can hold private text.
fn start_log() {
    let wanted = std::env::var("RENS_LOG").unwrap_or_default();
    let level = wanted.parse::<LevelFilter>();
    // The name of each crate of Rens starts with this.
    let own = Targets::new().with_target("rens", level.as_ref().copied().unwrap_or(LevelFilter::INFO));
    let lines = tracing_subscriber::fmt::layer().with_writer(std::io::stderr).with_ansi(std::io::stderr().is_terminal());
    tracing_subscriber::registry().with(lines.with_filter(own)).init();
    if level.is_err() && !wanted.is_empty() {
        warn!(wanted, "RENS_LOG is not a level. Use off, error, warn, info, debug or trace");
    }
}

fn init_keys(cx: &mut App) {
    dock::bind_keys(cx);
    logs::bind_keys(cx);
    commands::init(cx);
    // The last one wins when a shortcut of the app has the same keys.
    terminal::bind_keys(cx);
}

fn main() {
    start_log();
    // mimalloc keeps the freed memory of a closed list until a later call gives it back. Without this thread it kept 63 MB, not 31 MB.
    #[cfg(all(target_os = "linux", feature = "mimalloc"))]
    if let Err(error) = std::thread::Builder::new().name("rens-memory".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(10));
            mimalloc::collect(false);
        }
    }) {
        warn!(%error, "cannot start the thread that gives memory back");
    }
    // macOS makes the strokes of light text thicker. Freelens turns that off, and so does this setting of the app.
    #[cfg(target_os = "macos")]
    objc2_foundation::NSUserDefaults::standardUserDefaults().setInteger_forKey(0, objc2_foundation::ns_string!("AppleFontSmoothing"));
    let app = gpui_kit::application().with_assets(Assets);
    // On macOS the app goes on without a window. A click on its icon opens one again.
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_main(cx);
        }
    });
    app.run(|cx| {
        gpui_kit::init(cx);
        init_keys(cx);
        if let Err(error) = cx.text_system().add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect()) {
            warn!(%error, "cannot load the fonts");
        }
        let started = store::init(cx).and_then(|()| theme::load(&store::store(cx).read(cx).state.preferences.clone(), "", cx));
        if let Err(error) = started {
            warn!(%error, "Rens cannot start");
            cx.set_global(Refused(error.to_string().into()));
            return open_refusal(cx);
        }
        if std::env::args().any(|a| a == "--bench") {
            gpui_kit::open_window(options(cx), cx, |window, cx| cx.new(|cx| bench::Bench::new(window, cx))).detach_and_log_err(cx);
        } else {
            #[cfg(target_os = "macos")]
            {
                let show = |cx: &mut App| tray::show(store::store(cx).read(cx).state.preferences.show_tray_icon, cx);
                show(cx);
                cx.observe(&store::store(cx), move |_, cx| show(cx)).detach();
            }
            open_main(cx);
        }
    });
}
