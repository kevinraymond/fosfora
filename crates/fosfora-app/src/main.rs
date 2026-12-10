#[cfg(feature = "analyze")]
use fosfora_app::analyze;
use fosfora_app::app;
use fosfora_app::audio;
use fosfora_app::commands::{self, UiCommand};
#[cfg(feature = "depth")]
use fosfora_app::depth;
use fosfora_app::effect;
use fosfora_app::gpu;
use fosfora_app::headless;
use fosfora_app::midi;
#[cfg(feature = "ndi")]
use fosfora_app::ndi;
use fosfora_app::output_window;
use fosfora_app::params;
use fosfora_app::paths;
use fosfora_app::recording;
use fosfora_app::signal;
#[cfg(all(target_os = "macos", feature = "syphon"))]
use fosfora_app::syphon;
use fosfora_app::trama;
use fosfora_app::ui;

use std::sync::Arc;

use anyhow::Result;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Fullscreen, Icon, Window, WindowAttributes, WindowId};

use app::App;
use effect::loader::EffectLoader;

struct FosforaApp {
    app: Option<App>,
    window: Option<Arc<Window>>,
    /// Debounced param save: (effect_index, last_change_time)
    param_save_pending: Option<(usize, std::time::Instant)>,
    /// Window creation or `App::new` failed: the event loop is told to exit, and `main` turns
    /// this into a non-zero exit status so a wrapper script can tell.
    init_failed: bool,
    /// The GPU device was lost mid-run (driver reset, GPU removed). Same
    /// treatment as `init_failed`: exit, then a non-zero status.
    device_lost: bool,
}

#[path = "frontend/interface.rs"]
mod interface;
#[path = "frontend/keys.rs"]
mod keys;
#[path = "frontend/loaders.rs"]
mod loaders;
#[path = "frontend/param_save.rs"]
mod param_save;
#[path = "frontend/requests.rs"]
mod requests;
#[path = "frontend/snapshots.rs"]
mod snapshots;
#[path = "frontend/triggers.rs"]
mod triggers;

/// An event on the second output window.
fn output_window_event(app: &mut App, event: WindowEvent) {
    match event {
        WindowEvent::CloseRequested => app.close_output_window(),
        WindowEvent::Resized(size) => {
            if let Some(ow) = app.output_window.as_mut() {
                ow.resize(&app.gpu.device, size.width, size.height);
            }
            app.sync_render_size();
        }
        // Esc is the way out of a full-screen view everywhere else in
        // the app; on a borderless window with no controls it is the
        // only way out that does not need the mouse.
        WindowEvent::KeyboardInput {
            event:
                KeyEvent {
                    physical_key: PhysicalKey::Code(KeyCode::Escape),
                    state: ElementState::Pressed,
                    ..
                },
            ..
        } => app.close_output_window(),
        _ => {}
    }
}

/// Carry out a request that needs the event loop or the windows.
fn apply_window_command(
    app: &mut App,
    event_loop: &ActiveEventLoop,
    command: commands::WindowCommand,
) {
    use commands::WindowCommand as W;
    match command {
        W::Quit => {
            app.gpu.save_pipeline_cache();
            // A global binding edit still inside its 1 s debounce would be
            // lost.
            app.binding_bus.flush();
            event_loop.exit();
        }
        W::HideInterface => app.egui_overlay.toggle_visible(),
        // The window can only be made where the event loop is. A failure
        // goes on the status bar, not only in the log: the button visibly
        // did nothing otherwise.
        W::OpenOutput(index) => {
            app.close_output_window();
            match fosfora_app::output_window::OutputWindow::open(event_loop, &app.gpu, index) {
                Ok(ow) => {
                    app.settings.output_display = Some(ow.display_name.clone());
                    app.settings.save();
                    app.output_window = Some(ow);
                    // The render takes the output's size and shape (GH #292).
                    app.sync_render_size();
                }
                Err(e) => {
                    let msg = format!("Output window: {e}");
                    log::error!("{msg}");
                    app.status_error = Some((msg, std::time::Instant::now()));
                }
            }
        }
        W::CloseOutput => app.close_output_window(),
    }
}

