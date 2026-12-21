//! Optional timing trace for debugging the keyer. Set MORSEKEYS_TRACE to a
//! file path to enable; each line is milliseconds since start plus an event.

use std::fs::File;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static OUT: OnceLock<Option<(Instant, Mutex<File>)>> = OnceLock::new();

pub fn log(event: impl FnOnce() -> String) {
    let out = OUT.get_or_init(|| {
        let path = std::env::var("MORSEKEYS_TRACE").ok()?;
        Some((Instant::now(), Mutex::new(File::create(path).ok()?)))
    });
    if let Some((start, file)) = out {
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let _ = writeln!(file.lock().unwrap(), "{ms:9.1} {}", event());
    }
}
