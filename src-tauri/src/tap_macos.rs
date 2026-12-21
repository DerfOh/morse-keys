//! macOS keyboard hook: a session event tap that swallows the keying keys
//! while Caps Lock is on and forwards them to the engine.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use crate::config::{Role, Shared};
use crate::engine::Msg;

#[derive(Clone, Debug)]
pub enum Status {
    /// The tap could not be created: Accessibility permission is missing.
    NoPermission,
    /// Morse keying switched on or off.
    Active(bool),
    /// A key was pressed while waiting to assign one (None = cancelled).
    Captured(Target, Option<String>),
}

/// What a captured key press is being assigned to.
#[derive(Clone, Copy, Debug)]
pub enum Target {
    Role(Role),
    Toggle,
}

type Ref = *mut c_void;
type TapCallback = unsafe extern "C" fn(Ref, u32, Ref, *mut c_void) -> Ref;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64,
                        cb: TapCallback, user: *mut c_void) -> Ref;
    fn CGEventTapEnable(tap: Ref, enable: bool);
    fn CGEventGetIntegerValueField(event: Ref, field: u32) -> i64;
    fn CGEventGetFlags(event: Ref) -> u64;
    fn CGEventSourceFlagsState(state_id: i32) -> u64;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: *const c_void;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: Ref, order: isize) -> Ref;
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopAddSource(rl: Ref, source: Ref, mode: *const c_void);
    fn CFRunLoopRun();
    static kCFRunLoopCommonModes: *const c_void;
    static kCFBooleanTrue: *const c_void;
    fn CFDictionaryCreate(alloc: *const c_void, keys: *const *const c_void,
                          values: *const *const c_void, count: isize,
                          key_callbacks: *const c_void, value_callbacks: *const c_void) -> Ref;
    fn CFRelease(cf: *const c_void);
}

const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER: u32 = 0xFFFF_FFFF;
const FIELD_AUTOREPEAT: u32 = 8;
const FIELD_KEYCODE: u32 = 9;
const FIELD_SOURCE_PID: u32 = 41;
const FLAG_CAPS: u64 = 0x1_0000;
const FLAG_CTRL_ALT_CMD: u64 = 0x4_0000 | 0x8_0000 | 0x10_0000;

/// Modifier keys: (key code, name, device-specific flag bit that is set while
/// that particular key is down). They arrive as flags-changed events.
const MODIFIERS: &[(i64, &str, u64)] = &[
    (59, "lctrl", 0x1), (62, "rctrl", 0x2000),
    (56, "lshift", 0x2), (60, "rshift", 0x4),
    (58, "lalt", 0x20), (61, "ralt", 0x40),
    (55, "lcmd", 0x8), (54, "rcmd", 0x10),
];
/// Device bits for Ctrl, Option and Command (not Shift).
const DEVICE_CTRL_ALT_CMD: u64 = 0x1 | 0x2000 | 0x20 | 0x40 | 0x8 | 0x10;

/// True if Ctrl/Option/Command is held and it is not one of our own keying
/// keys. Those combinations (Cmd+Left and so on) are left alone.
fn foreign_modifiers(flags: u64, cfg: &crate::config::Config) -> bool {
    if flags & FLAG_CTRL_ALT_CMD == 0 {
        return false;
    }
    let device = flags & DEVICE_CTRL_ALT_CMD;
    if device == 0 {
        return true; // no per-key detail on this event; be conservative
    }
    let ours = MODIFIERS
        .iter()
        .filter(|(_, name, _)| cfg.role_for(name).is_some() || cfg.is_toggle_key(name))
        .fold(0, |acc, (_, _, bit)| acc | bit);
    device & !ours != 0
}

struct Ctx {
    cfg: Shared,
    tx: Mutex<Sender<Msg>>,
    status: Box<dyn Fn(Status) + Send + Sync>,
}

static TAP: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static CTX: OnceLock<Ctx> = OnceLock::new();
static CAPS: AtomicBool = AtomicBool::new(false);
/// Keys whose key-down we swallowed, so the matching key-up is swallowed too.
/// None = swallow the key-up silently (toggle key, key capture).
static SWALLOWED: Mutex<Option<HashMap<i64, Option<Role>>>> = Mutex::new(None);
/// On/off state when activation is by toggle key.
static TOGGLED: AtomicBool = AtomicBool::new(false);

/// When set, the next key pressed is assigned to this role instead of keyed.
static CAPTURE: Mutex<Option<Target>> = Mutex::new(None);

const ESCAPE: i64 = 53;

