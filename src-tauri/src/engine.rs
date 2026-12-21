//! The keyer: turns key presses into Morse elements, elements into letters,
//! and types the result. Runs on its own thread; all timing lives here.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};


use crate::config::{Role, Shared};
use crate::decoder::{self, Decoded};
use crate::tone::Tone;
use crate::trace;
use crate::typer::Typer;

pub enum Msg {
    Down(Role),
    Up(Role),
    /// Drop whatever is being keyed (Caps Lock went off, settings changed).
    Reset,
}

/// `display(elements, result)` is called whenever the letter being keyed
/// changes; `result` is set when a letter has just been decoded.
pub fn spawn(
    cfg: Shared,
    tone: Tone,
    display: impl Fn(&str, Option<&str>) + Send + 'static,
) -> Sender<Msg> {
    let (tx, rx) = mpsc::channel::<Msg>();
    thread::spawn(move || {
        let mut e = Engine::new(cfg, tone, Box::new(display));
        loop {
            let msg = match e.next_deadline() {
                Some(t) => match rx.recv_timeout(t.saturating_duration_since(Instant::now())) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => return,
                },
            };
            if let Some(m) = msg {
                e.handle(m);
            }
            e.tick();
        }
    });
    tx
}

struct Engine {
    cfg: Shared,
    tone: Tone,
    typer: Typer,
    display: Box<dyn Fn(&str, Option<&str>) + Send>,
    /// Elements keyed so far for the current letter.
    buffer: String,
    /// When each paddle went down: [dit, dah].
    held: [Option<Instant>; 2],
    /// How many elements the letter had when the first paddle went down, so
    /// a squeeze can take back what that paddle keyed.
    squeeze_base: usize,
    /// When both paddles will have been down long enough to mean a space.
    squeeze_at: Option<Instant>,
    /// Both paddles were down at some point during the current element
    /// (what iambic mode B remembers).
    squeezed: bool,
    playing: bool,
    queued: Option<char>,
    last: char,
    /// Set when the current element was started by hold-repeat rather than a press.
    auto_at: Option<Instant>,
    straight_at: Option<Instant>,
    // Deadlines
    tone_off: Option<Instant>,
    done: Option<Instant>,
    hold: [Option<Instant>; 2],
    letter: Option<Instant>,
    word: Option<Instant>,
}

const ELEMENTS: [char; 2] = ['.', '-'];
/// Eight dits (the error signal) is the longest pattern there is.
const MAX_ELEMENTS: usize = 8;
/// Two paddles pressed within this long of each other were meant as one
/// squeeze, so what the first one keyed is taken back if a space results.
const SQUEEZE_WINDOW: Duration = Duration::from_millis(120);

fn due(t: &mut Option<Instant>, now: Instant) -> bool {
    if t.is_some_and(|t| t <= now) {
        *t = None;
        true
    } else {
        false
    }
}