impl FosforaApp {
    fn new() -> Self {
        Self {
            app: None,
            window: None,
            param_save_pending: None,
            init_failed: false,
            device_lost: false,
        }
    }
}

impl ApplicationHandler for FosforaApp {
    /// Captures are stopped here rather than left to drop: on macOS a quit
    /// can end the process without unwinding, which left their ffmpeg
    /// processes running and holding the stream's port.
    #[cfg(feature = "webcam")]
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(app) = self.app.as_mut() {
            app.webcam_captures.clear();
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        // macOS merges a new window into an existing one as a tab when the
        // system tab preference allows it, and it did so with the output
        // window: the output took the main window's frame, the interface went
        // behind it as a hidden tab, and the pair moved to the output display
        // together (GH #212). Fosfora has no document windows to tab.
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::ActiveEventLoopExtMacOS;
            event_loop.set_allows_automatic_window_tabbing(false);
        }

        let mut attrs = WindowAttributes::default()
            .with_title("Fosfora")
            .with_inner_size(winit::dpi::LogicalSize::new(1920, 1080));

        // Center window on primary monitor via initial position hint.
        // On Wayland, set_outer_position is a no-op and compositors handle placement,
        // so we set position on WindowAttributes which winit can pass as a hint.
        if let Some(monitor) = event_loop
            .primary_monitor()
            .or_else(|| event_loop.available_monitors().next())
        {
            let monitor_size = monitor.size();
            let monitor_pos = monitor.position();
            let scale = monitor.scale_factor();
            let win_w = (1920.0 * scale) as u32;
            let win_h = (1080.0 * scale) as u32;
            let x = (monitor_size.width.saturating_sub(win_w)) / 2;
            let y = (monitor_size.height.saturating_sub(win_h)) / 2;
            attrs = attrs.with_position(winit::dpi::PhysicalPosition::new(
                monitor_pos.x + x as i32,
                monitor_pos.y + y as i32,
            ));
        }

        if let Some(icon) = load_window_icon() {
            attrs = attrs.with_window_icon(Some(icon));
        }

        let window = match event_loop.create_window(attrs) {
            Ok(window) => Arc::new(window),
            Err(e) => {
                log::error!("Failed to create window: {e}");
                self.init_failed = true;
                event_loop.exit();
                return;
            }
        };

        self.window = Some(window.clone());