/// Portable name for a macOS virtual key code (ANSI layout positions).
fn key_name(code: i64) -> String {
    const NAMES: &[(i64, &str)] = &[
        (123, "left"), (124, "right"), (125, "down"), (126, "up"),
        (0, "a"), (1, "s"), (2, "d"), (3, "f"), (4, "h"), (5, "g"), (6, "z"), (7, "x"),
        (8, "c"), (9, "v"), (11, "b"), (12, "q"), (13, "w"), (14, "e"), (15, "r"),
        (16, "y"), (17, "t"), (31, "o"), (32, "u"), (34, "i"), (35, "p"), (37, "l"),
        (38, "j"), (40, "k"), (45, "n"), (46, "m"),
        (18, "1"), (19, "2"), (20, "3"), (21, "4"), (23, "5"), (22, "6"), (26, "7"),
        (28, "8"), (25, "9"), (29, "0"),
        (24, "="), (27, "-"), (30, "]"), (33, "["), (39, "'"), (41, ";"), (42, "\\"),
        (43, ","), (44, "/"), (47, "."), (50, "`"),
        (36, "return"), (48, "tab"), (49, "space"), (51, "backspace"), (53, "escape"),
        (115, "home"), (119, "end"), (116, "pageup"), (121, "pagedown"), (117, "forwarddelete"),
        (122, "f1"), (120, "f2"), (99, "f3"), (118, "f4"), (96, "f5"), (97, "f6"),
        (98, "f7"), (100, "f8"), (101, "f9"), (109, "f10"), (103, "f11"), (111, "f12"),
    ];
    NAMES
        .iter()
        .find(|(c, _)| *c == code)
        .map_or_else(|| format!("key{code}"), |(_, n)| n.to_string())
}

/// Wait for the next key press and report it as the new key for `role`.
pub fn capture(target: Option<Target>) {
    *CAPTURE.lock().unwrap() = target;
}

/// Whether Morse keying is currently switched on.
pub fn is_active(cfg: &crate::config::Config) -> bool {
    match cfg.activate.as_str() {
        "toggle" => TOGGLED.load(Ordering::Relaxed),
        "always" => true,
        _ => CAPS.load(Ordering::Relaxed),
    }
}

fn send(ctx: &Ctx, msg: Msg) {
    let _ = ctx.tx.lock().unwrap().send(msg);
}

/// What a pressed key does right now, if anything.
enum Action {
    Key(Role),
    Toggle,
}

fn decide(ctx: &Ctx, flags: u64, name: &str) -> Option<Action> {
    let cfg = ctx.cfg.read().unwrap();
    if foreign_modifiers(flags, &cfg) {
        return None;
    }
    if cfg.is_toggle_key(name) {
        return Some(Action::Toggle);
    }
    let active = match cfg.activate.as_str() {
        "toggle" => TOGGLED.load(Ordering::Relaxed),
        "always" => true,
        _ => flags & FLAG_CAPS != 0,
    };
    if !active {
        return None;
    }
    cfg.role_for(name).map(Action::Key)
}

fn apply(ctx: &Ctx, swallowed: &mut HashMap<i64, Option<Role>>, code: i64, action: Action) {
    match action {
        Action::Key(role) => {
            swallowed.insert(code, Some(role));
            send(ctx, Msg::Down(role));
        }
        Action::Toggle => {
            swallowed.insert(code, None);
            let on = !TOGGLED.fetch_xor(true, Ordering::Relaxed);
            if !on {
                send(ctx, Msg::Reset);
            }
            (ctx.status)(Status::Active(on));
        }
    }
}

/// Finish a key press we swallowed earlier. Returns false if it was not ours.
fn release(ctx: &Ctx, swallowed: &mut HashMap<i64, Option<Role>>, code: i64) -> bool {
    match swallowed.remove(&code) {
        Some(Some(role)) => {
            send(ctx, Msg::Up(role));
            true
        }
        Some(None) => true,
        None => false,
    }
}

