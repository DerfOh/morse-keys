//! Linux key hook. Each keyboard is read at device level (evdev) and grabbed,
//! and everything that is not Morse keying is passed on through a virtual
//! keyboard (uinput). This works the same under X11 and Wayland. Decoded text
//! is typed through the same virtual keyboard.
//!
//! Needs read access to /dev/input/event* and write access to /dev/uinput;
//! see the README for the one-time setup.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, Device, EventType, InputEvent, KeyCode, LedCode, RelativeAxisCode};

use crate::config::{Config, Role, Shared};
use crate::engine::Msg;
pub use crate::hook::{Status, Target};

const VIRTUAL_NAME: &str = "MorseKeys virtual keyboard";

const KEY_ESC: u16 = 1;
const KEY_BACKSPACE: u16 = 14;
const KEY_ENTER: u16 = 28;
const KEY_A: u16 = 30;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_CAPSLOCK: u16 = 58;

/// Ctrl, Alt and Super keys: (key code, name).
const COMBO_MODIFIERS: &[(u16, &str)] = &[
    (29, "lctrl"), (97, "rctrl"), (56, "lalt"), (100, "ralt"), (125, "lwin"), (126, "rwin"),
];

/// Key codes of the letters a to z.
const LETTERS: [u16; 26] = [
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17,
    45, 21, 44,
];

/// Portable name for a Linux key code; the same names as on macOS and
/// Windows wherever the key exists there.
fn key_name(code: u16) -> String {
    const NAMES: &[(u16, &str)] = &[
        (105, "left"), (106, "right"), (108, "down"), (103, "up"),
        (13, "="), (12, "-"), (27, "]"), (26, "["), (40, "'"), (39, ";"), (43, "\\"),
        (51, ","), (53, "/"), (52, "."), (41, "`"),
        (28, "return"), (15, "tab"), (57, "space"), (14, "backspace"), (1, "escape"),
        (102, "home"), (107, "end"), (104, "pageup"), (109, "pagedown"), (111, "forwarddelete"),
        (42, "lshift"), (54, "rshift"), (11, "0"), (87, "f11"), (88, "f12"),
    ];
    if let Some((_, n)) = NAMES.iter().chain(COMBO_MODIFIERS).find(|(c, _)| *c == code) {
        return n.to_string();
    }
    if let Some(i) = LETTERS.iter().position(|c| *c == code) {
        return ((b'a' + i as u8) as char).to_string();
    }
    match code {
        2..=10 => ((b'1' + (code - 2) as u8) as char).to_string(),
        59..=68 => format!("f{}", code - 58),
        _ => format!("key{code}"),
    }
}

/// Key code and whether Shift is needed to type `ch` on a US layout.
fn key_for_char(ch: char) -> Option<(u16, bool)> {
    let lower = ch.to_ascii_lowercase();
    if lower.is_ascii_lowercase() {
        return Some((LETTERS[(lower as u8 - b'a') as usize], ch.is_ascii_uppercase()));
    }
    Some(match ch {
        '1'..='9' => (2 + (ch as u8 - b'1') as u16, false),
        '0' => (11, false),
        ' ' => (57, false),
        '.' => (52, false),
        ',' => (51, false),
        '/' => (53, false),
        '?' => (53, true),
        '\'' => (40, false),
        '"' => (40, true),
        ';' => (39, false),
        ':' => (39, true),
        '=' => (13, false),
        '+' => (13, true),
        '-' => (12, false),
        '_' => (12, true),
        '!' => (2, true),
        '@' => (3, true),
        '$' => (5, true),
        '&' => (8, true),
        '(' => (10, true),
        ')' => (11, true),
        _ => return None,
    })
}

struct Ctx {
    cfg: Shared,
    tx: Mutex<Sender<Msg>>,
    status: Box<dyn Fn(Status) + Send + Sync>,
}