        match App::new(window) {
            Ok(app) => {
                // Mutable only where there are streams to open: an unused
                // `mut` fails clippy in builds without the webcam feature.
                #[cfg(feature = "webcam")]
                let app = {
                    let mut app = app;
                    app.start_rtmp_streams();
                    app
                };
                self.app = Some(app);
                log::info!("Fosfora initialized");
            }
            Err(e) => {
                log::error!("Failed to initialize app: {e}");
                self.init_failed = true;
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(app) = self.app.as_mut() else {
            return;
        };

        // Events belonging to the second output window (#3122). They are
        // answered here and go no further: that window carries no interface,
        // and handing its pointer, focus and resize events to egui would move
        // the overlay's input state from a window it is not drawn on. Its
        // frames are drawn from the main window's render, so a redraw request
        // on it needs nothing. A resize does: the render takes this window's
        // size while it is open (GH #292).
        if app
            .output_window
            .as_ref()
            .is_some_and(|ow| ow.id() == window_id)
        {
            output_window_event(app, event);
            return;
        }

        // Anything else that is not the main window belongs to an output
        // window that has already closed: macOS keeps delivering a closed
        // full-screen window's exit resizes after the window is dropped. Taken
        // as the main window's, they resized its surface to the output
        // display's size and left the interface zoomed (GH #212).
        if window_id != app.window.id() {
            return;
        }

        // Let egui handle events first
        let egui_consumed = app.egui_overlay.handle_event(&app.window, &event);

        // Diagnostic (FOSFORA_FRAME_LOG=1): what the window system actually
        // delivers. The per-frame FRAMELOG shows the clocks and the audio, but if
        // the picture reacts to a click, the cause may be an event we do not even
        // handle — and guessing at that from the outside has already been wrong
        // several times. High-frequency events are excluded so the sequence around
        // a click stays readable.
        if app.frame_log
            && !matches!(
                event,
                WindowEvent::RedrawRequested
                    | WindowEvent::CursorMoved { .. }
                    | WindowEvent::AxisMotion { .. }
            )
        {
            log::info!("EVENTLOG {event:?}");
        }

        match event {
            WindowEvent::CloseRequested => {
                app.quit_requested = true;
            }
            WindowEvent::Resized(size) => {
                log::info!(
                    "RESIZELOG {}x{} (was {}x{}) same={}",
                    size.width,
                    size.height,
                    app.gpu.surface_config.width,
                    app.gpu.surface_config.height,
                    size.width == app.gpu.surface_config.width
                        && size.height == app.gpu.surface_config.height
                );
                app.resize(size.width, size.height);
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(key),
                        state: ElementState::Pressed,
                        ..
                    },
                ..
            } if !egui_consumed || !app.egui_overlay.wants_keyboard() => {
                keys::pressed(app, key);
            }
            WindowEvent::RedrawRequested => {
                app.update();

                interface::draw(app);
                requests::apply(app, event_loop);
                loaders::poll(app);

                // Layer requests come after the loaders, as they did.
                requests::apply_layers(app);

                param_save::run(app, &mut self.param_save_pending);
                triggers::apply(app);

                match app.render() {
                    Ok(()) => {}
                    // Checked before the surface arms: a lost device reports `Lost` too, and
                    // resizing on it rebuilt every texture on a dead device each frame (#96).
                    // Rebuilding the whole GPU context in place isn't supported; exit once,
                    // cleanly, and say why.
                    Err(_) if app.gpu.is_device_lost() => {
                        log::error!(
                            "GPU device lost (driver reset or GPU removed); fosfora must be restarted"
                        );
                        app.binding_bus.flush();
                        self.device_lost = true;
                        event_loop.exit();
                        return;
                    }
                    Err(e @ (wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated)) => {
                        let w = app.gpu.surface_config.width;
                        let h = app.gpu.surface_config.height;
                        log::info!("SURFACELOG {e:?} -> full resize {w}x{h}");
                        app.resize(w, h);
                    }
                    Err(wgpu::SurfaceError::OutOfMemory) => {
                        log::error!("Out of GPU memory");
                        event_loop.exit();
                    }
                    Err(e) => {
                        log::warn!("Surface error: {e}");
                    }
                }

                app.window.request_redraw();
            }
            _ => {}
        }
    }
}

/// Shared flag parsing for `--signal` / `--signal-dump` (house pattern: positional
/// scans, exit 2 on usage errors at the call site).
fn parse_signal_flags(args: &[String]) -> Result<signal::SignalCliArgs, String> {
    let mut cli = signal::SignalCliArgs::default();
    if let Some(i) = args.iter().position(|a| a == "--host") {
        cli.host = Some(
            args.get(i + 1)
                .filter(|a| !a.starts_with("--"))
                .ok_or("--host needs a value")?
                .clone(),
        );
    }
    if let Some(i) = args.iter().position(|a| a == "--port") {
        cli.port = Some(
            args.get(i + 1)
                .and_then(|a| a.parse().ok())
                .ok_or("--port needs a number (1-65535)")?,
        );
    }
    if let Some(i) = args.iter().position(|a| a == "--rate") {
        cli.rate = Some(
            args.get(i + 1)
                .and_then(|a| a.parse().ok())
                .ok_or("--rate needs a number (Hz)")?,
        );
    }
    cli.feat_bus = args.iter().any(|a| a == "--feat-bus");
    cli.no_stems = args.iter().any(|a| a == "--no-stems");
    if let Some(i) = args.iter().position(|a| a == "--device") {
        cli.device = Some(
            args.get(i + 1)
                .filter(|a| !a.starts_with("--"))
                .ok_or("--device needs a device name")?
                .clone(),
        );
    }
    Ok(cli)
}

