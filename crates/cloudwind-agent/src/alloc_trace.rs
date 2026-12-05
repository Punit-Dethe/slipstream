//! Experiment-only allocation tracker (feature `exp-alloc-trace`, docs/perf/A-process-memory.md).
//!
//! Wraps the system allocator, remembers every live allocation with its call stack and the
//! perf-probe phase it was made in, and reports live bytes by crate, by phase and by stack when
//! the probe writes a memdump. Very slow; never part of a shipped build. Build with symbols:
//! `CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    collections::HashMap,
    fmt::Write as _,
    sync::{
        atomic::{AtomicU32, Ordering},
        Mutex,
    },
};

const FRAMES: usize = 24;
type Stack = [usize; FRAMES];

#[link(name = "kernel32")]
extern "system" {
    fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut usize, hash: *mut u32) -> u16;
}

struct Table {
    live: HashMap<usize, (usize, u32, u32)>,
    stack_ids: HashMap<Stack, u32>,
    stacks: Vec<Stack>,
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);
static PHASE: AtomicU32 = AtomicU32::new(0);
static PHASE_NAMES: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// Start a new phase; allocations made from now on carry it.
pub fn set_phase(name: &str) {
    with_guard(|| {
        let id = PHASE.fetch_add(1, Ordering::Relaxed) + 1;
        PHASE_NAMES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, name.to_owned()));
    });
}

fn with_guard<R>(f: impl FnOnce() -> R) -> Option<R> {
    BUSY.try_with(|busy| {
        if busy.replace(true) {
            return None;
        }
        let r = f();
        busy.set(false);
        Some(r)
    })
    .ok()
    .flatten()
}

fn record(ptr: *mut u8, size: usize) {
    with_guard(|| {
        let mut stack = [0usize; FRAMES];
        unsafe { RtlCaptureStackBackTrace(2, FRAMES as u32, stack.as_mut_ptr(), std::ptr::null_mut()) };
        let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
        let table = table.get_or_insert_with(|| Table {
            live: HashMap::with_capacity(1 << 16),
            stack_ids: HashMap::with_capacity(1 << 14),
            stacks: Vec::with_capacity(1 << 14),
        });
        let next = table.stacks.len() as u32;
        let id = *table.stack_ids.entry(stack).or_insert(next);
        if id == next {
            table.stacks.push(stack);
        }
        table
            .live
            .insert(ptr as usize, (size, id, PHASE.load(Ordering::Relaxed)));
    });
}

fn forget(ptr: *mut u8) {
    with_guard(|| {
        if let Some(table) = TABLE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            table.live.remove(&(ptr as usize));
        }
    });
}

pub struct Tracking;

unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            record(p, layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            record(p, layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        forget(ptr);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            forget(ptr);
            record(p, new_size);
        }
        p
    }
}

mod dbghelp {
    #[repr(C)]
    pub struct SymbolInfoW {
        pub size_of_struct: u32,
        pub type_index: u32,
        pub reserved: [u64; 2],
        pub index: u32,
        pub size: u32,
        pub mod_base: u64,
        pub flags: u32,
        pub value: u64,
        pub address: u64,
        pub register: u32,
        pub scope: u32,
        pub tag: u32,
        pub name_len: u32,
        pub max_name_len: u32,
        pub name: [u16; 512],
    }

    #[link(name = "dbghelp")]
    extern "system" {
        pub fn SymInitializeW(process: isize, search: *const u16, invade: i32) -> i32;
        pub fn SymFromAddrW(process: isize, address: u64, displacement: *mut u64, symbol: *mut SymbolInfoW) -> i32;
        pub fn SymSetOptions(options: u32) -> u32;
    }
}

fn symbol(address: usize) -> String {
    let mut info: dbghelp::SymbolInfoW = unsafe { std::mem::zeroed() };
    info.size_of_struct = 88; // sizeof(SYMBOL_INFOW)
    info.max_name_len = 511;
    let mut displacement = 0u64;
    let process = -1isize; // GetCurrentProcess()
    if unsafe { dbghelp::SymFromAddrW(process, address as u64, &mut displacement, &mut info) } != 0 {
        String::from_utf16_lossy(&info.name[..(info.name_len as usize).min(511)])
    } else {
        format!("{address:#x}")
    }
}

