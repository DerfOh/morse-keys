//! Windows key hook: a low-level keyboard hook that can swallow keys.
//! Mirrors tap_macos.rs; the keyer itself lives in engine.rs.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::thread;

use crate::config::{Config, Role, Shared};
use crate::engine::Msg;
pub use crate::hook::{Status, Target};

#[repr(C)]
struct KbdLlHookStruct {
    vk_code: u32,
    scan_code: u32,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Message {
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
}

type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;

#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowsHookExW(id: i32, proc: Option<HookProc>, module: *mut c_void, thread: u32) -> *mut c_void;
    fn CallNextHookEx(hook: *mut c_void, code: i32, wparam: usize, lparam: isize) -> isize;
    fn GetMessageW(msg: *mut Message, hwnd: *mut c_void, min: u32, max: u32) -> i32;
    fn GetKeyState(vk: i32) -> i16;
    fn GetAsyncKeyState(vk: i32) -> i16;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
}

const WH_KEYBOARD_LL: i32 = 13;
const WM_KEYDOWN: u32 = 0x100;
const WM_KEYUP: u32 = 0x101;
const WM_SYSKEYDOWN: u32 = 0x104;
const WM_SYSKEYUP: u32 = 0x105;
/// Set on events that software (including this app) injected.
const LLKHF_INJECTED: u32 = 0x10;
const VK_CAPITAL: u32 = 0x14;
const VK_ESCAPE: u32 = 0x1B;

/// Ctrl, Alt and Windows keys: (virtual key, name).
const COMBO_MODIFIERS: &[(u32, &str)] = &[
    (0xA2, "lctrl"), (0xA3, "rctrl"), (0xA4, "lalt"), (0xA5, "ralt"),
    (0x5B, "lwin"), (0x5C, "rwin"),
];

/// Portable name for a Windows virtual key; the same names as on macOS
/// wherever the key exists on both.
fn key_name(vk: u32) -> String {
    const NAMES: &[(u32, &str)] = &[
        (0x25, "left"), (0x27, "right"), (0x28, "down"), (0x26, "up"),
        (0xBB, "="), (0xBD, "-"), (0xDD, "]"), (0xDB, "["), (0xDE, "'"), (0xBA, ";"),
        (0xDC, "\\"), (0xBC, ","), (0xBF, "/"), (0xBE, "."), (0xC0, "`"),
        (0x0D, "return"), (0x09, "tab"), (0x20, "space"), (0x08, "backspace"),
        (0x1B, "escape"), (0x24, "home"), (0x23, "end"), (0x21, "pageup"),
        (0x22, "pagedown"), (0x2E, "forwarddelete"),
        (0xA0, "lshift"), (0xA1, "rshift"),
    ];
    if let Some((_, n)) = NAMES.iter().chain(COMBO_MODIFIERS).find(|(c, _)| *c == vk) {
        return n.to_string();
    }
    match vk {
        0x41..=0x5A => ((b'a' + (vk - 0x41) as u8) as char).to_string(),
        0x30..=0x39 => ((b'0' + (vk - 0x30) as u8) as char).to_string(),
        0x70..=0x7B => format!("f{}", vk - 0x70 + 1),
        _ => format!("key{vk}"),
    }
}

struct Ctx {
    cfg: Shared,
    tx: Mutex<Sender<Msg>>,
    status: Box<dyn Fn(Status) + Send + Sync>,
}

static CTX: OnceLock<Ctx> = OnceLock::new();
/// Caps Lock state, tracked from the key itself: the system's own answer is
/// not yet updated when the hook sees the key.
static CAPS: AtomicBool = AtomicBool::new(false);
static CAPS_DOWN: AtomicBool = AtomicBool::new(false);
/// Keys whose key-down we swallowed, so the matching key-up is swallowed too.
/// None = swallow the key-up silently (toggle key, key capture).
static SWALLOWED: Mutex<Option<HashMap<u32, Option<Role>>>> = Mutex::new(None);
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

