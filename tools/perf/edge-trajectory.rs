//! Far-from-edge hover detection on synthetic pointer trajectories (Session F).
//!
//! Replays minimum-jerk pointer movements in real time against copies of the hover watcher's
//! polling policy. Waits are real `Condvar::wait_timeout` calls, so the host's timer granularity
//! is included. No cursor or window APIs are used.
//!
//! ```text
//! rustc --edition 2021 -O tools/perf/edge-trajectory.rs -o target/edge-trajectory.exe
//! target/edge-trajectory.exe [trials-per-row]
//! ```
//!
//! Screen 1920×1080 at 100 %. Activation band: 300×3 px at the top centre. Approach band: the top
//! 120 px. Policies:
//! - `current`: production `choose_poll_interval` (16 ms in the approach band, 80 ms for 2 s after
//!   the last movement, 150 ms otherwise).
//! - `predict`: `current`, but while moving toward the edge outside the approach band, the next
//!   wait ends when the pointer would reach the approach band at its last sampled speed
//!   (never shorter than 16 ms, never longer than the `current` interval).
//! - `wake`: `predict`, plus an immediate wake at the first movement after the pointer has been
//!   still (what arming raw input only while still would give).

use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

const W: f64 = 1920.0;
const H: f64 = 1080.0;
const BAND_HALF: f64 = 150.0;
const BAND_DEPTH: f64 = 3.0;
const APPROACH: f64 = 120.0;
const ACTIVE: f64 = 16.0;
const MOVING: f64 = 80.0;
const IDLE: f64 = 150.0;

#[derive(Clone, Copy, PartialEq)]
enum Policy {
    Current,
    Predict,
    Wake,
}

/// Deterministic xorshift so every policy sees the same trajectories.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next()
    }
}

#[derive(Clone, Copy)]
struct Move {
    from: (f64, f64),
    to: (f64, f64),
    /// Seconds.
    duration: f64,
    /// Motion start after the watcher's last (idle) sample, seconds.
    phase: f64,
}

impl Move {
    /// Minimum-jerk position at `t` seconds after the motion starts, clamped to the screen.
    fn at(&self, t: f64) -> (f64, f64) {
        let s = (t / self.duration).clamp(0.0, 1.0);
        let k = 10.0 * s.powi(3) - 15.0 * s.powi(4) + 6.0 * s.powi(5);
        let x = self.from.0 + (self.to.0 - self.from.0) * k;
        let y = self.from.1 + (self.to.1 - self.from.1) * k;
        (x.clamp(0.0, W - 1.0), y.clamp(0.0, H - 1.0))
    }
    fn in_band(p: (f64, f64)) -> bool {
        p.1 < BAND_DEPTH && (p.0 - W / 2.0).abs() < BAND_HALF
    }
    /// True first time in the activation band (1 ms resolution... 0.1 ms here).
    fn entry(&self) -> Option<f64> {
        let mut t = 0.0;
        while t <= self.duration {
            if Self::in_band(self.at(t)) {
                return Some(t);
            }
            t += 0.0001;
        }
        None
    }
}

struct Outcome {
    delay_ms: Option<f64>,
    wakes_in_motion: u32,
}

