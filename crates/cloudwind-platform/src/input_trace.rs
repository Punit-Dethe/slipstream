//! Optional Windows input and layered-window submission timestamps.

use std::{
    fs::File,
    io::Write,
    sync::{Mutex, OnceLock},
};
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;

static TRACE: OnceLock<Option<Mutex<File>>> = OnceLock::new();

/// Reads QPC only when CLOUDWIND_SHELF_INPUT_TRACE names a writable output file.
pub fn timestamp() -> Option<i64> {
    TRACE
        .get_or_init(|| {
            let path = std::env::var_os("CLOUDWIND_SHELF_INPUT_TRACE")?;
            let mut file = File::create(path).ok()?;
            writeln!(file, "qpc,event,detail").ok()?;
            Some(Mutex::new(file))
        })
        .as_ref()?;
    let mut ticks = 0;
    (unsafe { QueryPerformanceCounter(&mut ticks) } != 0).then_some(ticks)
}

pub fn record(ticks: Option<i64>, event: &str, detail: usize) {
    if let (Some(ticks), Some(Some(file))) = (ticks, TRACE.get()) {
        if let Ok(mut file) = file.lock() {
            let _ = writeln!(file, "{ticks},{event},{detail}");
        }
    }
}

/// Records a boundary with a numeric detail such as the HWND or virtual key. Callers never log
/// clipboard contents or typed characters.
pub fn mark(event: &str, detail: usize) {
    record(timestamp(), event, detail);
}
