//! Input from a K1EL WinKeyer (WKmini, WKUSB and so on). The keyer reads the
//! paddle or straight key itself and, with "paddle echo" switched on, reports
//! each finished character over its USB serial port. Those characters are
//! typed into the focused app just like ones keyed on the keyboard.
//!
//! Protocol: K1EL WK3 datasheet (1200 baud, 8 data bits, 2 stop bits).

use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};

use crate::config::{Config, Shared};
use crate::engine::Msg;
use crate::trace;

const ADMIN: u8 = 0x00;
const HOST_OPEN: u8 = 0x02;
const HOST_CLOSE: u8 = 0x03;
const SET_SPEED: u8 = 0x02;
const SET_PINCFG: u8 = 0x09;
const SET_MODE: u8 = 0x0E;
const MODE_PADDLE_ECHO: u8 = 0x40;
const MODE_BUG: u8 = 0x30;
/// Sidetone on, key and PTT outputs off: keying here must not key a
/// transmitter that happens to be plugged into the keyer.
const PINCFG_NO_KEYING: u8 = 0x02;

static STATUS: Mutex<String> = Mutex::new(String::new());
static STOP: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);

/// One line for the menu: what the connection is doing.
pub fn status() -> String {
    STATUS.lock().unwrap().clone()
}

/// Serial ports a keyer could be on.
pub fn ports() -> Vec<String> {
    let mut names: Vec<String> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.port_name)
        // macOS lists every port twice; the cu.* one is for outgoing connections
        .filter(|n| !n.starts_with("/dev/tty."))
        .filter(|n| !n.contains("Bluetooth") && !n.contains("debug-console"))
        .collect();
    names.sort();
    names
}

/// Mode register for the current settings: echo what is keyed, and treat the
/// input as a straight key when MorseKeys is in straight-key mode.
fn mode_byte(cfg: &Config) -> u8 {
    MODE_PADDLE_ECHO | if cfg.mode == "straight" { MODE_BUG } else { 0 }
}

fn speed_byte(cfg: &Config) -> u8 {
    cfg.wpm.clamp(5, 99) as u8
}

struct Link {
    name: String,
    port: Box<dyn SerialPort>,
    mode: u8,
    speed: u8,
}

fn connect(name: &str, cfg: &Config) -> Result<(Link, u8), String> {
    let mut port = serialport::new(name, 1200)
        .data_bits(DataBits::Eight)
        .stop_bits(StopBits::Two)
        .parity(Parity::None)
        .flow_control(FlowControl::None)
        .timeout(Duration::from_millis(100))
        .open()
        .map_err(|e| format!("cannot open port ({e})"))?;
    let io = |e: std::io::Error| format!("port error ({e})");

    // a previous program may have left the keyer in host mode
    thread::sleep(Duration::from_millis(300));
    port.write_all(&[ADMIN, HOST_CLOSE]).map_err(io)?;
    thread::sleep(Duration::from_millis(200));
    let _ = port.clear(serialport::ClearBuffer::Input);

    port.write_all(&[ADMIN, HOST_OPEN]).map_err(io)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut byte = [0u8; 1];
    let version = loop {
        match port.read(&mut byte) {
            Ok(1) => break byte[0],
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::TimedOut => {}
            Err(e) => return Err(io(e)),
        }
        if Instant::now() > deadline {
            return Err("no reply; is this port a WinKeyer?".into());
        }
    };

    let (mode, speed) = (mode_byte(cfg), speed_byte(cfg));
    port.write_all(&[SET_MODE, mode, SET_SPEED, speed, SET_PINCFG, PINCFG_NO_KEYING]).map_err(io)?;
    trace::log(|| format!("winkeyer open {name} version {version}"));
    Ok((Link { name: name.to_string(), port, mode, speed }, version))
}

fn close(link: &mut Link) {
    let _ = link.port.write_all(&[ADMIN, HOST_CLOSE]);
    let _ = link.port.flush();
    trace::log(|| "winkeyer closed".to_string());
}

/// Sleep in short steps so a shutdown request is noticed quickly.
fn pause(ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end && !STOP.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(50));
    }
}

/// Run the connection in the background. It follows the `winkeyer_port`
/// setting: opens the keyer when a port is chosen, reconnects if it is
/// unplugged, and closes it when the setting is cleared. `changed` is called
/// whenever `status()` has something new to say.
pub fn spawn(cfg: Shared, tx: Sender<Msg>, changed: impl Fn() + Send + 'static) {
    let set_status = move |text: String| {
        let mut status = STATUS.lock().unwrap();
        if *status != text {
            *status = text;
            drop(status);
            changed();
        }
    };
    thread::spawn(move || {
        let mut link: Option<Link> = None;
        let mut buf = [0u8; 32];
        loop {
            if STOP.load(Ordering::Relaxed) {
                if let Some(l) = link.as_mut() {
                    close(l);
                }
                STOPPED.store(true, Ordering::Relaxed);
                return;
            }
            let snapshot = cfg.read().unwrap().clone();
            let want = snapshot.winkeyer_port.as_str();

            if link.as_ref().is_some_and(|l| l.name != want) {
                close(link.as_mut().unwrap());
                link = None;
            }
            if want.is_empty() {
                set_status(String::new());
                pause(300);
                continue;
            }
            if link.is_none() {
                match connect(want, &snapshot) {
                    Ok((l, version)) => {
                        set_status(format!("Connected (firmware {version})"));
                        link = Some(l);
                    }
                    Err(e) => {
                        trace::log(|| format!("winkeyer: {e}"));
                        set_status(format!("Not connected: {e}"));
                        pause(2000);
                        continue;
                    }
                }
            }
            let l = link.as_mut().unwrap();

            // keep the keyer's speed and key type in step with the menu
            let (mode, speed) = (mode_byte(&snapshot), speed_byte(&snapshot));
            if (mode, speed) != (l.mode, l.speed)
                && l.port.write_all(&[SET_MODE, mode, SET_SPEED, speed]).is_ok()
            {
                l.mode = mode;
                l.speed = speed;
            }

            match l.port.read(&mut buf) {
                Ok(n) => {
                    for &b in &buf[..n] {
                        trace::log(|| format!("winkeyer byte {b:#04x}"));
                        // bytes with the top bit set are status and speed-pot reports
                        if b & 0x80 == 0 && (b == b' ' || b.is_ascii_graphic()) {
                            let _ = tx.send(Msg::Typed(b as char));
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::TimedOut => {}
                Err(e) => {
                    trace::log(|| format!("winkeyer read failed: {e}"));
                    link = None;
                    set_status("Not connected: keyer unplugged?".into());
                    pause(2000);
                }
            }
        }
    });
}

/// Hand the keyer back to standalone mode before the app quits.
pub fn shutdown() {
    STOP.store(true, Ordering::Relaxed);
    let end = Instant::now() + Duration::from_millis(800);
    while !STOPPED.load(Ordering::Relaxed) && Instant::now() < end {
        thread::sleep(Duration::from_millis(20));
    }
}
