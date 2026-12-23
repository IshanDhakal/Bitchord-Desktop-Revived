#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Pre-existing upstream lints are allowed; the fork's own code keeps clippy clean.
#![allow(warnings)]
#![allow(clippy::all)]
#![allow(deprecated)]
// First: its tr! is used everywhere after.
#[macro_use]
mod i18n;
mod appicon;
mod artist_signature;
mod autostart;
mod canvas;
mod fullscreen;
mod hls;
mod proxy;
mod renderer;
mod recognize;
mod airplay;
mod art;
mod audio;
mod backend;
mod bidi;
mod cache;
mod connect;
mod firewall;
mod deeplink;
mod destination;
mod discord;
mod discord_artwork;
mod discord_link;
mod dash;
#[cfg(target_os = "macos")]
mod native_atmos;
mod downloads;
mod hires;
mod images;
mod jam;
mod innertube;
mod jsc;
mod lastfm;
mod listenbrainz;
mod link;
mod mochy_link;
mod listening;
mod local;
mod logging;
mod login;
mod lyrics;
mod media;
mod model;
mod motion;
mod node;
mod notify;
mod occluded;
mod open;
mod opus;
mod playlist_export;
mod preset;
mod providers;
mod recommend;
mod shader;
mod sources;
mod sponsorblock;
mod stream;
mod theme;
mod transfer;
mod translate;
mod transition;
mod trim;
mod tray;
mod turnstile;
mod ui;
mod update;
mod vault;
mod video;
mod webmusic;
mod ytdlp;
mod ytm;
mod ytmapi;

use std::sync::{Arc, OnceLock};

use crossbeam_channel::unbounded;

/// Window size on first launch, and the smallest it may be (points).
pub const DEFAULT_SIZE: [f32; 2] = [1200.0, 780.0];
pub const MIN_SIZE: [f32; 2] = [760.0, 480.0];

static RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn main() -> eframe::Result {
    #[cfg(windows)]
    update::wait_for_restart_parent();
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--reset-install-profile")) {
        std::process::exit(match vault::reset_install_profile() {
            Ok(()) => 0,
            Err(_) => 1,
        });
    }
    // glibc gives each thread that allocates its own heap (up to 8 per core), and what a
    // song frees in one isn't reused by the next song's threads: on Linux the app grew a
    // few MB with every song. Two heaps keep the freed memory in use. And big blocks (a
    // song's buffer, its pictures) go back to the system as soon as they're freed: glibc
    // otherwise raises that limit past them after the first one and keeps them in its
    // heaps. Before any thread starts; MALLOC_ARENA_MAX and MALLOC_MMAP_THRESHOLD_ still
    // set them.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: only changes allocator settings, while the process is single-threaded.
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            unsafe { libc::mallopt(libc::M_ARENA_MAX, 2) };
        }
        if std::env::var_os("MALLOC_MMAP_THRESHOLD_").is_none() {
            unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024) };
        }
    }
    // Child-process modes for the webview windows (see login.rs / turnstile.rs).
    let mut args = std::env::args_os().skip(1);
    if let (Some(flag), Some(dir)) = (args.next(), args.next()) {
        if flag == login::FLAG
            || flag == login::SPOTIFY_FLAG
            || flag == login::DISCORD_FLAG
            || flag == login::LISTENBRAINZ_FLAG
            || flag == turnstile::FLAG
        {
            // The parent hands its language as the argument after the profile dir, so
            // the child's own words come in the language picked in Settings — set
            // before the proxy's label can read one.
            let language = args.next().and_then(|arg| arg.into_string().ok());
            i18n::init(language.as_deref());
            // And its proxy setting down through the environment.
            proxy::init(std::path::Path::new(""));
        }
        // Children are separate processes: their warnings and panics land in their
        // own log, not the main one (which the parent holds open).
        if flag == login::FLAG {
            logging::init_child(&data_dir(), "login");
            login::child_main(login::Site::Google, dir.into());
            return Ok(());
        }
        if flag == login::SPOTIFY_FLAG {
            logging::init_child(&data_dir(), "spotify");
            login::child_main(login::Site::Spotify, dir.into());
            return Ok(());
        }
        if flag == login::DISCORD_FLAG {
            logging::init_child(&data_dir(), "discord");
            login::child_main(login::Site::Discord, dir.into());
            return Ok(());
        }
        if flag == login::LISTENBRAINZ_FLAG {
            logging::init_child(&data_dir(), "listenbrainz");
            login::child_main(login::Site::ListenBrainz, dir.into());
            return Ok(());
        }
        if flag == turnstile::FLAG {
            logging::init_child(&data_dir(), "turnstile");
            turnstile::child_main(dir.into());
            return Ok(());
        }
    }
    let x11 = settle_window_system();
    // The single-instance hand-off, before anything slow: the first launch takes the
    // per-user channel and serves it; a later one (the shortcut clicked again, a jam
    // link) finds it taken, hands its message over and exits — or, when the holder
    // turns out to be gone, takes the channel over and carries on. Before `init_logging`,
    // which would truncate the running instance's log file.
    let claim = deeplink::claim();
    let mut show_requested = false;
    let mut handed = false;
    if claim.busy() {
        if let Some(invite) = deeplink::from_args() {
            handed = deeplink::forward(&invite.message());
        } else {
            handed = deeplink::forward_show();
        }
        show_requested = !handed && std::env::args_os().skip(1).any(|a| a == deeplink::SHOW_FLAG);
        if !handed {
            // Nobody answered: the holder died mid-startup. Keep its channel for us.
            deeplink::take_over();
        }
    }
    if handed {
        return Ok(());
    }
    if let Some(code) = deeplink::from_args() {
        deeplink::push(code);
    }
    logging::init(&data_dir());
    if x11 {
        log::info!("window: X11 (XWayland), for Close to tray or Keep on top on Wayland");
    }
    guard_settings(&data_dir());
    if show_requested {
        if claim.busy() {
            // The holder was there but didn't answer; `take_over` has the channel now.
            log::warn!("--show: the running copy didn't answer; starting");
        } else {
            log::info!("--show: no running copy to hand the window to; starting");
        }
    }
    update::clean_portable();
    stream::init_dev_hooks();
    proxy::init(&data_dir());

    // Dev hook: YTM_BACKGROUND opens the window off-screen, unfocused and off the
    // taskbar, so automated test runs don't pop up over whatever the user is doing.
    let background = std::env::var_os("YTM_BACKGROUND").is_some();
    ui::init_titlebar(&data_dir());
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("BitChord")
        .with_app_id("bitchord")
        .with_inner_size(DEFAULT_SIZE)
        .with_min_inner_size(MIN_SIZE)
        // Windows, and Linux where the desktop draws none: the app draws its own title
        // bar (see `ui::titlebar`).
        .with_decorations(!ui::custom_titlebar())
        // macOS: its frame, without its title strip; the traffic lights go on the app's
        // top row (see `ui::titlebar`).
        .with_fullsize_content_view(ui::titlebar_inset())
        .with_titlebar_shown(!ui::titlebar_inset())
        .with_title_shown(!ui::titlebar_inset())
        .with_icon(appicon::get(appicon::load(&data_dir())).icon_data().expect("bundled icons are valid PNGs"));
    if background {
        viewport = viewport.with_position([-4000.0, 0.0]).with_inner_size([1920.0, 1057.0]).with_active(false).with_taskbar(false);
    }
    let renderer = renderer::init(&data_dir());
    // The pill's window is see-through around its shape, which only OpenGL's can be.
    if ui::init_pill(&data_dir(), renderer) {
        viewport = viewport.with_transparent(true);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: match renderer {
            renderer::Renderer::OpenGl => eframe::Renderer::Glow,
            renderer::Renderer::Wgpu => eframe::Renderer::Wgpu,
        },
        persist_window: !background,
        // Settings live with the rest of the data: beside the portable exe, or a
        // YTM_DATA_DIR profile (e.g. a clean signed-out one for screenshots).
        persistence_path: Some(data_dir().join("app.ron")),
        // No MSAA/depth/stencil: egui doesn't need them and they cost VRAM.
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        // Dev hooks: YTM_FPS paces frames itself (see `ui::pace`), so vsync is off;
        // YTM_NO_VSYNC turns it off as a driver forcing it off would.
        glow_options: eframe::egui_glow::GlowConfiguration {
            vsync: std::env::var_os("YTM_FPS").is_none() && std::env::var_os("YTM_NO_VSYNC").is_none(),
            ..Default::default()
        },
        wgpu_options: renderer::wgpu_options(),
        ..Default::default()
    };

    // Set once the window and GPU context are up: a GL error after that (a failed
    // `swap_buffers` an hour in) isn't one at start-up and shouldn't switch renderers.
    let started = std::cell::Cell::new(false);
    let run = eframe::run_native(
        "BitChord",
        options,
        Box::new(|cc| {
            started.set(true);
            // The fallback drew: keep it, as a wgpu failure keeps OpenGL, so later launches
            // don't fail on OpenGL first and Settings shows what's in use.
            if renderer::retry() == Some(renderer::Renderer::Wgpu) && cc.wgpu_render_state.is_some() {
                log::info!("renderer: {} works where OpenGL didn't; keeping it", renderer::api_name());
                let _ = renderer::save(&data_dir(), renderer::Renderer::Wgpu);
            }
            let language = cc.storage.and_then(|s| s.get_string("language")).filter(|l| !l.is_empty());
            // Set the locale before any background work can format its first message.
            i18n::init(language.as_deref());
            let ctx = cc.egui_ctx.clone();
            theme::install_style(&ctx);
            theme::install_fonts(&ctx, "inter");

            // Background threads wake the UI through this; set once the context exists.
            static CTX: OnceLock<egui::Context> = OnceLock::new();
            let _ = CTX.set(ctx.clone());
            let wake = || {
                if let Some(c) = CTX.get() {
                    c.request_repaint();
                }
            };

            // Jam links from later launches arrive over the channel claimed at startup:
            // this is where their wake-up meets the UI.
            deeplink::set_wake(Arc::new(move || wake()));
            // Before the first frame, which then draws in the desktop's light or dark style.
            #[cfg(target_os = "linux")]
            theme::follow_system_scheme(wake);
            // Whether song notifications can show here (Windows: a Start menu entry).
            notify::look_up();
            // Keep `bitchord:` links pointing at this copy; dev builds leave it alone
            // (even with YTM_UPDATE_FORCE).
            if update::installed() && !cfg!(debug_assertions) {
                deeplink::register_protocol();
            }

            let volume = cc
                .storage
                .and_then(|s| s.get_string("volume"))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.8f32);
            // The slider is logarithmic unless turned off. A volume saved before that
            // existed was linear: move it to where it sounds the same.
            let log_setting = cc.storage.and_then(|s| s.get_string("log_volume"));
            let log_volume = log_setting.as_deref().is_none_or(|v| v == "1");
            let volume = if log_setting.is_none() { volume.cbrt() } else { volume };
            let ytm_mute = std::env::var_os("YTM_MUTE").is_some();
            // Dev hook: YTM_MUTE starts silent and never persists the volume.
            let volume = if ytm_mute { 0.0 } else { volume };

            let device = destination::Destination::parse(&cc.storage.and_then(|s| s.get_string("output_device")).unwrap_or_default());
            let output_mode = cc
                .storage
                .and_then(|s| s.get_string("output_mode"))
                .map(|v| audio::OutputMode::from_key(&v))
                .unwrap_or_default();
            let asio_device = cc
                .storage
                .and_then(|s| s.get_string("asio_device"))
                .filter(|v| !v.is_empty());
            let bit_perfect = cc.storage.and_then(|s| s.get_string("bit_perfect")).is_none_or(|v| v == "1");
            let lock_volume = cc.storage.and_then(|s| s.get_string("lock_volume")).is_some_and(|v| v == "1");
            // Before the audio engine, which looks for picked network speakers if it may.
            destination::set_allowed(cc.storage.and_then(|s| s.get_string("local_network")).is_some_and(|v| v == "1"));

            let (audio_tx, audio_rx) = unbounded();
            let audio = audio::spawn_with_config(
                volume,
                log_volume,
                audio::OutputConfig {
                    destination: device,
                    mode: output_mode,
                    asio_device,
                    bit_perfect,
                    lock_volume: lock_volume && !ytm_mute,
                },
                audio_tx,
                wake,
            );

            let data_dir = data_dir();
            let (resp_tx, resp_rx) = unbounded();
            let backend = backend::Backend::new(data_dir, resp_tx, audio.clone(), Arc::new(wake))?;

            egui_extras::install_image_loaders(&ctx);
            ctx.add_bytes_loader(Arc::new(images::HttpImages::new(backend.clone())));

            // Which GL driver this is, for reports of drawing problems (Windows on ARM runs
            // GL through Mesa's D3D12 layer), and for the title bar's driver workaround, which
            // has to tell one Intel chip's driver from another's.
            let gl_vendor = cc.gl.as_ref().map(|gl| {
                use eframe::glow::HasContext;
                // SAFETY: plain string queries on the current context.
                let (vendor, renderer, version) = unsafe { (gl.get_parameter_string(eframe::glow::VENDOR), gl.get_parameter_string(eframe::glow::RENDERER), gl.get_parameter_string(eframe::glow::VERSION)) };
                log::info!("gl: {renderer} ({version}, {vendor})");
                format!("{renderer} ({vendor})")
            });

            let (media_tx, media_rx) = unbounded();
            if let Some(h) = hwnd(cc) {
                audio::set_hwnd(h as isize);
                appicon::set_hwnd(h);
                fullscreen::set_hwnd(h);
                ui::set_titlebar_hwnd(h, gl_vendor.as_deref());
                ui::set_mini_hwnd(h);
                // eframe sets only the small icon; the taskbar button wants the big one.
                appicon::set_window_icon(appicon::get(appicon::load(backend.data_dir())));
            }
            #[cfg(target_os = "macos")]
            if let Ok(h) = raw_window_handle::HasWindowHandle::window_handle(cc)
                && let raw_window_handle::RawWindowHandle::AppKit(h) = h.as_raw()
            {
                ui::set_titlebar_view(h.ns_view.as_ptr());
            }
            #[cfg(target_os = "macos")]
            ui::init_macos_menu(wake);
            let media = Some(media::Media::new(hwnd(cc), media_tx, media::Direct::new(audio.clone()), wake));

            if let Some(rs) = &cc.wgpu_render_state {
                let info = rs.adapter.get_info();
                log::info!("wgpu: {} ({:?}, driver {} {})", info.name, info.backend, info.driver, info.driver_info);
            }
            // The animated background needs the GPU context; without it the UI falls back
            // to a flat gradient.
            let shader = std::env::var_os("YTM_NO_SHADER").is_none();
            let bg = match (&cc.gl, &cc.wgpu_render_state) {
                (Some(gl), _) if shader => shader::Background::new(gl).map_err(|e| log::warn!("background shader unavailable: {e:#}")).ok(),
                (_, Some(rs)) if shader => Some(shader::Background::new_wgpu(rs)),
                _ => None,
            };
            // The glass surfaces' blur backend, matched to the renderer this run draws
            // with; a context that won't support it leaves the surfaces frosted without
            // blur (ui/glass.rs).
            let glass = ui::glass::Glass::install(&ctx, cc.gl.as_deref(), cc.wgpu_render_state.as_ref());

            Ok(Box::new(ui::App::new(
                backend,
                audio,
                ui::Channels { resp_rx, audio_rx, media_rx },
                media,
                bg,
                glass,
                // `--no-tray`: a session with "Close to tray" off, so × quits for real
                // (for when the tray icon can't be trusted).
                std::env::args_os().skip(1).any(|a| a == deeplink::NO_TRAY_FLAG),
                cc.storage,
            )))
        }),
    );
    // Start a fresh process on the other renderer: eframe's event loop and GPU state
    // cannot be reset after a failed start. Pass on this launch's arguments, such as a
    // jam link waiting to be joined.
    let relaunch_on = |on| {
        let args = renderer::retry_args(std::env::args_os().skip(1), on);
        match update::relaunch(&args) {
            Ok(()) => true,
            Err(e) => {
                log::error!("renderer: could not launch the fallback: {e:#}");
                false
            }
        }
    };
    if let Err(error) = &run {
        match renderer {
            renderer::Renderer::Wgpu if renderer::retry().is_some() => {
                log::error!("renderer: {} fallback failed: {error}", renderer::api_name());
            }
            // A wgpu window that won't open (no adapter, say) would fail the same way at
            // every launch: go back to OpenGL for this one and the next.
            renderer::Renderer::Wgpu if !started.get() && matches!(error, eframe::Error::Wgpu(_)) => {
                log::error!("renderer: {} failed to start ({error}); switching back to OpenGL", renderer::api_name());
                let _ = renderer::save(&data_dir(), renderer::Renderer::OpenGl);
                if relaunch_on(renderer::Renderer::OpenGl) {
                    return Ok(());
                }
            }
            renderer::Renderer::OpenGl if renderer::retry().is_some() => {
                log::error!("renderer: OpenGL fallback failed: {error}");
            }
            renderer::Renderer::OpenGl if !started.get()
                && renderer::retry().is_none()
                && matches!(error, eframe::Error::Glutin(_) | eframe::Error::NoGlutinConfigs(..) | eframe::Error::OpenGL(_))
                && renderer::available() =>
            {
                log::warn!("renderer: OpenGL failed to start ({error}); trying {}", renderer::api_name());
                if relaunch_on(renderer::Renderer::Wgpu) {
                    return Ok(());
                }
            }
            _ => log::error!("failed to start: {error}"),
        }
        log::logger().flush();
        // Only when the window never came up: an error later on (a failed `swap_buffers`
        // an hour in) isn't a start that failed.
        if !started.get() {
            show_startup_error(&error.to_string(), background);
        }
    }
    if run.is_ok() && RESTART.load(std::sync::atomic::Ordering::Relaxed) {
        log::info!("restarting");
        if let Err(e) = update::relaunch(&[]) {
            log::error!("could not restart BitChord: {e:#}");
            return Err(eframe::Error::AppCreation(e.into()));
        }
    }
    run
}

