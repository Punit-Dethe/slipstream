//! Video playback bench (docs/perf/VIDEO_PLAYBACK.md): the out-of-process helper (A) against the
//! same Media Engine running in this process (B).
//!
//! ```powershell
//! cargo build --release -p cloudwind-platform --example video_bench
//! target\release\examples\video_bench.exe helper $env:TEMP\slipstream-video\rec-1080p60-h264.mp4
//! target\release\examples\video_bench.exe inproc $env:TEMP\slipstream-video\rec-1080p60-h264.mp4
//! ```
//!
//! Per run: memory, threads and loaded modules of this process (and of the helper) before
//! opening, pre-rolled (first frame ready, paused), while playing, and 2 s after stopping (with
//! the agent's hide-time trim: `HeapCompact` on every heap and a working-set trim); open → first
//! frame, play → first moving frame, CPU while playing, and frame pacing as seen by a reader that
//! wakes on the compositor clock and copies each new frame (what the shelf does).
//! Options: `--box WxH` (default 1100x620, a 1.5× panel), `--secs N` (default 8).

#[cfg(not(windows))]
fn main() {
    eprintln!("video_bench is Windows-only");
}

#[cfg(windows)]
fn main() {
    cloudwind_platform::video::run_video_helper_if_requested();
    imp::main();
}

