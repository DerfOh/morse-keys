//! Sidetone. A sine oscillator runs in the audio callback and is gated by an
//! atomic flag, so key-down to sound is one small audio buffer (a few ms).
//! A short ramp on the gate avoids clicks. The stream pauses when idle.

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, Stream, StreamConfig};

use crate::config::Config;

struct Gate {
    on: AtomicBool,
    enabled: AtomicBool,
    hz: AtomicU32,
    /// f32 bits, 0.0 - 1.0
    volume: AtomicU32,
    paused: AtomicBool,
}

#[derive(Clone)]
pub struct Tone {
    gate: Arc<Gate>,
    wake: Sender<()>,
}

fn build(gate: Arc<Gate>, frames: Option<u32>) -> Option<Stream> {
    let device = cpal::default_host().default_output_device()?;
    let supported = device.default_output_config().ok()?;
    if supported.sample_format() != SampleFormat::F32 {
        eprintln!("morse-keys: unsupported audio format {:?}", supported.sample_format());
        return None;
    }
    let mut config: StreamConfig = supported.into();
    if let Some(n) = frames {
        config.buffer_size = BufferSize::Fixed(n);
    }
    let channels = config.channels as usize;
    let rate = config.sample_rate.0 as f32;
    let ramp = 1.0 - (-1.0 / (0.003 * rate)).exp(); // ~3 ms attack/release
    let (mut phase, mut gain) = (0.0_f32, 0.0_f32);

    let stream = device
        .build_output_stream(
            &config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let target = if gate.on.load(Relaxed) && gate.enabled.load(Relaxed) {
                    f32::from_bits(gate.volume.load(Relaxed))
                } else {
                    0.0
                };
                let step = gate.hz.load(Relaxed) as f32 / rate;
                for frame in data.chunks_mut(channels) {
                    gain += (target - gain) * ramp;
                    phase = (phase + step).fract();
                    let s = (phase * TAU).sin() * gain;
                    for ch in frame {
                        *ch = s;
                    }
                }
            },
            |e| eprintln!("morse-keys: audio error: {e}"),
            None,
        )
        .ok()?;
    stream.play().ok()?;
    Some(stream)
}

impl Tone {
    pub fn spawn() -> Tone {
        let gate = Arc::new(Gate {
            on: AtomicBool::new(false),
            enabled: AtomicBool::new(true),
            hz: AtomicU32::new(600),
            volume: AtomicU32::new(0.25_f32.to_bits()),
            paused: AtomicBool::new(false),
        });
        let (wake, rx) = mpsc::channel::<()>();
        let g = gate.clone();
        thread::spawn(move || {
            // small fixed buffer first; fall back to the device default
            let stream = build(g.clone(), Some(256)).or_else(|| build(g.clone(), None));
            let Some(stream) = stream else {
                eprintln!("morse-keys: no audio output; sidetone disabled");
                for _ in rx {}
                return;
            };
            loop {
                match rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(()) => {
                        if g.paused.swap(false, Relaxed) {
                            let _ = stream.play();
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if !g.on.load(Relaxed) && !g.paused.swap(true, Relaxed) {
                            let _ = stream.pause();
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Tone { gate, wake }
    }

    pub fn configure(&self, cfg: &Config) {
        self.gate.enabled.store(cfg.sidetone, Relaxed);
        self.gate.hz.store(cfg.tone_hz, Relaxed);
        let v = cfg.volume.min(100) as f32 / 100.0 * 0.5;
        self.gate.volume.store(v.to_bits(), Relaxed);
    }

    pub fn on(&self) {
        self.gate.on.store(true, Relaxed);
        // always nudge the audio thread: restarts a paused stream and resets its idle timer
        let _ = self.wake.send(());
    }

    pub fn off(&self) {
        self.gate.on.store(false, Relaxed);
    }
}