fn should_show_startup_dialog(background: bool, display: bool) -> bool {
    !background && display
}

fn has_display() -> bool {
    #[cfg(target_os = "linux")]
    {
        ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY", "YTM_WAYLAND_DISPLAY"]
            .iter()
            .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn startup_error_description(error: &str, log: Option<&std::path::Path>) -> String {
    match log {
        Some(path) => format!("{error}\n\n{}", tr!("window-startup-error-log", path = path.display().to_string())),
        None => error.to_owned(),
    }
}

fn show_startup_error(error: &str, background: bool) {
    if !should_show_startup_dialog(background, has_display()) {
        return;
    }
    // `run_native` may fail before its creation callback initializes localization.
    i18n::init(None);
    let log = log_file_path().filter(|path| path.exists());
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(tr!("window-startup-error-title"))
        .set_description(startup_error_description(error, log.as_deref()))
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

/// The file this run logs to, to point a failed start at: a `YTM_LOG` override, else the
/// main log beside the settings. The fork writes that file in dev builds too, so there
/// is one to point at whatever the build.
fn log_file_path() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("YTM_LOG").filter(|p| !p.is_empty()) {
        return Some(path.into());
    }
    Some(data_dir().join("bitchord.log"))
}

#[cfg(windows)]
fn hwnd(cc: &eframe::CreationContext) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as *mut std::ffi::c_void),
        _ => None,
    }
}