#[cfg(windows)]
mod imp {
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };

    use cloudwind_platform::video::{open_video, VideoPlayer, VideoState};
    use windows::Win32::{
        Foundation::{CloseHandle, FILETIME, HANDLE, HMODULE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
                PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
            },
            Memory::{GetProcessHeaps, HeapCompact, SetProcessWorkingSetSizeEx, HEAP_FLAGS, SETPROCESSWORKINGSETSIZEEX_FLAGS},
            ProcessStatus::{EnumProcessModules, GetModuleBaseNameW, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2},
            Threading::{GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ},
        },
    };

    #[derive(Clone, Copy, Default)]
    struct Sample {
        private: f64,
        private_ws: f64,
        ws: f64,
        threads: u32,
        modules: u32,
        cpu_ms: f64,
    }

    const MIB: f64 = 1024.0 * 1024.0;

    fn sample(process: HANDLE, pid: u32) -> Sample {
        unsafe {
            let mut c = PROCESS_MEMORY_COUNTERS_EX2 {
                cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
                ..Default::default()
            };
            let _ = GetProcessMemoryInfo(process, (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX2).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb);
            let mut mods = [HMODULE::default(); 1024];
            let mut needed = 0u32;
            let _ = EnumProcessModules(process, mods.as_mut_ptr(), std::mem::size_of_val(&mods) as u32, &mut needed);
            let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            let _ = GetProcessTimes(process, &mut a, &mut b, &mut k, &mut u);
            let ft = |f: FILETIME| ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) as f64 / 10_000.0;
            Sample {
                private: c.PrivateUsage as f64 / MIB,
                private_ws: c.PrivateWorkingSetSize as f64 / MIB,
                ws: c.WorkingSetSize as f64 / MIB,
                threads: threads(pid),
                modules: needed / std::mem::size_of::<HMODULE>() as u32,
                cpu_ms: ft(k) + ft(u),
            }
        }
    }

    fn module_names(process: HANDLE) -> Vec<String> {
        unsafe {
            let mut mods = [HMODULE::default(); 1024];
            let mut needed = 0u32;
            let _ = EnumProcessModules(process, mods.as_mut_ptr(), std::mem::size_of_val(&mods) as u32, &mut needed);
            let n = (needed as usize / std::mem::size_of::<HMODULE>()).min(mods.len());
            mods[..n]
                .iter()
                .map(|m| {
                    let mut buf = [0u16; 260];
                    let len = GetModuleBaseNameW(process, Some(*m), &mut buf) as usize;
                    String::from_utf16_lossy(&buf[..len]).to_lowercase()
                })
                .collect()
        }
    }

    fn threads(pid: u32) -> u32 {
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return 0 };
            let mut e = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut n = 0;
            let mut ok = Thread32First(snap, &mut e).is_ok();
            while ok {
                if e.th32OwnerProcessID == pid {
                    n += 1;
                }
                ok = Thread32Next(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
            n
        }
    }

    fn child_pid() -> Option<u32> {
        unsafe {
            let me = std::process::id();
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut e).is_ok();
            let mut found = None;
            while ok {
                if e.th32ParentProcessID == me {
                    if std::env::var_os("VIDEO_BENCH_DEBUG").is_some() {
                        let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                        eprintln!("child {} {}", e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n]));
                    }
                    found = Some(e.th32ProcessID);
                }
                ok = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
            found
        }
    }

    fn trim() {
        unsafe {
            let mut heaps = [HANDLE::default(); 64];
            let n = GetProcessHeaps(&mut heaps) as usize;
            for h in &heaps[..n.min(64)] {
                HeapCompact(*h, HEAP_FLAGS(0));
            }
            let _ = SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, SETPROCESSWORKINGSETSIZEEX_FLAGS(0));
        }
    }

    fn row(label: &str, s: Sample) {
        println!(
            "| {label} | {:.2} | {:.2} | {:.2} | {} | {} |",
            s.private, s.private_ws, s.ws, s.threads, s.modules
        );
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mode = args.first().cloned().unwrap_or_else(|| "helper".into());
        let clip = PathBuf::from(args.get(1).cloned().unwrap_or_default());
        let mut boxw = 1100u32;
        let mut boxh = 620u32;
        let mut secs = 8u64;
        let mut i = 2;
        while i < args.len() {
            match args[i].as_str() {
                "--box" => {
                    let (w, h) = args[i + 1].split_once('x').unwrap();
                    boxw = w.parse().unwrap();
                    boxh = h.parse().unwrap();
                    i += 1;
                }
                "--secs" => {
                    secs = args[i + 1].parse().unwrap();
                    i += 1;
                }
                _ => {}
            }
            i += 1;
        }
        let me = unsafe { GetCurrentProcess() };
        let pid = std::process::id();
        // Warm the reader side's own code paths so they don't count as playback cost.
        let _ = cloudwind_platform::wait_for_compositor_frame();
        trim();
        std::thread::sleep(Duration::from_millis(500));
        let before = sample(me, pid);
        let mods_before = module_names(me);

        if mode == "stages" {
            // Where a player's memory goes: Media Foundation alone, then a D3D11 video device
            // and its DXGI manager, then the whole pre-rolled Media Engine (own device).
            use windows::Win32::{
                Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*},
                Media::MediaFoundation::{MFCreateDXGIDeviceManager, MFStartup, MFSTARTUP_FULL, MF_VERSION},
                System::Com::{CoInitializeEx, COINIT_MULTITHREADED},
            };
            println!("| Stage (cumulative, this process) | Private MiB | Private WS MiB | WS MiB | Threads | Modules |");
            println!("| --- | ---: | ---: | ---: | ---: | ---: |");
            row("nothing", before);
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
            }
            std::thread::sleep(Duration::from_millis(300));
            row("+ MFStartup", sample(me, pid));
            let mut device = None;
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    Default::default(),
                    D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )
                .unwrap();
                let mut token = 0;
                let mut manager = None;
                MFCreateDXGIDeviceManager(&mut token, &mut manager).unwrap();
                manager.as_ref().unwrap().ResetDevice(device.as_ref().unwrap(), token).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                row("+ D3D11 video device + DXGI manager", sample(me, pid));
                drop(manager);
            }
            drop(device);
            let player = cloudwind_platform::open_video_in_process(&clip, boxw, boxh).expect("open");
            while player.status().state != VideoState::Paused {
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(300));
            row("+ Media Engine pre-rolled (first device dropped)", sample(me, pid));
            return;
        }

        let t0 = Instant::now();
        let mut player: Box<dyn VideoPlayer> = match mode.as_str() {
            "inproc" => cloudwind_platform::open_video_in_process(&clip, boxw, boxh).expect("open"),
            _ => open_video(&clip, boxw, boxh).expect("open"),
        };
        let spawn_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let mut seq = 0u64;
        let mut frame = Vec::new();
        let mut first_frame_ms = None;
        // Pre-roll: wait for the first frame, paused.
        while t0.elapsed() < Duration::from_secs(20) {
            cloudwind_platform::wait_for_compositor_frame();
            if let Some(s) = player.read_frame(seq, &mut |_, _, px| {
                frame.clear();
                frame.extend_from_slice(px);
            }) {
                seq = s;
                first_frame_ms.get_or_insert(t0.elapsed().as_secs_f64() * 1000.0);
            }
            let st = player.status();
            if st.state == VideoState::Unsupported {
                println!("unsupported");
                return;
            }
            if seq > 0 && st.state == VideoState::Paused {
                break;
            }
        }
        let ready_ms = t0.elapsed().as_secs_f64() * 1000.0;
        std::thread::sleep(Duration::from_millis(500));
        let helper = child_pid().and_then(|p| unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, p).ok().map(|h| (h, p)) });
        let prerolled = sample(me, pid);
        let helper_prerolled = helper.map(|(h, p)| sample(h, p));
        let st = player.status();

        // Play: first moving frame, then pacing and CPU.
        let t_play = Instant::now();
        player.play();
        let mut first_move_ms = None;
        let mut intervals = Vec::new();
        let mut last_new = None;
        let mut copy_us = Vec::new();
        let cpu0 = (sample(me, pid).cpu_ms, helper.map(|(h, p)| sample(h, p).cpu_ms));
        let mut peak_helper = Sample::default();
        let mut mid = Sample::default();
        while t_play.elapsed() < Duration::from_secs(secs) {
            let now = cloudwind_platform::wait_for_compositor_frame();
            let c = Instant::now();
            if let Some(s) = player.read_frame(seq, &mut |_, _, px| {
                frame.clear();
                frame.extend_from_slice(px);
            }) {
                copy_us.push(c.elapsed().as_secs_f64() * 1e6);
                seq = s;
                first_move_ms.get_or_insert(t_play.elapsed().as_secs_f64() * 1000.0);
                if let Some(l) = last_new {
                    intervals.push(now.saturating_duration_since(l).as_secs_f64() * 1000.0);
                }
                last_new = Some(now);
            }
            if t_play.elapsed() > Duration::from_secs(secs / 2) && mid.private == 0.0 {
                mid = sample(me, pid);
                if let Some((h, p)) = helper {
                    peak_helper = sample(h, p);
                }
            }
        }
        let played = t_play.elapsed().as_secs_f64() * 1000.0;
        let cpu1 = (sample(me, pid).cpu_ms, helper.map(|(h, p)| sample(h, p).cpu_ms));
        let status = player.status();
        // Seek round trip while playing.
        let t_seek = Instant::now();
        player.seek(2000, true);
        let mut seek_ms = None;
        while t_seek.elapsed() < Duration::from_secs(3) {
            cloudwind_platform::wait_for_compositor_frame();
            if let Some(s) = player.read_frame(seq, &mut |_, _, _| {}) {
                seq = s;
                let p = player.status().position_ms;
                if (1900..3000).contains(&p) {
                    seek_ms = Some(t_seek.elapsed().as_secs_f64() * 1000.0);
                    break;
                }
            }
        }

        let t_stop = Instant::now();
        drop(player);
        let stop_ms = t_stop.elapsed().as_secs_f64() * 1000.0;
        std::thread::sleep(Duration::from_millis(2000));
        trim();
        std::thread::sleep(Duration::from_millis(300));
        let after = sample(me, pid);
        let mods_after: Vec<String> = module_names(me).into_iter().filter(|m| !mods_before.contains(m)).collect();
        let helper_gone = child_pid().is_none();

        intervals.sort_by(f64::total_cmp);
        copy_us.sort_by(f64::total_cmp);
        let pct = |v: &[f64], p: f64| if v.is_empty() { 0.0 } else { v[((v.len() - 1) as f64 * p) as usize] };
        println!("## {mode} — {}", clip.file_name().unwrap().to_string_lossy());
        println!();
        println!(
            "frame {}x{} (box {boxw}x{boxh}), duration {} ms",
            st.frame_width, st.frame_height, st.duration_ms
        );
        println!(
            "open call {spawn_ms:.1} ms; open → first frame {:.0} ms; open → pre-rolled (paused) {ready_ms:.0} ms",
            first_frame_ms.unwrap_or(f64::NAN)
        );
        println!("play → first moving frame {:.1} ms", first_move_ms.unwrap_or(f64::NAN));
        println!(
            "frames seen {} in {played:.0} ms ({:.1} fps); interval p50 {:.1} / p95 {:.1} / max {:.1} ms; reader copy p50 {:.0} / p95 {:.0} µs",
            intervals.len() + 1,
            (intervals.len() + 1) as f64 / played * 1000.0,
            pct(&intervals, 0.5),
            pct(&intervals, 0.95),
            pct(&intervals, 1.0),
            pct(&copy_us, 0.5),
            pct(&copy_us, 0.95)
        );
        println!(
            "CPU while playing: this process {:.1}% of one core, helper {:.1}%",
            (cpu1.0 - cpu0.0) / played * 100.0,
            match (cpu0.1, cpu1.1) {
                (Some(a), Some(b)) => (b - a) / played * 100.0,
                _ => 0.0,
            }
        );
        println!("modules left loaded in this process after stop: {mods_after:?}");
        println!("position at end {} ms; seek 2 s → frame {:.0} ms; stop (drop) {stop_ms:.2} ms; helper gone: {helper_gone}", status.position_ms, seek_ms.unwrap_or(f64::NAN));
        println!();
        println!("| State | Private MiB | Private WS MiB | WS MiB | Threads | Modules |");
        println!("| --- | ---: | ---: | ---: | ---: | ---: |");
        row("this process, before", before);
        row("this process, pre-rolled", prerolled);
        row("this process, playing", mid);
        row("this process, 2 s after stop + trim", after);
        if let Some(h) = helper_prerolled {
            row("helper, pre-rolled", h);
            row("helper, playing", peak_helper);
        }
        println!();
    }
}