static CTX: OnceLock<Ctx> = OnceLock::new();
/// The virtual keyboard that passes keys on and types decoded text.
static VIRTUAL: Mutex<Option<VirtualDevice>> = Mutex::new(None);
/// True once at least one keyboard has been grabbed.
static READY: AtomicBool = AtomicBool::new(false);
/// Device nodes currently being read.
static OPEN: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
/// Caps Lock state: read from the keyboard's LED once, then tracked from the key.
static CAPS: AtomicBool = AtomicBool::new(false);
static CAPS_KNOWN: AtomicBool = AtomicBool::new(false);
/// Bit i is set while COMBO_MODIFIERS[i] is held and was passed on.
static MODIFIERS_DOWN: AtomicU32 = AtomicU32::new(0);
/// Keys whose key-down we swallowed, so the matching key-up is swallowed too.
/// None = swallow the key-up silently (toggle key, key capture).
static SWALLOWED: Mutex<Option<HashMap<u16, Option<Role>>>> = Mutex::new(None);
/// On/off state when activation is by toggle key.
static TOGGLED: AtomicBool = AtomicBool::new(false);
/// When set, the next key pressed is assigned instead of keyed.
static CAPTURE: Mutex<Option<Target>> = Mutex::new(None);

/// Wait for the next key press and report it as the new key for `target`.
pub fn capture(target: Option<Target>) {
    *CAPTURE.lock().unwrap() = target;
}

/// Whether Morse keying is currently switched on.
pub fn is_active(cfg: &Config) -> bool {
    match cfg.activate.as_str() {
        "toggle" => TOGGLED.load(Ordering::Relaxed),
        "always" => true,
        _ => CAPS.load(Ordering::Relaxed),
    }
}

/// True once a keyboard is being read, which needs access to the input devices.
pub fn has_permission() -> bool {
    READY.load(Ordering::Relaxed)
}

fn send(ctx: &Ctx, msg: Msg) {
    let _ = ctx.tx.lock().unwrap().send(msg);
}

fn emit_key(code: u16, value: i32) {
    if let Some(v) = VIRTUAL.lock().unwrap().as_mut() {
        let _ = v.emit(&[InputEvent::new(EventType::KEY.0, code, value)]);
    }
}

/// Type decoded text through the virtual keyboard (US layout).
pub fn type_text(s: &str) {
    for ch in s.chars() {
        let Some((code, mut shift)) = key_for_char(ch) else { continue };
        // with Caps Lock on, Shift is what makes a letter lower case
        if ch.is_ascii_alphabetic() && CAPS.load(Ordering::Relaxed) {
            shift = !shift;
        }
        if shift {
            emit_key(KEY_LEFTSHIFT, 1);
        }
        emit_key(code, 1);
        emit_key(code, 0);
        if shift {
            emit_key(KEY_LEFTSHIFT, 0);
        }
        thread::sleep(Duration::from_millis(2));
    }
}

pub fn backspace() {
    emit_key(KEY_BACKSPACE, 1);
    emit_key(KEY_BACKSPACE, 0);
}

enum Action {
    Key(Role),
    Toggle,
}

fn decide(ctx: &Ctx, name: &str) -> Option<Action> {
    let cfg = ctx.cfg.read().unwrap();
    // Ctrl, Alt or Super is held as an ordinary modifier: leave the combination alone
    if MODIFIERS_DOWN.load(Ordering::Relaxed) != 0 {
        return None;
    }
    if cfg.is_toggle_key(name) {
        return Some(Action::Toggle);
    }
    if !is_active(&cfg) {
        return None;
    }
    cfg.role_for(name).map(Action::Key)
}