#[cfg(not(windows))]
fn hwnd(_: &eframe::CreationContext) -> Option<*mut std::ffi::c_void> {
    None
}

/// Settings, caches and the sign-in: `data` beside the portable build's exe, else the
/// user's app data. Dev hook: YTM_DATA_DIR runs on a separate profile.
/// Whether the desktop session and this run's window use Wayland. The window can use
/// XWayland for desktop features that need X11 window controls.
static WAYLAND: OnceLock<(bool, bool)> = OnceLock::new();

/// The desktop session is Wayland, whatever kind of window the app has: apps can't
/// watch for keys in the background there.
pub fn wayland_session() -> bool {
    WAYLAND.get().is_some_and(|w| w.0)
}

/// This run's window is a Wayland one (known before the window exists).
pub fn wayland_window() -> bool {
    WAYLAND.get().is_some_and(|w| w.1)
}

/// Whether to open an X11 window in a Wayland session: with Close to tray or "Keep on top
/// on Wayland" on. A Wayland window can't hide itself, come back when asked or stay above
/// others (winit ignores the window level there); an X11 window (through XWayland) can.
fn use_x11(wayland: bool, x11: bool, wanted: bool, keep_wayland: bool) -> bool {
    wayland && x11 && wanted && !keep_wayland
}

