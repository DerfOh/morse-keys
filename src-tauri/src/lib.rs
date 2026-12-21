//! MorseKeys: with Caps Lock on, key Morse on the arrow keys and have the
//! decoded text typed into whatever app is focused.

mod config;
mod decoder;
mod engine;
mod hook;
#[cfg(target_os = "macos")]
mod tap_macos;
#[cfg(target_os = "linux")]
mod tap_linux;
#[cfg(target_os = "windows")]
mod tap_windows;
mod tone;
mod trace;
mod typer;
mod winkeyer;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, RwLock};

use tauri::menu::{
    CheckMenuItem, CheckMenuItemBuilder, Menu, MenuBuilder, MenuItemBuilder, Submenu, SubmenuBuilder,
};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, LogicalPosition, Manager, WebviewUrl, WebviewWindowBuilder, Wry};

use tauri_plugin_autostart::ManagerExt as _;

use config::{Config, Role, Shared};
use tone::Tone;

use hook::Target as CaptureTarget;
#[cfg(target_os = "macos")]
use tap_macos as tap;
#[cfg(target_os = "linux")]
use tap_linux as tap;
#[cfg(target_os = "windows")]
use tap_windows as tap;

const TRAY_ID: &str = "main";
const OVERLAY: &str = "overlay";
/// Where the "permission needed" menu item takes the user, and what it says.
#[cfg(target_os = "macos")]
const PERMISSION: (&str, &str, &str) = (
    "⚠ Allow Accessibility access…",
    "open",
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
);
#[cfg(not(target_os = "macos"))]
const PERMISSION: (&str, &str, &str) = (
    "⚠ Keyboard access needed: show setup steps…",
    "xdg-open",
    "https://github.com/DerfOh/morse-keys#linux-experimental",
);

/// Whether the menu currently shows the "allow Accessibility" item.
static PERMISSION_ITEM: AtomicBool = AtomicBool::new(false);

fn has_permission() -> bool {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    return tap::has_permission();
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    true
}
const OVERLAY_SIZE: (f64, f64) = (360.0, 84.0);

#[derive(Clone, serde::Serialize)]
struct OverlayState {
    elements: String,
    result: Option<String>,
    /// A prompt to show instead of keyed elements (None = nothing to say).
    message: Option<String>,
}

/// Show the app's state next to the tray icon: as text in the macOS menu
/// bar, and as the icon's tooltip where the tray cannot show text.
fn set_tray_text(app: &AppHandle, text: &str) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_title(Some(text));
        #[cfg(not(target_os = "macos"))]
        let _ = tray.set_tooltip(Some(format!("MorseKeys ({text})")));
    }
}

/// A small transparent window near the bottom of the screen. It is created
/// once and never takes focus or mouse clicks; the page inside shows and
/// hides the pill, so keying never moves focus away from the app being typed into.
#[cfg(not(target_os = "linux"))]
fn create_overlay(app: &tauri::App) -> tauri::Result<()> {
    let (w, h) = OVERLAY_SIZE;
    let win = WebviewWindowBuilder::new(app, OVERLAY, WebviewUrl::App("index.html".into()))
        .title("MorseKeys overlay")
        .inner_size(w, h)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .skip_taskbar(true)
        .focused(false)
        .build()?;
    win.set_ignore_cursor_events(true)?;
    if let Some(m) = win.primary_monitor()? {
        let scale = m.scale_factor();
        let size = m.size().to_logical::<f64>(scale);
        let pos = m.position().to_logical::<f64>(scale);
        win.set_position(LogicalPosition::new(
            pos.x + (size.width - w) / 2.0,
            pos.y + size.height - h - 120.0,
        ))?;
    }
    Ok(())
}

struct State {
    cfg: Shared,
    path: PathBuf,
    tone: Tone,
    tx: Sender<engine::Msg>,
}

fn ms(c: &Config, units: f64) -> String {
    format!("{} ms", (units * 1200.0 / c.wpm.max(1) as f64).round() as u64)
}

fn check(app: &AppHandle, id: String, text: String, on: bool) -> tauri::Result<CheckMenuItem<Wry>> {
    CheckMenuItemBuilder::with_id(id, text).checked(on).build(app)
}

fn submenu(app: &AppHandle, title: String, items: Vec<CheckMenuItem<Wry>>) -> tauri::Result<Submenu<Wry>> {
    let mut b = SubmenuBuilder::new(app, title);
    for i in &items {
        b = b.item(i);
    }
    b.build()
}