/// Handle one key event (value 0 = up, 1 = down, 2 = auto-repeat).
/// Returns true if the event should be swallowed.
fn handle(ctx: &Ctx, code: u16, value: i32) -> bool {
    if code == KEY_CAPSLOCK {
        if value == 1 {
            let caps = !CAPS.fetch_xor(true, Ordering::Relaxed);
            if ctx.cfg.read().unwrap().activate == "caps" {
                if !caps {
                    send(ctx, Msg::Reset);
                }
                (ctx.status)(Status::Active(caps));
            }
        }
        return false;
    }

    let mut guard = SWALLOWED.lock().unwrap();
    let swallowed = guard.get_or_insert_with(HashMap::new);

    if value == 0 {
        return match swallowed.remove(&code) {
            Some(Some(role)) => {
                send(ctx, Msg::Up(role));
                true
            }
            Some(None) => true,
            None => false,
        };
    }

    if let Some(held) = swallowed.get(&code) {
        // only backspace auto-repeats; the keyer does its own repeating
        if value == 2 && *held == Some(Role::Backspace) {
            send(ctx, Msg::Down(Role::Backspace));
        }
        return true;
    }
    if value != 1 {
        return false;
    }

    if let Some(target) = CAPTURE.lock().unwrap().take() {
        let key = (code != KEY_ESC).then(|| key_name(code));
        swallowed.insert(code, None); // swallow the matching key-up too
        drop(guard);
        (ctx.status)(Status::Captured(target, key));
        return true;
    }

    match decide(ctx, &key_name(code)) {
        Some(Action::Key(role)) => {
            swallowed.insert(code, Some(role));
            send(ctx, Msg::Down(role));
            true
        }
        Some(Action::Toggle) => {
            swallowed.insert(code, None);
            let on = !TOGGLED.fetch_xor(true, Ordering::Relaxed);
            if !on {
                send(ctx, Msg::Reset);
            }
            drop(guard);
            (ctx.status)(Status::Active(on));
            true
        }
        None => false,
    }
}

/// Remember which combination modifiers are held (only those passed on).
fn track_modifier(code: u16, value: i32) {
    if let Some(i) = COMBO_MODIFIERS.iter().position(|(c, _)| *c == code) {
        match value {
            0 => MODIFIERS_DOWN.fetch_and(!(1 << i), Ordering::Relaxed),
            _ => MODIFIERS_DOWN.fetch_or(1 << i, Ordering::Relaxed),
        };
    }
}

fn is_keyboard(dev: &Device) -> bool {
    if dev.name() == Some(VIRTUAL_NAME) || dev.supported_absolute_axes().is_some() {
        return false;
    }
    dev.supported_keys()
        .is_some_and(|keys| keys.contains(KeyCode(KEY_A)) && keys.contains(KeyCode(KEY_ENTER)))
}

fn create_virtual() -> std::io::Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    // keyboard keys, mouse buttons (for keyboards with a built-in pointer), media keys
    for code in (1..=0xffu16).chain(0x110..=0x117).chain(0x160..=0x21f) {
        keys.insert(KeyCode(code));
    }
    let mut axes = AttributeSet::<RelativeAxisCode>::new();
    for code in [0x00u16, 0x01, 0x06, 0x08, 0x0b, 0x0c] {
        axes.insert(RelativeAxisCode(code));
    }
    VirtualDevice::builder()?
        .name(VIRTUAL_NAME)
        .with_keys(&keys)?
        .with_relative_axes(&axes)?
        .build()
}

