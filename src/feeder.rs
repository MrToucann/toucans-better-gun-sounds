//! Background thread that owns the mixer and keeps about 24 ms of audio queued. The title thread
//! only posts commands, so it never waits on audio work.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pengvin_mod::audio::Audio;

use crate::acoustics::EnvironmentProfile;
use crate::assets::Pack;
use crate::config::BgsConfig;
use crate::dsp::{BulletEvent, DspEngine, ImpactEvent, Listener, ShotEvent};
use crate::ducking;

pub const CHUNK_FRAMES: usize = 256;
pub const TARGET_FRAMES: usize = 1_152;
pub const QUEUE_DEPTH: usize = 64;

pub enum AudioCmd {
    Shot {
        pack: Arc<Pack>,
        config: BgsConfig,
        shot: ShotEvent,
        listener: Listener,
        env: EnvironmentProfile,
    },
    Bullet {
        config: BgsConfig,
        bullet: BulletEvent,
        listener: Listener,
    },
    Impact {
        config: BgsConfig,
        impact: ImpactEvent,
        listener: Listener,
    },
    SetMaster {
        config: BgsConfig,
    },
    /// Drops pending audio, including what the stream already queued.
    Reset,
}

/// The rendered chunk and how much of it the stream has taken.
pub struct Residual {
    block: [f32; CHUNK_FRAMES * 2],
    at: usize,
}

impl Default for Residual {
    fn default() -> Self {
        Self {
            block: [0.0; CHUNK_FRAMES * 2],
            at: CHUNK_FRAMES * 2,
        }
    }
}

impl Residual {
    pub fn is_empty(&self) -> bool {
        self.at == self.block.len()
    }

    pub fn clear(&mut self) {
        self.at = self.block.len();
    }
}

/// Writes chunks until the target is queued or nothing is left to play. `write` returns the
/// samples it took; the rest is kept and sent first next time, and nothing new is rendered
/// until it is gone.
pub fn fill(
    engine: &mut DspEngine,
    residual: &mut Residual,
    queued: impl Fn() -> usize,
    mut write: impl FnMut(&[f32]) -> usize,
) {
    // Bounded, so a sink that never fills cannot spin.
    for _ in 0..TARGET_FRAMES.div_ceil(CHUNK_FRAMES) {
        if residual.is_empty() {
            if queued() >= TARGET_FRAMES || !engine.is_active() {
                break;
            }
            engine.render(&mut residual.block);
            residual.at = 0;
        }
        let pending = &residual.block[residual.at..];
        // Whole stereo frames only; the host rejects anything else.
        residual.at += write(pending).min(pending.len()) & !1;
        if !residual.is_empty() {
            break;
        }
    }
}

/// One audio thread iteration: apply pending commands, then top up the stream.
fn step(
    engine: &mut DspEngine,
    commands: &Receiver<AudioCmd>,
    voices: &AtomicUsize,
    residual: &mut Residual,
    queued: impl Fn() -> usize,
    write: impl FnMut(&[f32]) -> usize,
    mut flush: impl FnMut(),
) {
    // Bounded, so a busy sender cannot starve the stream.
    for command in commands.try_iter().take(QUEUE_DEPTH) {
        match command {
            AudioCmd::Shot {
                pack,
                config,
                shot,
                listener,
                env,
            } => {
                engine.trigger_shot(&pack, &config, &shot, &listener, &env);
            }
            AudioCmd::Bullet {
                config,
                bullet,
                listener,
            } => {
                engine.trigger_bullet(&config, &bullet, &listener);
            }
            AudioCmd::Impact {
                config,
                impact,
                listener,
            } => {
                engine.trigger_impact(&config, &impact, &listener);
            }
            AudioCmd::SetMaster { config } => engine.set_master(&config),
            AudioCmd::Reset => {
                engine.reset();
                residual.clear();
                // Flushed here so no older block can be written after it.
                flush();
            }
        }
    }
    fill(engine, residual, queued, write);
    voices.store(engine.voice_count(), Ordering::Release);
}

/// Restores unity gain however the audio thread ends.
struct Unduck(Option<&'static AtomicU32>);

impl Unduck {
    fn publish(&self, gain: f32) {
        if let Some(to) = self.0 {
            ducking::publish(to, gain);
        }
    }
}

impl Drop for Unduck {
    fn drop(&mut self) {
        self.publish(1.0);
    }
}

pub struct Feeder {
    stop: Arc<AtomicBool>,
    voices: Arc<AtomicUsize>,
    commands: SyncSender<AudioCmd>,
    thread: Option<JoinHandle<()>>,
    pub stream: u32,
}

impl Feeder {
    pub fn spawn(audio: Audio, stream: u32, engine: DspEngine) -> io::Result<Self> {
        Self::start_ducking(
            Some(&ducking::DUCK_GAIN_BITS),
            stream,
            engine,
            move || audio.stream_queued(stream),
            move |block| audio.stream_write(stream, block),
            move || {
                audio.stream_flush(stream);
            },
        )
    }

    /// `spawn` with the stream operations supplied by the caller.
    #[cfg(test)]
    pub(crate) fn start(
        stream: u32,
        engine: DspEngine,
        queued: impl Fn() -> usize + Send + 'static,
        write: impl FnMut(&[f32]) -> usize + Send + 'static,
        flush: impl FnMut() + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_ducking(None, stream, engine, queued, write, flush)
    }

    /// `start` that also publishes the mixer's ducking gain.
    pub(crate) fn start_ducking(
        duck: Option<&'static AtomicU32>,
        stream: u32,
        mut engine: DspEngine,
        queued: impl Fn() -> usize + Send + 'static,
        mut write: impl FnMut(&[f32]) -> usize + Send + 'static,
        mut flush: impl FnMut() + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let voices = Arc::new(AtomicUsize::new(engine.voice_count()));
        let (commands, inbox) = sync_channel(QUEUE_DEPTH);
        let (flag, count) = (Arc::clone(&stop), Arc::clone(&voices));
        let thread = thread::Builder::new()
            .name("bgs-audio".into())
            .spawn(move || {
                let mut residual = Residual::default();
                let duck = Unduck(duck);
                while !flag.load(Ordering::Acquire) {
                    step(
                        &mut engine,
                        &inbox,
                        &count,
                        &mut residual,
                        &queued,
                        &mut write,
                        &mut flush,
                    );
                    duck.publish(if engine.is_active() {
                        engine.duck_gain()
                    } else {
                        1.0
                    });
                    thread::sleep(Duration::from_millis(3));
                }
            })?;
        Ok(Self {
            stop,
            voices,
            commands,
            thread: Some(thread),
            stream,
        })
    }

    /// Never blocks; a command is dropped (false) when the queue is full.
    pub fn send(&self, command: AudioCmd) -> bool {
        self.commands.try_send(command).is_ok()
    }

    pub fn voice_count(&self) -> usize {
        self.voices.load(Ordering::Acquire)
    }

    /// Joins the thread; the caller then closes the stream.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.stop();
    }
}