fn key_label(key: &str) -> String {
    match key {
        "" => "none".into(),
        "left" => "← left arrow".into(),
        "right" => "→ right arrow".into(),
        "up" => "↑ up arrow".into(),
        "down" => "↓ down arrow".into(),
        "lctrl" => "left Ctrl".into(),
        "rctrl" => "right Ctrl".into(),
        "lshift" => "left Shift".into(),
        "rshift" => "right Shift".into(),
        "lalt" if cfg!(target_os = "macos") => "left Option".into(),
        "ralt" if cfg!(target_os = "macos") => "right Option".into(),
        "lalt" => "left Alt".into(),
        "ralt" => "right Alt".into(),
        "lwin" => "left Windows key".into(),
        "rwin" => "right Windows key".into(),
        "lcmd" => "left Command".into(),
        "rcmd" => "right Command".into(),
        k => k.to_string(),
    }
}

fn keys_menu(app: &AppHandle, c: &Config) -> tauri::Result<Submenu<Wry>> {
    let mut b = SubmenuBuilder::new(app, "Keys");
    for role in Role::ALL {
        let title = format!("{}: {}", role.label(), key_label(c.keys.get(role)));
        let sub = SubmenuBuilder::new(app, title)
            .text(format!("bind:{}", role.id()), "Press a new key…")
            .text(format!("unbind:{}", role.id()), "Clear")
            .build()?;
        b = b.item(&sub);
    }
    b.separator().text("bind:reset", "Reset keys to defaults").build()
}

fn active_title(c: &Config) -> &'static str {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    if tap::is_active(c) {
        return "CW ●";
    }
    let _ = c;
    "CW"
}

fn activate_menu(app: &AppHandle, c: &Config) -> tauri::Result<Submenu<Wry>> {
    let toggle = format!("Toggle key: {}", key_label(&c.toggle_key));
    let title = match c.activate.as_str() {
        "toggle" => format!("Activate with: {}", key_label(&c.toggle_key)),
        "always" => "Activate with: always on".to_string(),
        _ => "Activate with: Caps Lock".to_string(),
    };
    SubmenuBuilder::new(app, title)
        .item(&check(app, "activate:caps".into(), "Caps Lock".into(), c.activate == "caps")?)
        .item(&check(app, "activate:toggle".into(), toggle, c.activate == "toggle")?)
        .item(&check(app, "activate:always".into(), "Always on".into(), c.activate == "always")?)
        .separator()
        .text("bindtoggle", "Set toggle key…")
        .build()
}

/// Choosing a hardware keyer (K1EL WinKeyer) to take keying from.
fn winkeyer_menu(app: &AppHandle, c: &Config) -> tauri::Result<Submenu<Wry>> {
    let short = |port: &str| port.trim_start_matches("/dev/cu.").trim_start_matches("/dev/").to_string();
    let title = if c.winkeyer_port.is_empty() {
        "WinKeyer: off".to_string()
    } else {
        format!("WinKeyer: {}", short(&c.winkeyer_port))
    };
    let mut ports = winkeyer::ports();
    if !c.winkeyer_port.is_empty() && !ports.contains(&c.winkeyer_port) {
        ports.push(c.winkeyer_port.clone()); // chosen earlier, not plugged in now
    }
    let mut menu = SubmenuBuilder::new(app, title);
    let status = winkeyer::status();
    if !status.is_empty() {
        menu = menu.item(&MenuItemBuilder::new(status).enabled(false).build(app)?).separator();
    }
    menu = menu.item(&check(app, "wk:".into(), "Off".into(), c.winkeyer_port.is_empty())?);
    for port in ports {
        menu = menu.item(&check(app, format!("wk:{port}"), short(&port), c.winkeyer_port == port)?);
    }
    menu.separator()
        .item(&check(app, "wkreverse".into(), "Reverse paddles".into(), c.winkeyer_reverse)?)
        .text("wkscan", "Look for ports again")
        .build()
}

fn start_capture(app: &AppHandle, state: &State, target: CaptureTarget, prompt: String) {
    let _ = state.tx.send(engine::Msg::Reset);
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    tap::capture(Some(target));
    let _ = target;
    // the Windows tray has no text, so the prompt goes on screen instead
    #[cfg(not(target_os = "macos"))]
    let _ = app.emit(OVERLAY, OverlayState {
        elements: String::new(),
        result: None,
        message: Some(prompt.trim_start_matches("CW: ").to_string()),
    });
    set_tray_text(app, &prompt);
}

