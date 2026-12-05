use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

const ACTIVE: Duration = Duration::from_millis(16);

fn summarize(label: &str, samples: &mut [f64]) {
    samples.sort_by(f64::total_cmp);
    let percentile = |p: f64| samples[(samples.len() as f64 * p).ceil() as usize - 1];
    println!(
        "{label}: min {:.2}, median {:.2}, p95 {:.2}, p99 {:.2}, max {:.2} ms",
        samples[0],
        percentile(0.50),
        percentile(0.95),
        percentile(0.99),
        samples[samples.len() - 1],
    );
}

fn main() {
    let deadline_wait = std::env::args().any(|arg| arg == "--deadline");
    let lock = Mutex::new(());
    let cv = Condvar::new();
    let wait = |duration| drop(cv.wait_timeout(lock.lock().unwrap(), duration).unwrap());
    // Uniformly sample transition phase relative to the preceding poll. No cursor APIs.
    for (label, period, dwell) in [
        (
            "hover entry from idle",
            Duration::from_millis(150),
            Duration::ZERO,
        ),
        ("hover entry near edge", ACTIVE, Duration::ZERO),
        ("hover open", ACTIVE, Duration::from_millis(220)),
        ("hover auto-close", ACTIVE, Duration::from_millis(400)),
    ] {
        let mut samples = Vec::with_capacity(32);
        let mut wakeups = 0;
        for i in 0..32 {
            let start = Instant::now();
            let transition = start + period.mul_f64((f64::from((i * 13) % 32) + 0.5) / 32.0);
            loop {
                let now = Instant::now();
                if now >= transition {
                    break;
                }
                wait(period);
                wakeups += 1;
            }
            let deadline = Instant::now() + dwell;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                wait(if deadline_wait {
                    ACTIVE.min(remaining)
                } else {
                    ACTIVE
                });
                wakeups += 1;
            }
            samples.push((Instant::now() - transition).as_secs_f64() * 1000.0);
        }
        summarize(label, &mut samples);
        println!("  {wakeups} polling wakes across {} runs", samples.len());
    }
}