/// Every `--flag` any mode of this binary accepts, with the cargo feature it
/// needs compiled in (`None` = always available) and whether this build has it.
const KNOWN_FLAGS: &[(&str, Option<&str>, bool)] = &[
    ("--audio-test", None, true),
    ("--signal", None, true),
    ("--host", None, true),
    ("--port", None, true),
    ("--rate", None, true),
    ("--feat-bus", None, true),
    ("--no-stems", None, true),
    ("--device", None, true),
    ("--render-loop", None, true),
    ("--out", None, true),
    ("--crossfade-bars", None, true),
    ("--warmup-bars", None, true),
    ("--allow-non-loop", None, true),
    ("--help", None, true),
    ("--version", None, true),
    ("--caps", None, true),
    ("--analyze", Some("analyze"), cfg!(feature = "analyze")),
    ("--signal-dump", Some("analyze"), cfg!(feature = "analyze")),
    ("--dump-schema", Some("analyze"), cfg!(feature = "analyze")),
    ("--render-scene", Some("analyze"), cfg!(feature = "analyze")),
    ("--song", Some("analyze"), cfg!(feature = "analyze")),
    ("--res", Some("analyze"), cfg!(feature = "analyze")),
    ("--quality", Some("analyze"), cfg!(feature = "analyze")),
    ("--window-secs", Some("analyze"), cfg!(feature = "analyze")),
    ("--validate", Some("analyze"), cfg!(feature = "analyze")),
    ("--dense", Some("analyze"), cfg!(feature = "analyze")),
];