fn refresh_menu(app: &AppHandle, c: &Config) {
    if let (Some(tray), Ok(menu)) = (app.tray_by_id(TRAY_ID), build_menu(app, c)) {
        let _ = tray.set_menu(Some(menu));
    }
}

fn build_menu(app: &AppHandle, c: &Config) -> tauri::Result<Menu<Wry>> {
    let mut modes = vec![];
    for m in ["paddle", "straight", "both"] {
        modes.push(check(app, format!("mode:{m}"), m.to_string(), c.mode == m)?);
    }
    let mut speeds = vec![];
    for w in [8u32, 10, 12, 15, 18, 20, 22, 25, 30] {
        speeds.push(check(app, format!("wpm:{w}"), format!("{w} wpm"), c.wpm == w)?);
    }
    let mut letters = vec![];
    for g in [3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 10.0, 12.0, 15.0] {
        letters.push(check(app, format!("letter:{g}"), format!("{g} dits ({})", ms(c, g)),
                           (c.letter_gap - g).abs() < 1e-9)?);
    }
    let mut words = vec![check(app, "autospace:0".into(), "Off (use the space key)".into(),
                               c.auto_space_ms == 0)?];
    for d in [200u64, 300, 400, 500, 750, 1000, 1500, 2000, 3000] {
        words.push(check(app, format!("autospace:{d}"), format!("{d} ms after a letter"),
                         c.auto_space_ms == d)?);
    }
    let mut holds = vec![check(app, "hold:off".into(), "Off".into(), !c.hold_repeat)?];
    for d in [0u64, 150, 200, 250, 350, 500] {
        let text = if d == 0 { "Immediately (real paddle)".to_string() } else { format!("After {d} ms") };
        holds.push(check(app, format!("hold:{d}"), text, c.hold_repeat && c.hold_delay_ms == d)?);
    }
    // settings saved before mode B existed say just "iambic"
    let iambic_a = c.squeeze != "space" && c.squeeze != "iambic_b";
    let squeezes = vec![
        check(app, "squeeze:space".into(), "Type a space".into(), c.squeeze == "space")?,
        check(app, "squeeze:iambic_a".into(), "Iambic A (alternate dits and dahs)".into(), iambic_a)?,
        check(app, "squeeze:iambic_b".into(),
              "Iambic B (alternate, plus one more on release)".into(), c.squeeze == "iambic_b")?,
    ];
    let squeeze_title = match c.squeeze.as_str() {
        "space" => format!("space after {} ms", c.squeeze_ms),
        "iambic_b" => "iambic B".to_string(),
        _ => "iambic A".to_string(),
    };
    let mut squeeze_menu = SubmenuBuilder::new(app, format!("Both paddles: {squeeze_title}"));
    for item in &squeezes {
        squeeze_menu = squeeze_menu.item(item);
    }
    squeeze_menu = squeeze_menu.separator();
    for d in [100u64, 150, 200, 250, 300, 400, 500] {
        squeeze_menu = squeeze_menu.item(&check(app, format!("squeezems:{d}"),
            format!("Space after holding both for {d} ms"), c.squeeze_ms == d)?);
    }
    let squeeze_menu = squeeze_menu.build()?;
    let mut pitches = vec![];
    for hz in [500u32, 600, 700, 800] {
        pitches.push(check(app, format!("hz:{hz}"), format!("{hz} Hz"), c.tone_hz == hz)?);
    }
    let mut volumes = vec![];
    for v in [25u32, 50, 75, 100] {
        volumes.push(check(app, format!("vol:{v}"), format!("{v}%"), c.volume == v)?);
    }

    let word_title = if c.auto_space_ms > 0 {
        format!("{} ms after a letter", c.auto_space_ms)
    } else {
        "off".into()
    };
    let hold_title = if !c.hold_repeat {
        "off".to_string()
    } else if c.hold_delay_ms == 0 {
        "immediately".to_string()
    } else {
        format!("{} ms", c.hold_delay_ms)
    };

    let needs_permission = !has_permission();
    PERMISSION_ITEM.store(needs_permission, Ordering::Relaxed);
    let mut menu = MenuBuilder::new(app);
    if needs_permission {
        menu = menu.text("perm", PERMISSION.0).separator();
    }
    let autostart = app.autolaunch().is_enabled().unwrap_or(false);

    let menu = menu
        .item(&activate_menu(app, c)?)
        .item(&submenu(app, format!("Mode: {}", c.mode), modes)?)
        .item(&submenu(app, format!("Speed: {} wpm", c.wpm), speeds)?)
        .item(&submenu(app, format!("Letter pause: {}", ms(c, c.letter_gap)), letters)?)
        .item(&submenu(app, format!("Auto space: {word_title}"), words)?)
        .item(&submenu(app, format!("Hold to repeat: {hold_title}"), holds)?)
        .item(&squeeze_menu)
        .item(&keys_menu(app, c)?)
        .item(&winkeyer_menu(app, c)?)
        .separator()
        .item(&check(app, "upper".into(), "Capitals".into(), c.upper)?);
    #[cfg(not(target_os = "linux"))]
    let menu = menu.item(&check(app, "overlay".into(), "Show keyed elements".into(), c.show_overlay)?);
    menu
        .item(&check(app, "sidetone".into(), "Sidetone".into(), c.sidetone)?)
        .item(&submenu(app, format!("Pitch: {} Hz", c.tone_hz), pitches)?)
        .item(&submenu(app, format!("Volume: {}%", c.volume), volumes)?)
        .separator()
        .item(&check(app, "autostart".into(), "Start at login".into(), autostart)?)
        .text("reset", "Reset to defaults")
        .text("quit", "Quit MorseKeys")
        .build()
}