/// Read one keyboard until it goes away.
fn run_device(ctx: &Ctx, mut dev: Device) {
    // grabbing while a key is held would leave it stuck down for other apps
    for _ in 0..150 {
        match dev.get_key_state() {
            Ok(state) if state.iter().next().is_some() => thread::sleep(Duration::from_millis(20)),
            _ => break,
        }
    }
    if !CAPS_KNOWN.swap(true, Ordering::Relaxed) {
        let on = dev.get_led_state().is_ok_and(|leds| leds.contains(LedCode::LED_CAPSL));
        CAPS.store(on, Ordering::Relaxed);
    }
    if dev.grab().is_err() {
        return;
    }
    if !READY.swap(true, Ordering::Relaxed) {
        let active = is_active(&ctx.cfg.read().unwrap());
        (ctx.status)(Status::Active(active));
    }

    // keys we passed on that are still down, to release if the keyboard is unplugged
    let mut passed: HashSet<u16> = HashSet::new();
    loop {
        let events: Vec<InputEvent> = match dev.fetch_events() {
            Ok(events) => events.collect(),
            Err(_) => break,
        };
        for ev in events {
            let kind = ev.event_type();
            if kind == EventType::KEY {
                let (code, value) = (ev.code(), ev.value());
                if handle(ctx, code, value) {
                    continue;
                }
                track_modifier(code, value);
                if value == 0 {
                    passed.remove(&code);
                } else {
                    passed.insert(code);
                }
                emit_key(code, value);
            } else if kind == EventType::RELATIVE {
                if let Some(v) = VIRTUAL.lock().unwrap().as_mut() {
                    let _ = v.emit(&[InputEvent::new(kind.0, ev.code(), ev.value())]);
                }
            }
        }
    }
    for code in passed {
        track_modifier(code, 0);
        emit_key(code, 0);
    }
    if let Ok(mut guard) = SWALLOWED.lock() {
        *guard = None;
    }
    send(ctx, Msg::Reset);
}

/// Start the hook. A background thread keeps looking for keyboards, so
/// granting access or plugging one in takes effect without a restart.
pub fn start(cfg: Shared, tx: Sender<Msg>, status: impl Fn(Status) + Send + Sync + 'static) {
    let _ = CTX.set(Ctx { cfg, tx: Mutex::new(tx), status: Box::new(status) });
    thread::spawn(|| {
        let ctx = CTX.get().unwrap();
        // device nodes that turned out not to be keyboards
        let mut skip: HashSet<PathBuf> = HashSet::new();
        loop {
            let have_virtual = {
                let mut virt = VIRTUAL.lock().unwrap();
                if virt.is_none() {
                    *virt = create_virtual().ok();
                }
                virt.is_some()
            };
            if have_virtual {
                let mut present: HashSet<PathBuf> = HashSet::new();
                for entry in std::fs::read_dir("/dev/input").into_iter().flatten().flatten() {
                    let path = entry.path();
                    let is_event = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("event"));
                    if !is_event {
                        continue;
                    }
                    present.insert(path.clone());
                    if skip.contains(&path)
                        || OPEN.lock().unwrap().get_or_insert_with(HashSet::new).contains(&path)
                    {
                        continue;
                    }
                    // no access yet: try again on the next pass
                    let Ok(dev) = Device::open(&path) else { continue };
                    if !is_keyboard(&dev) {
                        skip.insert(path);
                        continue;
                    }
                    OPEN.lock().unwrap().get_or_insert_with(HashSet::new).insert(path.clone());
                    thread::spawn(move || {
                        run_device(ctx, dev);
                        if let Some(open) = OPEN.lock().unwrap().as_mut() {
                            open.remove(&path);
                        }
                    });
                }
                // a node that went away may come back as a different device
                skip.retain(|p| present.contains(p));
            }
            if !READY.load(Ordering::Relaxed) {
                (ctx.status)(Status::NoPermission);
            }
            thread::sleep(Duration::from_secs(2));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_decodable_character_can_be_typed() {
        for (_, text) in crate::decoder::TABLE {
            for ch in text.chars() {
                assert!(key_for_char(ch).is_some(), "no key for {ch:?}");
                assert!(key_for_char(ch.to_ascii_uppercase()).is_some());
            }
        }
        assert_eq!(key_for_char('a'), Some((30, false)));
        assert_eq!(key_for_char('Z'), Some((44, true)));
        assert_eq!(key_for_char('?'), Some((53, true)));
    }

    #[test]
    fn key_names_match_the_other_systems() {
        assert_eq!(key_name(105), "left");
        assert_eq!(key_name(16), "q");
        assert_eq!(key_name(2), "1");
        assert_eq!(key_name(11), "0");
        assert_eq!(key_name(59), "f1");
        assert_eq!(key_name(68), "f10");
        assert_eq!(key_name(29), "lctrl");
    }
}