/// `--help`. Written for someone who downloaded a build, not for someone reading
/// the source: what each mode is for, which optional features this binary has,
/// and how to get the ones it lacks.
fn usage() -> String {
    use std::fmt::Write as _;

    // (feature, what it gives a user, compiled into this binary)
    let features: [(&str, &str, bool); 10] = [
        (
            "video",
            "video files as layers (needs ffmpeg on PATH)",
            cfg!(feature = "video"),
        ),
        ("ndi", "NDI output", cfg!(feature = "ndi")),
        (
            "webcam",
            "live camera as a layer, particle source or obstacle",
            cfg!(feature = "webcam"),
        ),
        (
            "depth",
            "camera depth estimate (includes webcam)",
            cfg!(feature = "depth"),
        ),
        (
            "v4l2",
            "virtual camera output (Linux)",
            cfg!(feature = "v4l2"),
        ),
        (
            "spout",
            "Spout texture sharing (Windows)",
            cfg!(feature = "spout"),
        ),
        (
            "syphon",
            "Syphon texture sharing (macOS)",
            cfg!(feature = "syphon"),
        ),
        (
            "analyze",
            "the ANALYSIS commands above",
            cfg!(feature = "analyze"),
        ),
        (
            "link",
            "Ableton Link sync (makes the binary GPL-licensed)",
            cfg!(feature = "link"),
        ),
        (
            "profiling",
            "logs GPU timings every 5 s",
            cfg!(feature = "profiling"),
        ),
    ];
    let mut feature_rows = String::new();
    for (name, what, on) in &features {
        let mark = if *on { "yes" } else { "   " };
        let _ = writeln!(feature_rows, "  {mark}  {name:<10} {what}");
    }
    let none_note = if features.iter().any(|f| f.2) {
        ""
    } else {
        "  This build has none of them.\n"
    };
    let settings = crate::paths::config_root();
    let analyze_note = if cfg!(feature = "analyze") {
        ""
    } else {
        "  (not in this build: see OPTIONAL FEATURES)\n"
    };

    format!(
        "\
fosfora {version}: audio-reactive visuals that follow the music

  fosfora                    Open the app. Everything below is for scripts and rigs.

HEADLESS
  --signal                   Broadcast live audio analysis over OSC, no window or GPU.
      --host H --port N          where to send (default 127.0.0.1:9010)
      --rate HZ                  messages per second
      --device NAME              audio input by name (default: the app's saved input)
      --feat-bus                 also send the raw feature bus
      --no-stems                 leave out the stem/* addresses
  --render-loop SPEC.loop.json
                             Render a seamless, beat-locked loop to a video file
                             (needs ffmpeg). [--out F] [--crossfade-bars N]
                             [--warmup-bars N] [--allow-non-loop]
  --audio-test               Check audio capture and show what it hears (Linux).

ANALYSIS
{analyze_note}  --analyze AUDIO            Offline song analysis: tempo, key, sections.
                             [--out F] [--dense]
  --signal-dump AUDIO        What --signal would send for a file, as JSON lines.
                             [--out F|-] [--rate HZ] [--feat-bus] [--no-stems]
  --dump-schema              Write the Signal address and feature schema. [--out F]
  --render-scene DIR --song AUDIO
                             Render a scene to frames without a window. [--out D]
                             [--res WxH] [--quality low|medium|high] [--window-secs N]
  --validate DIR             Check a generated scene before loading it.

INFO
  --caps                     List the optional features in this build.
  --version                  Print the version.
  --help, -h                 This text.

OPTIONAL FEATURES
  Chosen when the binary is built. \"yes\" marks the ones this build has:
{feature_rows}{none_note}
  Release downloads include video, ndi, webcam, depth and their platform's sharing
  output. From source, get the same set with
      cargo build --release --features release
  or name the ones you want: --features \"release,analyze\", --features webcam

LOGS AND FILES
  RUST_LOG=debug fosfora     more log detail (default: info)
  FOSFORA_AUDIO_DEBUG=1      verbose audio capture diagnostics (Linux)
  Settings, presets, bindings:  {settings}
  Guides: docs/ in the source, and https://github.com/kevinraymond/fosfora/wiki",
        version = env!("CARGO_PKG_VERSION"),
        settings = settings.display(),
    )
}

fn compiled_features() -> String {
    let on: Vec<&str> = [
        ("analyze", cfg!(feature = "analyze")),
        ("link", cfg!(feature = "link")),
        ("video", cfg!(feature = "video")),
        ("ndi", cfg!(feature = "ndi")),
        ("v4l2", cfg!(feature = "v4l2")),
        ("spout", cfg!(feature = "spout")),
        ("syphon", cfg!(feature = "syphon")),
        ("webcam", cfg!(feature = "webcam")),
        ("depth", cfg!(feature = "depth")),
        ("profiling", cfg!(feature = "profiling")),
    ]
    .iter()
    .filter_map(|&(name, on)| on.then_some(name))
    .collect();
    format!("features: {}", on.join(","))
}

/// Reject any `--flag` the table doesn't know, or knows but this build lacks.
/// Must run before any window/GPU/audio work: a flag that isn't caught here
/// falls through to a full app launch.
fn validate_args_against(
    args: &[String],
    known: &[(&str, Option<&str>, bool)],
) -> Result<(), String> {
    for a in args.iter().skip(1) {
        if !a.starts_with("--") {
            continue; // positional value (path, `-` for stdout, ...)
        }
        match known.iter().find(|(flag, _, _)| *flag == a.as_str()) {
            None => return Err(format!("unknown flag: {a}")),
            Some((flag, Some(feature), false)) => {
                return Err(format!(
                    "{flag} requires a binary built with --features {feature}\n(this build has {})",
                    compiled_features()
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

fn load_window_icon() -> Option<Icon> {
    let png_bytes = include_bytes!("../../../assets/icon/icon_256x256.png");
    let img = image::load_from_memory(png_bytes).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();

    // Before any config file is read: move a pre-rename ~/.config/phosphor/ to fosfora.
    crate::paths::migrate_legacy_config_dir();

    // Suppress noisy ALSA/JACK C library messages on Linux (missing JACK server, OSS, dsnoop)
    crate::audio::capture::suppress_audio_library_noise();

    // Argv gate — before any window/GPU/audio work.
    {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--help" || a == "-h") {
            println!("{}", usage());
            return Ok(());
        }
        if args.iter().any(|a| a == "--version") {
            println!("fosfora {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        if args.iter().any(|a| a == "--caps") {
            println!("{}", compiled_features());
            return Ok(());
        }
        if let Err(e) = validate_args_against(&args, KNOWN_FLAGS) {
            eprintln!("{e}\n\n{}", usage());
            std::process::exit(2);
        }
    }

    // --audio-test: run standalone audio diagnostic (no GPU, no window)
    if std::env::args().any(|a| a == "--audio-test") {
        #[cfg(target_os = "linux")]
        {
            crate::audio::pulse_capture::PulseCapture::run_diagnostic(3);
            return Ok(());
        }
        #[cfg(not(target_os = "linux"))]
        {
            eprintln!("--audio-test is only supported on Linux (PulseAudio backend)");
            std::process::exit(1);
        }
    }

    // --signal: headless analysis broadcast over /fosfora/v1 (no window, no GPU).
    // Ships in release builds — the audio engine and OSC are unconditional deps.
    // See docs/SIGNAL.md for the wire contract.
    {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--signal") {
            let cli = match parse_signal_flags(&args) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!(
                        "--signal: {e}\nusage: --signal [--host H] [--port N] [--rate HZ] \
                         [--feat-bus] [--no-stems] [--device NAME]"
                    );
                    std::process::exit(2);
                }
            };
            match signal::run(&cli) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    eprintln!("--signal failed: {e:#}");
                    std::process::exit(1);
                }
            }
        }
    }

    // --signal-dump <audio>: the same Signal emitter driven offline, JSONL out.
    #[cfg(feature = "analyze")]
    {
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--signal-dump") {
            let usage = "--signal-dump <audio> [--out <file.jsonl>|-] [--rate HZ] \
                         [--feat-bus] [--no-stems]";
            let Some(input) = args.get(i + 1).filter(|a| !a.starts_with("--")) else {
                eprintln!("--signal-dump needs a path: {usage}");
                std::process::exit(2);
            };
            let cli = match parse_signal_flags(&args) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("--signal-dump: {e}\nusage: {usage}");
                    std::process::exit(2);
                }
            };
            let out = args
                .iter()
                .position(|a| a == "--out")
                .and_then(|j| args.get(j + 1))
                .map(std::path::PathBuf::from);
            match signal::run_dump(std::path::Path::new(input), out.as_deref(), &cli) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    eprintln!("--signal-dump failed: {e:#}");
                    std::process::exit(1);
                }
            }
        }
    }

    // --render-loop <spec.loop.json>: seamless beat-locked loop export (#2063).
    // Ships in release builds (decision #2066) — no cargo feature involved.
    {
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--render-loop") {
            let Some(spec_path) = args.get(i + 1).filter(|a| !a.starts_with("--")) else {
                eprintln!(
                    "--render-loop needs a path: --render-loop <spec.loop.json> [--out <file>]"
                );
                std::process::exit(2);
            };
            let json = match std::fs::read_to_string(spec_path) {
                Ok(j) => j,
                Err(e) => {
                    eprintln!("cannot read {spec_path}: {e}");
                    std::process::exit(2);
                }
            };
            let spec = match headless::loop_spec::LoopSpec::from_json(&json) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(2);
                }
            };
            // Best-effort modes (P2.7): explicit flags only, second-class by design.
            let crossfade_bars = args
                .iter()
                .position(|a| a == "--crossfade-bars")
                .and_then(|j| args.get(j + 1))
                .and_then(|v| v.parse::<u32>().ok());
            let warmup_bars = args
                .iter()
                .position(|a| a == "--warmup-bars")
                .and_then(|j| args.get(j + 1))
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(2);
            let mode = if let Some(tail_bars) = crossfade_bars {
                headless::loop_spec::BestEffort::Crossfade {
                    tail_bars,
                    warmup_bars,
                }
            } else if args.iter().any(|a| a == "--allow-non-loop") {
                headless::loop_spec::BestEffort::TimeWrapped
            } else {
                headless::loop_spec::BestEffort::None
            };
            let xfade_tag = if crossfade_bars.is_some() {
                "~xfade"
            } else {
                ""
            };
            let out = args
                .iter()
                .position(|a| a == "--out")
                .and_then(|j| args.get(j + 1))
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    std::path::PathBuf::from(format!(
                        "{}_{}bpm_{}bar{}.{}",
                        spec.effect.to_lowercase().replace(' ', "_"),
                        spec.bpm.round() as u32,
                        spec.bars,
                        xfade_tag,
                        spec.codec.extension()
                    ))
                });
            match spec.snap() {
                Ok(t) => eprintln!(
                    "requested {:.2} -> effective {:.2} BPM ({} frames @ {}fps, {:.3}s)",
                    spec.bpm, t.effective_bpm, t.frames, spec.fps, t.duration_secs
                ),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(2);
                }
            }
            match headless::loop_encode::render_and_encode(&spec, mode, &out) {
                Ok(_) => {
                    eprintln!("wrote {}", out.display());
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("loop render failed: {e}");
                    std::process::exit(1);
                }
            }
        }
    }

    // --analyze <file>: offline song analysis (#2027). No GPU, no window, no audio device —
    // decodes the file and runs the production per-hop chain over it faster than realtime.
    #[cfg(feature = "analyze")]
    {
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--analyze") {
            let Some(input) = args.get(i + 1).filter(|a| !a.starts_with("--")) else {
                eprintln!("--analyze needs a path: --analyze <file> [--out <file>] [--dense]");
                std::process::exit(2);
            };
            let out = args
                .iter()
                .position(|a| a == "--out")
                .and_then(|j| args.get(j + 1))
                .map(std::path::PathBuf::from);
            let dense = args.iter().any(|a| a == "--dense");
            let written = crate::analyze::run(std::path::Path::new(input), out.as_deref(), dense)?;
            println!("{}", written.display());
            return Ok(());
        }
    }

    // --dump-schema: what this build can be told to do, as JSON (#2027). Same
    // no-GPU early exit as --analyze. The scene generator reads this instead of
    // carrying its own copy of the effect, source and target vocabulary.
    #[cfg(feature = "analyze")]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--dump-schema") {
            let out = args
                .iter()
                .position(|a| a == "--out")
                .and_then(|j| args.get(j + 1))
                .map(std::path::PathBuf::from);
            let written = crate::analyze::schema_dump::run(out.as_deref())?;
            println!("{}", written.display());
            return Ok(());
        }
    }

    // --render-scene <dir> --song <file>: render a generated scene headless
    // against the song's own feature stream, writing stills + audio-muxed clips
    // (#2027). Needs a GPU but no window, no audio device, no wall clock.
    #[cfg(feature = "analyze")]
    {
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--render-scene") {
            let Some(dir) = args.get(i + 1).filter(|a| !a.starts_with("--")) else {
                eprintln!(
                    "--render-scene needs a directory: --render-scene <scene_dir> --song <audio>                      [--out <dir>] [--res WxH] [--quality low|medium|high] [--window-secs N]"
                );
                std::process::exit(2);
            };
            let flag = |name: &str| {
                args.iter()
                    .position(|a| a == name)
                    .and_then(|j| args.get(j + 1))
                    .cloned()
            };
            let Some(song) = flag("--song") else {
                eprintln!("--render-scene needs --song <audio file>");
                std::process::exit(2);
            };
            let out = flag("--out")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from(dir).join("_render"));
            let (width, height) = flag("--res")
                .and_then(|r| {
                    let (w, h) = r.split_once('x')?;
                    Some((w.parse().ok()?, h.parse().ok()?))
                })
                .unwrap_or((640, 360));
            let quality = match flag("--quality").as_deref() {
                Some("low") => fosfora_app::settings::ParticleQuality::Low,
                Some("high") => fosfora_app::settings::ParticleQuality::High,
                _ => fosfora_app::settings::ParticleQuality::Medium,
            };
            let window_secs = flag("--window-secs")
                .and_then(|w| w.parse().ok())
                .unwrap_or(6.0);
            let render_args = crate::headless::driver::RenderSceneArgs {
                scene_dir: std::path::PathBuf::from(dir),
                song: std::path::PathBuf::from(song),
                out,
                width,
                height,
                quality,
                window_secs,
            };
            crate::headless::driver::run(&render_args)?;
            return Ok(());
        }
    }

    // --validate <dir>: reject a generated scene before the app loads it (#2027).
    // Exits 1 on problems so a generator's repair loop can branch on it.
    #[cfg(feature = "analyze")]
    {
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--validate") {
            let Some(dir) = args.get(i + 1).filter(|a| !a.starts_with("--")) else {
                eprintln!("--validate needs a directory: --validate <dir>");
                std::process::exit(2);
            };
            let report = crate::analyze::validate::run(std::path::Path::new(dir))?;
            for problem in &report.problems {
                println!("{problem}");
            }
            for note in &report.notes {
                println!("note: {note}");
            }
            println!(
                "\n{} preset(s), {} binding(s), {} cue(s) checked — {}",
                report.presets_checked,
                report.bindings_checked,
                report.cues_checked,
                if report.is_clean() {
                    "clean".to_string()
                } else {
                    format!("{} problem(s)", report.problems.len())
                }
            );
            std::process::exit(i32::from(!report.is_clean()));
        }
    }

    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Poll);

    let mut app = FosforaApp::new();
    event_loop.run_app(&mut app)?;
    if app.device_lost {
        eprintln!(
            "fosfora: the GPU device was lost (driver reset or GPU removed); restart fosfora"
        );
        std::process::exit(1);
    }
    if app.init_failed {
        std::process::exit(1);
    }

    Ok(())
}

#[cfg(test)]
mod argv_tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn bare_launch_and_known_flags_pass() {
        assert!(validate_args_against(&args(&["fosfora"]), KNOWN_FLAGS).is_ok());
        assert!(
            validate_args_against(
                &args(&["fosfora", "--signal", "--port", "9000"]),
                KNOWN_FLAGS
            )
            .is_ok()
        );
    }

    #[test]
    fn unknown_flag_is_rejected() {
        let err =
            validate_args_against(&args(&["fosfora", "--frobnicate"]), KNOWN_FLAGS).unwrap_err();
        assert!(err.contains("--frobnicate"), "{err}");
    }

    #[test]
    fn compiled_out_flag_names_the_missing_feature() {
        let table = [("--signal-dump", Some("analyze"), false)];
        let err = validate_args_against(&args(&["fosfora", "--signal-dump", "x.wav"]), &table)
            .unwrap_err();
        assert!(err.contains("--features analyze"), "{err}");
    }

    #[test]
    fn compiled_in_flag_passes() {
        let table = [("--signal-dump", Some("analyze"), true)];
        assert!(
            validate_args_against(&args(&["fosfora", "--signal-dump", "x.wav"]), &table).is_ok()
        );
    }

    #[test]
    fn positional_values_are_not_flags() {
        let table = [("--out", None, true)];
        assert!(validate_args_against(&args(&["fosfora", "--out", "-"]), &table).is_ok());
    }
}