fn on_menu(app: &AppHandle, id: &str, state: &State) {
    if id == "quit" {
        winkeyer::shutdown();
        app.exit(0);
        return;
    }
    if id == "wkscan" {
        refresh_menu(app, &state.cfg.read().unwrap().clone());
        return;
    }
    if id == "perm" {
        let _ = std::process::Command::new(PERMISSION.1).arg(PERMISSION.2).spawn();
        return;
    }
    if id == "autostart" {
        let launcher = app.autolaunch();
        let _ = if launcher.is_enabled().unwrap_or(false) { launcher.disable() } else { launcher.enable() };
        // rebuild so the check mark shows what actually happened
        refresh_menu(app, &state.cfg.read().unwrap().clone());
        return;
    }
    let (key, value) = id.split_once(':').unwrap_or((id, ""));
    if key == "bind" && value != "reset" {
        // the next key pressed becomes this role's key; see the tap status callback
        if let Some(role) = Role::from_id(value) {
            start_capture(app, state, CaptureTarget::Role(role),
                          format!("CW: press a key for {} (Esc cancels)", role.label()));
        }
        return;
    }
    let no_toggle_key = state.cfg.read().unwrap().toggle_key.is_empty();
    if key == "bindtoggle" || (id == "activate:toggle" && no_toggle_key) {
        start_capture(app, state, CaptureTarget::Toggle,
                      "CW: press the key that turns Morse on/off (Esc cancels)".to_string());
        return;
    }
    let snapshot = {
        let mut c = state.cfg.write().unwrap();
        match key {
            "bind" => c.keys = config::Keys::default(),
            "unbind" => match Role::from_id(value) {
                Some(role) => c.keys.set(role, String::new()),
                None => return,
            },
            "mode" => c.mode = value.to_string(),
            "activate" => c.activate = value.to_string(),
            "squeeze" => c.squeeze = value.to_string(),
            "squeezems" => c.squeeze_ms = value.parse().unwrap_or(c.squeeze_ms),
            "wkreverse" => c.winkeyer_reverse = !c.winkeyer_reverse,
            "wk" => c.winkeyer_port = value.to_string(),
            "wpm" => c.wpm = value.parse().unwrap_or(c.wpm),
            "letter" => c.letter_gap = value.parse().unwrap_or(c.letter_gap),
            "autospace" => c.auto_space_ms = value.parse().unwrap_or(c.auto_space_ms),
            "hold" => match value.parse() {
                Ok(d) => {
                    c.hold_repeat = true;
                    c.hold_delay_ms = d;
                }
                Err(_) => c.hold_repeat = false,
            },
            "hz" => c.tone_hz = value.parse().unwrap_or(c.tone_hz),
            "vol" => c.volume = value.parse().unwrap_or(c.volume),
            "upper" => c.upper = !c.upper,
            "overlay" => c.show_overlay = !c.show_overlay,
            "sidetone" => c.sidetone = !c.sidetone,
            "reset" => *c = Config::default(),
            _ => return,
        }
        c.clone()
    };
    snapshot.save(&state.path);
    state.tone.configure(&snapshot);
    let _ = state.tx.send(engine::Msg::Reset);
    // rebuild so titles and check marks show the new values
    refresh_menu(app, &snapshot);
    set_tray_text(app, active_title(&snapshot));
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, None))
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let path = app.path().app_config_dir()?.join("config.json");
            let cfg: Shared = Arc::new(RwLock::new(Config::load(&path)));
            let snapshot = cfg.read().unwrap().clone();

            let tone = Tone::spawn();
            tone.configure(&snapshot);
            // not on Linux yet: a Wayland desktop may give the overlay keyboard
            // focus, which would take typing away from the app being keyed into
            #[cfg(not(target_os = "linux"))]
            create_overlay(app)?;
            let (overlay_app, overlay_cfg) = (app.handle().clone(), cfg.clone());
            let tx = engine::spawn(cfg.clone(), tone.clone(), move |elements, result| {
                let show = overlay_cfg.read().unwrap().show_overlay;
                let state = OverlayState {
                    elements: if show { elements.to_string() } else { String::new() },
                    result: result.map(str::to_string),
                    message: None,
                };
                let _ = overlay_app.emit(OVERLAY, state);
            });

            let (wk_app, wk_cfg) = (app.handle().clone(), cfg.clone());
            winkeyer::spawn(cfg.clone(), tx.clone(), move || {
                // the menu shows the connection status; rebuild it on the main thread
                let (app, cfg) = (wk_app.clone(), wk_cfg.clone());
                let _ = wk_app.run_on_main_thread(move || {
                    refresh_menu(&app, &cfg.read().unwrap().clone());
                });
            });

            let menu = build_menu(app.handle(), &snapshot)?;
            let state = State { cfg: cfg.clone(), path: path.clone(), tone, tx: tx.clone() };
            let tray = TrayIconBuilder::with_id(TRAY_ID).title("CW").tooltip("MorseKeys");
            // macOS shows the "CW" text; other systems need an icon to click
            #[cfg(not(target_os = "macos"))]
            let tray = match app.default_window_icon() {
                Some(icon) => tray.icon(icon.clone()),
                None => tray,
            };
            tray.menu(&menu)
                .on_menu_event(move |app, event| on_menu(app, event.id().as_ref(), &state))
                .build(app)?;

            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            {
                let handle = app.handle().clone();
                let cfg2 = cfg.clone();
                tap::start(cfg, tx, move |status| {
                    println!("status: {status:?}");
                    let title = match status {
                        hook::Status::NoPermission => "CW ⚠",
                        hook::Status::Active(true) => "CW ●",
                        hook::Status::Active(false) => "CW",
                        hook::Status::Captured(target, key) => {
                            // menus must be rebuilt on the main thread
                            let (cfg, path, app) = (cfg2.clone(), path.clone(), handle.clone());
                            let _ = handle.run_on_main_thread(move || {
                                let snapshot = {
                                    let mut c = cfg.write().unwrap();
                                    match (target, key) {
                                        (CaptureTarget::Role(role), Some(key)) => c.keys.set(role, key),
                                        (CaptureTarget::Toggle, Some(key)) => {
                                            c.toggle_key = key;
                                            c.activate = "toggle".into();
                                        }
                                        (_, None) => {}
                                    }
                                    c.clone()
                                };
                                snapshot.save(&path);
                                refresh_menu(&app, &snapshot);
                                set_tray_text(&app, active_title(&snapshot));
                                // clear the on-screen prompt
                                #[cfg(not(target_os = "macos"))]
                                let _ = app.emit(OVERLAY, OverlayState {
                                    elements: String::new(),
                                    result: None,
                                    message: None,
                                });
                            });
                            return;
                        }
                    };
                    set_tray_text(&handle, title);
                    // show or hide the "allow Accessibility" item when the answer changes
                    if PERMISSION_ITEM.load(Ordering::Relaxed) == tap::has_permission() {
                        let (cfg, app) = (cfg2.clone(), handle.clone());
                        let _ = handle.run_on_main_thread(move || {
                            refresh_menu(&app, &cfg.read().unwrap().clone());
                        });
                    }
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building MorseKeys")
        .run(|_app, event| {
            // a tray app has no windows; only quit when asked to
            if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                if code.is_none() {
                    api.prevent_exit();
                }
            }
        });
}