/// Whether the switch `key` was last saved on: read from the settings file itself, since
/// this is decided before the window, and so the settings, exist.
fn saved_on(app_ron: &str, key: &str) -> bool {
    app_ron.split_whitespace().collect::<String>().contains(&format!("\"{key}\":\"1\""))
}

/// Linux: note what the session is, and pick the window system for this run. Called
/// first thing, before any thread starts. Dev hook: `YTM_WAYLAND` keeps the Wayland window.
fn settle_window_system() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    // A restart starts the new copy with this run's environment, switch included: undo it
    // first, so the new run still knows the session is Wayland and decides afresh.
    if let Some(d) = std::env::var_os("YTM_WAYLAND_DISPLAY") {
        // SAFETY: as below, nothing else is running yet.
        unsafe {
            std::env::set_var("WAYLAND_DISPLAY", d);
            // What the session was before the last run's switch, when it kept that.
            match std::env::var_os(open::ORIG_XDG_SESSION_TYPE) {
                Some(v) => std::env::set_var("XDG_SESSION_TYPE", v),
                None => std::env::set_var("XDG_SESSION_TYPE", "wayland"),
            }
            match std::env::var_os(open::ORIG_GDK_BACKEND) {
                Some(v) => std::env::set_var("GDK_BACKEND", v),
                None => std::env::remove_var("GDK_BACKEND"),
            }
            std::env::remove_var("YTM_WAYLAND_DISPLAY");
            std::env::remove_var(open::ORIG_XDG_SESSION_TYPE);
            std::env::remove_var(open::ORIG_GDK_BACKEND);
        }
    }
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    let wayland = set("WAYLAND_DISPLAY") || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland");
    let saved = std::fs::read_to_string(data_dir().join("app.ron")).unwrap_or_default();
    let wanted = saved_on(&saved, "close_to_tray") || saved_on(&saved, "mini_x11");
    let x11 = use_x11(wayland, set("DISPLAY"), wanted, set("YTM_WAYLAND"));
    if x11 {
        // SAFETY: nothing else is running yet (no thread has been started), so nothing
        // reads the environment while it changes. winit picks Wayland whenever
        // WAYLAND_DISPLAY is set; GTK (the tray, the sign-in window) goes by GDK_BACKEND.
        unsafe {
            if let Some(d) = std::env::var_os("WAYLAND_DISPLAY") {
                std::env::set_var("YTM_WAYLAND_DISPLAY", d);
            }
            // Kept for what we start to open a link or a file: the opener (a Flatpak browser)
            // needs the session as it was, not ours. Unset stays unset (nothing kept).
            for (key, kept) in [("XDG_SESSION_TYPE", open::ORIG_XDG_SESSION_TYPE), ("GDK_BACKEND", open::ORIG_GDK_BACKEND)] {
                match std::env::var_os(key) {
                    Some(v) => std::env::set_var(kept, v),
                    None => std::env::remove_var(kept),
                }
            }
            std::env::remove_var("WAYLAND_DISPLAY");
            std::env::remove_var("WAYLAND_SOCKET");
            std::env::set_var("XDG_SESSION_TYPE", "x11");
            std::env::set_var("GDK_BACKEND", "x11");
        }
    }
    let _ = WAYLAND.set((wayland, wayland && !x11));
    x11
}