fn is_plumbing(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "alloc::", "core::", "std::", "hashbrown::", "<alloc::", "<core::", "<std::", "<hashbrown::",
        "cloudwind_agent::alloc_trace", "<cloudwind_agent::alloc_trace", "__rust", "__rdl", "__rg",
        "smallvec::", "<smallvec::", "rust_", "0x",
    ];
    PREFIXES.iter().any(|p| name.starts_with(p))
}

fn crate_of(name: &str) -> String {
    let name = name.trim_start_matches('<');
    name.split("::").next().unwrap_or(name).to_owned()
}

/// Live Rust allocations by owning crate, by phase and by stack.
pub fn report(out: &mut String) {
    let Some((live, stacks)) = with_guard(|| {
        let table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
        let table = table.as_ref()?;
        Some((
            table.live.values().copied().collect::<Vec<_>>(),
            table.stacks.clone(),
        ))
    })
    .flatten() else {
        return;
    };
    with_guard(|| {
        unsafe {
            dbghelp::SymSetOptions(0x2 | 0x10); // SYMOPT_UNDNAME | SYMOPT_LOAD_LINES
            // The image only names `cloudwind_app.pdb`; look next to the exe.
            let dir: Vec<u16> = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.as_os_str().to_owned()))
                .map(|d| { use std::os::windows::ffi::OsStrExt; d.encode_wide().chain(Some(0)).collect() })
                .unwrap_or_else(|| vec![0]);
            dbghelp::SymInitializeW(-1, dir.as_ptr(), 1);
        }
        let total: usize = live.iter().map(|l| l.0).sum();
        let _ = writeln!(out, "# rust live allocations: {} / {:.1} KiB", live.len(), total as f64 / 1024.0);
        // Per stack id.
        let mut by_stack: HashMap<u32, (usize, usize)> = HashMap::new();
        let mut by_phase: HashMap<u32, (usize, usize)> = HashMap::new();
        for &(size, stack, phase) in &live {
            let e = by_stack.entry(stack).or_default();
            e.0 += 1;
            e.1 += size;
            let e = by_phase.entry(phase).or_default();
            e.0 += 1;
            e.1 += size;
        }
        let names = PHASE_NAMES.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut phases: Vec<_> = by_phase.into_iter().collect();
        phases.sort_by_key(|p| p.0);
        let _ = writeln!(out, "## by phase (allocated during, still live)");
        for (phase, (count, bytes)) in phases {
            let name = names.iter().find(|n| n.0 == phase).map_or("start", |n| n.1.as_str());
            let _ = writeln!(out, "phase {phase} {name}: {count} / {:.1} KiB", bytes as f64 / 1024.0);
        }
        // Resolve the first interesting frame (and a short chain) per stack.
        let mut cache: HashMap<usize, String> = HashMap::new();
        let mut resolve = |a: usize| cache.entry(a).or_insert_with(|| symbol(a)).clone();
        let mut by_crate: HashMap<String, (usize, usize)> = HashMap::new();
        let mut by_site: HashMap<String, (usize, usize)> = HashMap::new();
        for (&stack, &(count, bytes)) in &by_stack {
            let frames = &stacks[stack as usize];
            let names: Vec<String> = frames.iter().filter(|&&a| a != 0).map(|&a| resolve(a)).collect();
            let interesting: Vec<&String> = names.iter().filter(|n| !is_plumbing(n)).collect();
            let krate = interesting.first().map_or("?".to_owned(), |n| crate_of(n));
            let e = by_crate.entry(krate).or_default();
            e.0 += count;
            e.1 += bytes;
            let site = interesting.iter().take(4).map(|s| s.as_str()).collect::<Vec<_>>().join(" < ");
            let e = by_site.entry(site).or_default();
            e.0 += count;
            e.1 += bytes;
        }
        let mut crates: Vec<_> = by_crate.into_iter().collect();
        crates.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
        let _ = writeln!(out, "## by crate (first non-std frame)");
        for (krate, (count, bytes)) in crates {
            let _ = writeln!(out, "crate {krate}: {count} / {:.1} KiB", bytes as f64 / 1024.0);
        }
        let mut sites: Vec<_> = by_site.into_iter().collect();
        sites.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
        let _ = writeln!(out, "## top sites");
        for (site, (count, bytes)) in sites.into_iter().take(60) {
            let _ = writeln!(out, "{:.1} KiB / {count}: {site}", bytes as f64 / 1024.0);
        }
    });
}
