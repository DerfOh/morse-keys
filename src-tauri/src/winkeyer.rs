//! Input from a K1EL WinKeyer (WKmini, WKUSB and so on) used as a paddle
//! interface. The keyer is told to report raw paddle presses and to send
//! nothing itself, so its paddle behaves exactly like the dit and dah keys on
//! the keyboard: MorseKeys does the keying, sidetone and decoding.
//!
//! Protocol: K1EL WK3 datasheet (1200 baud, 8 data bits, 2 stop bits). The
//! paddle status byte is not described there; on a WKmini (firmware 31) it is
//! 0b110111xy, x = dit paddle down, y = dah paddle down.

use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};

use crate::config::{Config, Role, Shared};
use crate::engine::Msg;
use crate::trace;

const ADMIN: u8 = 0x00;
const HOST_OPEN: u8 = 0x02;
const HOST_CLOSE: u8 = 0x03;
const SET_WK3_MODE: u8 = 0x14;
const LOAD_X2MODE: u8 = 0x16;
/// Report paddle presses, and do not send anything for them ("paddle mute").
const X2_PADDLE_STATUS_MUTED: u8 = 0x82;
const SET_PINCFG: u8 = 0x09;
/// Key and PTT outputs off: keying here must not key a transmitter that
/// happens to be plugged into the keyer.
const PINCFG_NO_KEYING: u8 = 0x00;
const PADDLE_TAG: u8 = 0xDC;
const PADDLE_DIT: u8 = 0x02;
const PADDLE_DAH: u8 = 0x01;
/// The keyer reports every press as press, release, press within about
/// 20 ms. A release only counts once it has lasted this long.
const RELEASE_SETTLE: Duration = Duration::from_millis(25);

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

/// Which keyer input a paddle contact drives. A straight key plugged into
/// the keyer closes one of the two contacts, so either one keys it.
fn role_for(cfg: &Config, dit: bool) -> Role {
    if cfg.mode == "straight" {
        Role::Straight
    } else if dit != cfg.winkeyer_reverse {
        Role::Dit
    } else {
        Role::Dah
    }
}

struct Link {
    name: String,
    port: Box<dyn SerialPort>,
    /// What each contact is currently keying: [dit, dah].
    down: [Option<Role>; 2],
    /// A reported release that has not lasted long enough to count yet.
    releasing: [Option<Instant>; 2],
}

fn connect(name: &str) -> Result<(Link, u8), String> {
    let mut port = serialport::new(name, 1200)
        .data_bits(DataBits::Eight)
        .stop_bits(StopBits::Two)
        .parity(Parity::None)
        .flow_control(FlowControl::None)
        .timeout(Duration::from_millis(10))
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

    port.write_all(&[ADMIN, SET_WK3_MODE, ADMIN, LOAD_X2MODE, X2_PADDLE_STATUS_MUTED,
                     SET_PINCFG, PINCFG_NO_KEYING]).map_err(io)?;
    trace::log(|| format!("winkeyer open {name} version {version}"));
    Ok((Link { name: name.to_string(), port, down: [None, None], releasing: [None, None] }, version))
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
                match connect(want) {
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

            let mut lost = false;
            match l.port.read(&mut buf) {
                Ok(n) => {
                    for &b in &buf[..n] {
                        trace::log(|| format!("winkeyer byte {b:#04x}"));
                        if b & 0xFC != PADDLE_TAG {
                            continue; // ordinary status reports
                        }
                        for (i, bit) in [PADDLE_DIT, PADDLE_DAH].into_iter().enumerate() {
                            if b & bit == 0 {
                                if l.down[i].is_some() && l.releasing[i].is_none() {
                                    l.releasing[i] = Some(Instant::now() + RELEASE_SETTLE);
                                }
                                continue;
                            }
                            l.releasing[i] = None;
                            if l.down[i].is_none() {
                                let role = role_for(&snapshot, i == 0);
                                l.down[i] = Some(role);
                                let _ = tx.send(Msg::Down(role));
                            }
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::TimedOut => {}
                Err(e) => {
                    trace::log(|| format!("winkeyer read failed: {e}"));
                    lost = true;
                }
            }
            for i in 0..2 {
                if l.releasing[i].is_some_and(|at| Instant::now() >= at) || (lost && l.down[i].is_some()) {
                    l.releasing[i] = None;
                    if let Some(role) = l.down[i].take() {
                        let _ = tx.send(Msg::Up(role));
                    }
                }
            }
            if lost {
                link = None;
                set_status("Not connected: keyer unplugged?".into());
                pause(2000);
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