fn data_dir() -> std::path::PathBuf {
    if let Some(d) = std::env::var_os("YTM_DATA_DIR") {
        return d.into();
    }
    if let Some(dir) = update::portable_dir() {
        return dir.join("data");
    }
    directories::ProjectDirs::from("", "", "bitchord").expect("no home directory").data_dir().to_path_buf()
}

/// Milliseconds since 1970, by the system clock (0 should it be set before then).
pub fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Seconds since 1970, by the system clock.
pub fn unix_secs() -> u64 {
    unix_ms() / 1000
}

/// eframe reads an unparsable `app.ron` as no settings at all, and its next save
/// overwrites what's left — a kill mid-write (the updater's installer asking the app
/// to close, a power cut) shows up at the next launch as every setting wiped. So the
/// file is kept one good copy deep: a copy that parses is backed up, a copy that
/// doesn't is set aside and the backup takes its place, before eframe ever opens it.
/// The half-written copy stays as `app.ron.bad` for anyone who wants it back.
pub(crate) fn guard_settings(dir: &std::path::Path) {
    use std::io::BufReader;
    let path = dir.join("app.ron");
    let Ok(file) = std::fs::File::open(&path) else { return };
    let reads = ron::de::from_reader::<_, std::collections::HashMap<String, String>>(BufReader::new(file)).is_ok();
    if reads {
        let _ = std::fs::copy(&path, dir.join("app.ron.bak"));
        return;
    }
    log::warn!("settings: {} is unreadable; setting it aside", path.display());
    let _ = std::fs::rename(&path, dir.join("app.ron.bad"));
    let bak = dir.join("app.ron.bak");
    if std::fs::copy(&bak, &path).is_ok() {
        log::info!("settings: restored the last good copy");
    }
}