unsafe extern "C" fn on_event(_proxy: Ref, etype: u32, event: Ref, _user: *mut c_void) -> Ref {
    let Some(ctx) = CTX.get() else { return event };
    unsafe {
        if etype == TAP_DISABLED_BY_TIMEOUT || etype == TAP_DISABLED_BY_USER {
            CGEventTapEnable(TAP.load(Ordering::Relaxed), true);
            // key releases may have been missed while the tap was off
            if let Ok(mut guard) = SWALLOWED.lock() {
                *guard = None;
            }
            send(ctx, Msg::Reset);
            return event;
        }
        let flags = CGEventGetFlags(event);

        if etype == FLAGS_CHANGED {
            let caps = flags & FLAG_CAPS != 0;
            if CAPS.swap(caps, Ordering::Relaxed) != caps
                && ctx.cfg.read().unwrap().activate == "caps"
            {
                if !caps {
                    send(ctx, Msg::Reset);
                }
                (ctx.status)(Status::Active(caps));
            }
            // a modifier key used as a keying or toggle key
            let code = CGEventGetIntegerValueField(event, FIELD_KEYCODE);
            let Some(&(_, name, bit)) = MODIFIERS.iter().find(|(c, _, _)| *c == code) else {
                return event;
            };
            let mut guard = SWALLOWED.lock().unwrap();
            let swallowed = guard.get_or_insert_with(HashMap::new);
            if flags & bit == 0 {
                return if release(ctx, swallowed, code) { ptr::null_mut() } else { event };
            }
            if let Some(target) = CAPTURE.lock().unwrap().take() {
                swallowed.insert(code, None);
                drop(guard);
                (ctx.status)(Status::Captured(target, Some(name.to_string())));
                return ptr::null_mut();
            }
            return match decide(ctx, flags, name) {
                Some(action) => {
                    apply(ctx, swallowed, code, action);
                    ptr::null_mut()
                }
                None => event,
            };
        }

        // never react to the keystrokes this app types itself
        if CGEventGetIntegerValueField(event, FIELD_SOURCE_PID) == std::process::id() as i64 {
            return event;
        }

        let code = CGEventGetIntegerValueField(event, FIELD_KEYCODE);
        let mut guard = SWALLOWED.lock().unwrap();
        let swallowed = guard.get_or_insert_with(HashMap::new);

        if etype == KEY_UP {
            return if release(ctx, swallowed, code) { ptr::null_mut() } else { event };
        }
        if etype != KEY_DOWN {
            return event;
        }

        if CGEventGetIntegerValueField(event, FIELD_AUTOREPEAT) != 0 {
            return match swallowed.get(&code) {
                // only backspace auto-repeats; the keyer does its own repeating
                Some(Some(Role::Backspace)) => {
                    send(ctx, Msg::Down(Role::Backspace));
                    ptr::null_mut()
                }
                Some(_) => ptr::null_mut(),
                None => event,
            };
        }

        if let Some(target) = CAPTURE.lock().unwrap().take() {
            let key = (code != ESCAPE).then(|| key_name(code));
            swallowed.insert(code, None); // swallow the matching key-up too
            drop(guard);
            (ctx.status)(Status::Captured(target, key));
            return ptr::null_mut();
        }

        match decide(ctx, flags, &key_name(code)) {
            Some(action) => {
                apply(ctx, swallowed, code, action);
                ptr::null_mut()
            }
            None => event,
        }
    }
}

/// Start the hook on its own thread. If Accessibility permission is missing
/// it keeps retrying, so granting it takes effect without a restart.
/// True once the key hook is installed, which needs the Accessibility permission.
pub fn has_permission() -> bool {
    !TAP.load(Ordering::Relaxed).is_null()
}

/// Ask macOS to show its "allow this app" dialog, which also adds the app to
/// the Accessibility list so the user only has to switch it on.
fn request_permission() {
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let values = [kCFBooleanTrue];
        let options = CFDictionaryCreate(ptr::null(), keys.as_ptr(), values.as_ptr(), 1,
                                         ptr::null(), ptr::null());
        AXIsProcessTrustedWithOptions(options);
        CFRelease(options);
    }
}

pub fn start(cfg: Shared, tx: Sender<Msg>, status: impl Fn(Status) + Send + Sync + 'static) {
    let _ = CTX.set(Ctx { cfg, tx: Mutex::new(tx), status: Box::new(status) });
    thread::spawn(|| unsafe {
        let ctx = CTX.get().unwrap();
        let mask = (1u64 << KEY_DOWN) | (1 << KEY_UP) | (1 << FLAGS_CHANGED);
        let mut asked = false;
        let tap = loop {
            // session tap, head insert, active (may drop events)
            let tap = CGEventTapCreate(1, 0, 0, mask, on_event, ptr::null_mut());
            if !tap.is_null() {
                break tap;
            }
            if !asked {
                asked = true;
                request_permission();
            }
            (ctx.status)(Status::NoPermission);
            thread::sleep(Duration::from_secs(2));
        };
        TAP.store(tap, Ordering::Relaxed);
        let source = CFMachPortCreateRunLoopSource(ptr::null(), tap, 0);
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);

        let caps = CGEventSourceFlagsState(0) & FLAG_CAPS != 0;
        CAPS.store(caps, Ordering::Relaxed);
        let active = is_active(&ctx.cfg.read().unwrap());
        (ctx.status)(Status::Active(active));
        CFRunLoopRun();
    });
}