fn run(policy: Policy, m: &Move, lock: &Mutex<()>, cv: &Condvar) -> Outcome {
    let wait = |ms: f64| {
        drop(
            cv.wait_timeout(lock.lock().unwrap(), Duration::from_secs_f64(ms.max(0.0) / 1000.0))
                .unwrap(),
        )
    };
    let entry = m.entry();
    // The watcher has been idle for a while: its last sample was at `start`, 150 ms waits.
    let start = Instant::now();
    let motion_start = m.phase;
    let end = motion_start + m.duration;
    let pos = |t: f64| if t < motion_start { m.from } else { m.at(t - motion_start) };
    let mut last = (m.from, 0.0f64);
    let mut last_move = -10.0f64;
    let mut wakes = 0;
    let mut sleep = IDLE;
    let mut still = true;
    loop {
        // Sleep, with an optional early wake at the first movement after stillness.
        let now = start.elapsed().as_secs_f64();
        if policy == Policy::Wake && still && now < motion_start && now + sleep / 1000.0 > motion_start {
            wait((motion_start - now) * 1000.0 + 0.5);
        } else {
            wait(sleep);
        }
        let now = start.elapsed().as_secs_f64();
        if now >= motion_start && now <= end {
            wakes += 1;
        }
        let p = pos(now);
        if p != last.0 {
            last_move = now;
        }
        if let Some(e) = entry {
            if Move::in_band(p) {
                return Outcome {
                    delay_ms: Some((now - motion_start - e) * 1000.0),
                    wakes_in_motion: wakes,
                };
            }
        } else if now > end + 0.05 {
            return Outcome { delay_ms: None, wakes_in_motion: wakes };
        }
        if now > end + 1.0 {
            return Outcome { delay_ms: None, wakes_in_motion: wakes };
        }
        let in_approach = p.1 < APPROACH;
        let moving = now - last_move < 2.0;
        still = !moving;
        sleep = if in_approach {
            ACTIVE
        } else if moving {
            MOVING
        } else {
            IDLE
        };
        if policy != Policy::Current && !in_approach && moving {
            let dt = now - last.1;
            let vy = (last.0 .1 - p.1) / dt.max(1e-4); // px/s toward the top edge
            if vy > 0.0 {
                let eta_ms = (p.1 - APPROACH) / vy * 1000.0;
                sleep = eta_ms.clamp(ACTIVE, sleep);
            }
        }
        last = (p, now);
    }
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v[((v.len() as f64 * p).ceil() as usize).clamp(1, v.len()) - 1]
}

fn main() {
    let trials: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(60);
    let lock = Mutex::new(());
    let cv = Condvar::new();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    // Speed classes: movement time scales with distance; a flick to an edge overshoots it.
    let classes: [(&str, f64); 3] = [("fast", 1.0), ("normal", 1.6), ("slow", 2.6)];
    println!("| Movement | Policy | Delay p50 | p95 | max | Wakes during motion /s |");
    println!("| --- | --- | ---: | ---: | ---: | ---: |");
    for (class, k) in classes {
        let moves: Vec<Move> = (0..trials)
            .map(|_| {
                let from = (rng.range(0.0, W), rng.range(300.0, H));
                let to = (W / 2.0 + rng.range(-120.0, 120.0), -rng.range(20.0, 80.0));
                let d = ((to.0 - from.0).powi(2) + (to.1 - from.1).powi(2)).sqrt();
                Move { from, to, duration: k * (0.12 + 0.22 * d / 1000.0), phase: rng.range(0.0, 0.15) }
            })
            .collect();
        for policy in [Policy::Current, Policy::Predict, Policy::Wake] {
            let mut delays = Vec::new();
            let mut wakes = 0u32;
            let mut motion = 0.0;
            for m in &moves {
                let o = run(policy, m, &lock, &cv);
                delays.extend(o.delay_ms);
                wakes += o.wakes_in_motion;
                motion += m.entry().unwrap_or(m.duration);
            }
            let name = ["current", "predict", "wake"][policy as usize];
            println!(
                "| to edge, {class} | {name} | {:.1} | {:.1} | {:.1} | {:.1} |",
                pct(&mut delays, 0.5),
                pct(&mut delays, 0.95),
                pct(&mut delays, 1.0),
                f64::from(wakes) / motion
            );
        }
        // Elsewhere: never enters the approach band.
        let moves: Vec<Move> = (0..trials)
            .map(|_| {
                let from = (rng.range(0.0, W), rng.range(200.0, H));
                let to = (rng.range(0.0, W), rng.range(130.0, H));
                let d = ((to.0 - from.0).powi(2) + (to.1 - from.1).powi(2)).sqrt();
                Move { from, to, duration: k * (0.12 + 0.22 * d / 1000.0) + 0.15, phase: rng.range(0.0, 0.15) }
            })
            .collect();
        for policy in [Policy::Current, Policy::Predict, Policy::Wake] {
            let mut wakes = 0u32;
            let mut motion = 0.0;
            for m in &moves {
                wakes += run(policy, m, &lock, &cv).wakes_in_motion;
                motion += m.duration;
            }
            let name = ["current", "predict", "wake"][policy as usize];
            println!("| elsewhere, {class} | {name} | – | – | – | {:.1} |", f64::from(wakes) / motion);
        }
    }
}