#[cfg(test)]
mod tests {
    use super::{saved_on, should_show_startup_dialog, startup_error_description, use_x11};
    use std::path::Path;

    #[test]
    fn an_x11_window_on_wayland_only_when_wanted() {
        assert!(use_x11(true, true, true, false));
        // Not without a setting asking for it, without XWayland, off Wayland, or when asked not to.
        assert!(!use_x11(true, true, false, false));
        assert!(!use_x11(true, false, true, false));
        assert!(!use_x11(false, true, true, false));
        assert!(!use_x11(true, true, true, true));
    }

    #[test]
    fn the_saved_settings_are_read_from_the_settings_file() {
        let ron = "{\n    \"play_songs\": \"1\",\n    \"close_to_tray\": \"1\",\n    \"mini_x11\": \"0\",\n}";
        assert!(saved_on(ron, "close_to_tray"));
        assert!(!saved_on(ron, "mini_x11"));
        assert!(saved_on("{\n    \"mini_x11\": \"1\",\n}", "mini_x11"));
        assert!(!saved_on("", "close_to_tray"));
    }

    #[test]
    fn startup_dialog_skips_background_and_headless_launches() {
        assert!(should_show_startup_dialog(false, true));
        assert!(!should_show_startup_dialog(true, true));
        assert!(!should_show_startup_dialog(false, false));
    }

    #[test]
    fn startup_error_description_includes_log_path_only_when_present() {
        assert_eq!(startup_error_description("OpenGL 2.0 required", None), "OpenGL 2.0 required");
        let with_log = startup_error_description("OpenGL 2.0 required", Some(Path::new("/tmp/bitchord.log")));
        assert!(with_log.contains("OpenGL 2.0 required"));
        assert!(with_log.contains("/tmp/bitchord.log"));
    }
}
