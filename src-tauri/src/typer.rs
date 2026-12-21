//! Types text into the focused app.
//!
//! On macOS we post the key events ourselves with the modifier flags cleared,
//! so a Ctrl/Option/Command key that is physically held as a paddle cannot
//! turn the typed letter into a shortcut.

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    type Ref = *mut c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateKeyboardEvent(source: *const c_void, keycode: u16, down: bool) -> Ref;
        fn CGEventKeyboardSetUnicodeString(event: Ref, len: usize, chars: *const u16);
        fn CGEventSetFlags(event: Ref, flags: u64);
        fn CGEventPost(tap: u32, event: Ref);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(obj: *const c_void);
    }

    const SESSION_TAP: u32 = 1;
    const BACKSPACE: u16 = 51;

    fn post(keycode: u16, text: Option<&[u16]>) {
        unsafe {
            for down in [true, false] {
                let e = CGEventCreateKeyboardEvent(std::ptr::null(), keycode, down);
                if e.is_null() {
                    return;
                }
                if let Some(t) = text {
                    CGEventKeyboardSetUnicodeString(e, t.len(), t.as_ptr());
                }
                CGEventSetFlags(e, 0);
                CGEventPost(SESSION_TAP, e);
                CFRelease(e);
            }
        }
    }

    pub struct Typer;

    impl Typer {
        pub fn new() -> Typer {
            Typer
        }

        pub fn text(&mut self, s: &str) {
            // one event per character keeps well inside the per-event string limit
            for ch in s.chars() {
                let mut buf = [0u16; 2];
                post(0, Some(ch.encode_utf16(&mut buf)));
            }
        }

        pub fn backspace(&mut self) {
            post(BACKSPACE, None);
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    /// Types through the key hook's virtual keyboard; see tap_linux.rs.
    pub struct Typer;

    impl Typer {
        pub fn new() -> Typer {
            Typer
        }

        pub fn text(&mut self, s: &str) {
            crate::tap_linux::type_text(s);
        }

        pub fn backspace(&mut self) {
            crate::tap_linux::backspace();
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use enigo::{Direction, Enigo, Key, Keyboard, Settings};

    pub struct Typer(Option<Enigo>);

    impl Typer {
        pub fn new() -> Typer {
            Typer(None)
        }

        fn enigo(&mut self) -> Option<&mut Enigo> {
            if self.0.is_none() {
                self.0 = Enigo::new(&Settings::default()).ok();
            }
            self.0.as_mut()
        }

        pub fn text(&mut self, s: &str) {
            if let Some(e) = self.enigo() {
                let _ = e.text(s);
            }
        }

        pub fn backspace(&mut self) {
            if let Some(e) = self.enigo() {
                let _ = e.key(Key::Backspace, Direction::Click);
            }
        }
    }
}

pub use imp::Typer;