/// Windows needs no permission for a keyboard hook.
pub fn has_permission() -> bool {
    true
}

fn send(ctx: &Ctx, msg: Msg) {
    let _ = ctx.tx.lock().unwrap().send(msg);
}

/// True if Ctrl, Alt or the Windows key is held and it is not one of our own
/// keying keys. Those combinations (Ctrl+Left and so on) are left alone.
fn foreign_modifiers(cfg: &Config) -> bool {
    COMBO_MODIFIERS.iter().any(|(vk, name)| {
        let ours = cfg.role_for(name).is_some() || cfg.is_toggle_key(name);
        !ours && unsafe { GetAsyncKeyState(*vk as i32) } < 0
    })
}

enum Action {
    Key(Role),
    Toggle,
}

fn decide(ctx: &Ctx, name: &str) -> Option<Action> {
    let cfg = ctx.cfg.read().unwrap();
    if foreign_modifiers(&cfg) {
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

/// Handle one key event. Returns true if the event should be swallowed.
fn handle(ctx: &Ctx, message: u32, vk: u32, injected: bool) -> bool {
    let down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
    let up = message == WM_KEYUP || message == WM_SYSKEYUP;
    if !down && !up {
        return false;
    }

    if vk == VK_CAPITAL {
        // every fresh press flips Caps Lock; a held key auto-repeats key-downs
        if up {
            CAPS_DOWN.store(false, Ordering::Relaxed);
        } else if !CAPS_DOWN.swap(true, Ordering::Relaxed) {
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

    // never react to the keystrokes this app types itself
    if injected {
        return false;
    }

    let mut guard = SWALLOWED.lock().unwrap();
    let swallowed = guard.get_or_insert_with(HashMap::new);

    if up {
        return match swallowed.remove(&vk) {
            Some(Some(role)) => {
                send(ctx, Msg::Up(role));
                true
            }
            Some(None) => true,
            None => false,
        };
    }

    // a key-down for a key we already hold is the keyboard auto-repeating
    if let Some(held) = swallowed.get(&vk) {
        // only backspace auto-repeats; the keyer does its own repeating
        if *held == Some(Role::Backspace) {
            send(ctx, Msg::Down(Role::Backspace));
        }
        return true;
    }

    if let Some(target) = CAPTURE.lock().unwrap().take() {
        let key = (vk != VK_ESCAPE).then(|| key_name(vk));
        swallowed.insert(vk, None); // swallow the matching key-up too
        drop(guard);
        (ctx.status)(Status::Captured(target, key));
        return true;
    }

    match decide(ctx, &key_name(vk)) {
        Some(Action::Key(role)) => {
            swallowed.insert(vk, Some(role));
            send(ctx, Msg::Down(role));
            true
        }
        Some(Action::Toggle) => {
            swallowed.insert(vk, None);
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

unsafe extern "system" fn on_key(code: i32, wparam: usize, lparam: isize) -> isize {
    if code >= 0 {
        if let Some(ctx) = CTX.get() {
            let info = unsafe { &*(lparam as *const KbdLlHookStruct) };
            if handle(ctx, wparam as u32, info.vk_code, info.flags & LLKHF_INJECTED != 0) {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

/// Start the hook on its own thread, which must keep pumping messages for
/// the hook to be called.
pub fn start(cfg: Shared, tx: Sender<Msg>, status: impl Fn(Status) + Send + Sync + 'static) {
    let _ = CTX.set(Ctx { cfg, tx: Mutex::new(tx), status: Box::new(status) });
    thread::spawn(|| unsafe {
        let ctx = CTX.get().unwrap();
        CAPS.store(GetKeyState(VK_CAPITAL as i32) & 1 != 0, Ordering::Relaxed);
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), GetModuleHandleW(ptr::null()), 0);
        if hook.is_null() {
            (ctx.status)(Status::NoPermission);
            return;
        }
        let active = is_active(&ctx.cfg.read().unwrap());
        (ctx.status)(Status::Active(active));
        let mut msg: Message = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {}
    });
}