impl Engine {
    fn new(cfg: Shared, tone: Tone, display: Box<dyn Fn(&str, Option<&str>) + Send>) -> Engine {
        Engine {
            cfg,
            tone,
            typer: Typer::new(),
            display,
            buffer: String::new(),
            held: [None, None],
            squeeze_base: 0,
            squeeze_at: None,
            squeezed: false,
            playing: false,
            queued: None,
            last: '.',
            auto_at: None,
            straight_at: None,
            tone_off: None,
            done: None,
            hold: [None, None],
            letter: None,
            word: None,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        [self.tone_off, self.done, self.hold[0], self.hold[1], self.letter, self.word, self.squeeze_at]
            .into_iter()
            .flatten()
            .min()
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if due(&mut self.squeeze_at, now) && self.held[0].is_some() && self.held[1].is_some() {
            self.squeeze_space();
        }
        if due(&mut self.tone_off, now) {
            self.tone.off();
        }
        if due(&mut self.done, now) {
            self.element_done();
        }
        for i in 0..2 {
            if due(&mut self.hold[i], now) && self.held[i].is_some() && !self.playing {
                self.start_element(ELEMENTS[i], true);
            }
        }
        if due(&mut self.letter, now) {
            self.commit();
        }
        if due(&mut self.word, now) {
            self.type_text(" ");
        }
    }

    fn handle(&mut self, msg: Msg) {
        let now = Instant::now();
        match msg {
            Msg::Reset => self.reset(),
            Msg::Down(Role::Backspace) => {
                self.letter = None;
                self.word = None;
                if !self.buffer.is_empty() || self.playing {
                    // discard the letter being keyed
                    self.buffer.clear();
                    self.playing = false;
                    self.queued = None;
                    self.done = None;
                    self.tone_off = None;
                    self.tone.off();
                    self.show();
                } else {
                    self.backspace();
                }
            }
            Msg::Down(Role::Space) => {
                if self.playing {
                    return;
                }
                // finish the current letter right now, then a space
                self.letter = None;
                self.commit();
                self.word = None;
                self.type_text(" ");
            }
            Msg::Down(Role::Straight) => {
                self.letter = None;
                self.word = None;
                self.straight_at = Some(now);
                self.tone.on();
            }
            Msg::Down(role) => {
                let i = if role == Role::Dit { 0 } else { 1 };
                trace::log(|| format!("down {} (playing={})", ELEMENTS[i], self.playing));
                let other = self.held[1 - i];
                match other {
                    None => self.squeeze_base = self.buffer.len(),
                    Some(first) => {
                        let (space, wait) = {
                            let c = self.cfg.read().unwrap();
                            (c.squeeze == "space", Duration::from_millis(c.squeeze_ms))
                        };
                        if space {
                            // keying carries on as normal; it only becomes a
                            // space if both paddles are still down after `wait`
                            self.squeeze_at = Some(now + wait);
                            if now.duration_since(first) > SQUEEZE_WINDOW {
                                self.squeeze_base = self.buffer.len();
                            }
                        }
                    }
                }
                self.held[i] = Some(now);
                if self.playing {
                    self.squeezed |= other.is_some();
                    self.queued = Some(ELEMENTS[i]);
                } else {
                    self.start_element(ELEMENTS[i], false);
                }
                let (repeat, delay) = {
                    let c = self.cfg.read().unwrap();
                    (c.hold_repeat, c.hold_delay_ms)
                };
                if repeat {
                    self.hold[i] = Some(now + Duration::from_millis(delay + 5));
                }
            }
            Msg::Up(Role::Straight) => {
                if let Some(t) = self.straight_at.take() {
                    self.tone.off();
                    let (dit_ms, gap) = {
                        let c = self.cfg.read().unwrap();
                        (c.unit().as_secs_f64() * 1000.0, c.units(c.letter_gap))
                    };
                    let press_ms = t.elapsed().as_secs_f64() * 1000.0;
                    self.buffer.push(decoder::classify(press_ms, dit_ms));
                    self.show();
                    self.letter = Some(Instant::now() + gap);
                }
            }
            Msg::Up(Role::Dit) => {
                trace::log(|| format!("up   . (playing={})", self.playing));
                self.held[0] = None;
                self.hold[0] = None;
                self.squeeze_at = None;
                self.release_grace('.');
            }
            Msg::Up(Role::Dah) => {
                trace::log(|| format!("up   - (playing={})", self.playing));
                self.held[1] = None;
                self.hold[1] = None;
                self.squeeze_at = None;
                self.release_grace('-');
            }
            Msg::Up(_) => {}
        }
    }

    /// Both paddles pressed together: take back what the first paddle keyed,
    /// finish the letter before it, and type a space (like the space key).
    /// Nothing more is keyed until a paddle is pressed again.
    fn squeeze_space(&mut self) {
        trace::log(|| format!("squeeze: space (buffer {} -> {})", self.buffer.len(), self.squeeze_base));
        self.buffer.truncate(self.squeeze_base);
        self.squeeze_at = None;
        self.held = [None, None];
        self.hold = [None, None];
        self.playing = false;
        self.squeezed = false;
        self.auto_at = None;
        self.queued = None;
        self.done = None;
        self.tone_off = None;
        self.tone.off();
        self.letter = None;
        self.show();
        self.commit();
        self.word = None;
        self.type_text(" ");
    }

    fn reset(&mut self) {
        self.buffer.clear();
        self.held = [None, None];
        self.hold = [None, None];
        self.playing = false;
        self.squeezed = false;
        self.squeeze_at = None;
        self.auto_at = None;
        self.queued = None;
        self.straight_at = None;
        self.tone_off = None;
        self.done = None;
        self.letter = None;
        self.word = None;
        self.tone.off();
        self.show();
    }

    fn start_element(&mut self, el: char, auto: bool) {
        let unit = self.cfg.read().unwrap().unit();
        let len = if el == '.' { unit } else { unit * 3 };
        let now = Instant::now();
        self.playing = true;
        self.squeezed = self.held[0].is_some() && self.held[1].is_some();
        self.auto_at = auto.then_some(now);
        self.last = el;
        self.letter = None;
        self.word = None;
        self.buffer.push(el);
        trace::log(|| format!("start {el}  tone {} ms, buffer {}", len.as_millis(), self.buffer));
        self.show();
        self.tone.on();
        self.tone_off = Some(now + len);
        self.done = Some(now + len + unit);
    }

    /// Releasing a paddle ends a hold-repeated element straight away, so the
    /// tone only sounds while the key is down. If less than half of it had
    /// sounded it is dropped; otherwise it counts. The element started by the
    /// key press itself always plays out in full, so a quick tap still gives
    /// a proper dit or dah.
    fn release_grace(&mut self, el: char) {
        if !self.playing || self.last != el {
            return;
        }
        let Some(started) = self.auto_at else { return };
        let unit = self.cfg.read().unwrap().unit();
        let len = if el == '.' { unit } else { unit * 3 };
        let elapsed = started.elapsed();
        if elapsed >= len {
            return; // tone already over; we are in the gap after it
        }
        if elapsed < len / 2 {
            trace::log(|| format!("release: dropped auto {el} after {} ms", elapsed.as_millis()));
            self.buffer.pop();
            self.show();
        } else {
            trace::log(|| format!("release: cut auto {el} at {} ms, kept", elapsed.as_millis()));
        }
        self.tone.off();
        self.tone_off = None;
        self.auto_at = None;
        // normal inter-element gap from now, then element_done decides what follows
        self.done = Some(Instant::now() + unit);
    }

    /// A paddle counts as held (and so repeats) only once it has been down
    /// for the hold delay; a normal tap always gives exactly one element.
    fn holding(&self, i: usize, delay: Duration) -> bool {
        self.held[i].is_some_and(|t| t.elapsed() >= delay)
    }

    fn element_done(&mut self) {
        self.playing = false;
        let (repeat, delay, gap, mode_b) = {
            let c = self.cfg.read().unwrap();
            (c.hold_repeat, Duration::from_millis(c.hold_delay_ms), c.units(c.letter_gap - 1.0),
             c.squeeze == "iambic_b")
        };
        let mut next = self.queued.take();
        let auto = next.is_none();
        // No character is longer than eight elements. If a hold has run that
        // far the key is stuck or its release was lost: stop repeating.
        if next.is_none() && self.buffer.len() >= MAX_ELEMENTS {
            trace::log(|| "hold ran past the longest character; releasing paddles".to_string());
            self.held = [None, None];
            self.hold = [None, None];
        }
        if next.is_none() && repeat {
            next = match (self.holding(0, delay), self.holding(1, delay)) {
                (true, true) => Some(if self.last == '.' { '-' } else { '.' }),
                (true, false) => Some('.'),
                (false, true) => Some('-'),
                (false, false) => None,
            };
        }
        // Iambic B: a squeeze let go during an element still gets its partner.
        if next.is_none() && mode_b && self.squeezed && self.buffer.len() < MAX_ELEMENTS {
            next = Some(if self.last == '.' { '-' } else { '.' });
        }
        trace::log(|| format!("done  queued={:?} held={:?} -> next {:?}",
            self.queued, self.held.map(|h| h.map(|t| t.elapsed().as_millis())), next));
        match next {
            Some(el) => self.start_element(el, auto),
            // one unit of silence has already passed since the tone ended
            None => self.letter = Some(Instant::now() + gap),
        }
    }

    fn commit(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let pattern = std::mem::take(&mut self.buffer);
        trace::log(|| format!("commit {pattern}"));
        let decoded = decoder::decode(&pattern);
        let shown = match &decoded {
            Decoded::Char(c) => *c,
            Decoded::Backspace => "⌫",
            Decoded::Unknown => "?",
        };
        (self.display)(&pattern, Some(shown));
        match decoded {
            Decoded::Backspace => self.backspace(),
            Decoded::Char(c) => {
                let (upper, word_gap, wait) = {
                    let cfg = self.cfg.read().unwrap();
                    (cfg.upper, cfg.word_gap, cfg.units(cfg.word_gap - cfg.letter_gap))
                };
                if upper {
                    self.type_text(&c.to_uppercase());
                } else {
                    self.type_text(c);
                }
                if word_gap > 0.0 {
                    self.word = Some(Instant::now() + wait);
                }
            }
            Decoded::Unknown => {}
        }
    }

    fn show(&self) {
        (self.display)(&self.buffer, None);
    }

    fn type_text(&mut self, s: &str) {
        self.typer.text(s);
    }

    fn backspace(&mut self) {
        self.typer.backspace();
    }
}
