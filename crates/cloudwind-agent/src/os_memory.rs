//! Give memory back to the OS: the per-OS calls behind [`crate::runtime::trim_memory`].
//!
//! When to trim (shelf hide, idle after transfers, the 60 s maintenance tick) is shared logic in
//! `runtime.rs` and the callers. Only the OS calls live here, one body per platform, and a no-op
//! where there is no equivalent. Measurements and the cross-platform table:
//! docs/perf/A-process-memory.md, docs/perf/CROSS_PLATFORM.md.

/// Configure process-wide allocator defaults before worker threads are spawned.
///
/// On glibc Linux, capping per-thread arenas (`M_ARENA_MAX = 2`) prevents the background agent's
/// mostly-idle threads from each claiming a 64 MiB arena and fragmenting `Private_Dirty` across
/// a dozen heaps. No-op on other platforms.
pub(crate) fn init_allocator() {
    imp::init_allocator();
}

/// Return free heap memory the allocator still holds to the OS (decommit / `madvise`), for every
/// heap or arena in the process.
pub(crate) fn release_free_heap() {
    imp::release_free_heap();
}

/// Drop the process's cold resident pages (Windows working-set trim). They fault back in on use.
/// No portable equivalent: on Linux and macOS this is a no-op (the kernel reclaims clean pages
/// under pressure; freed heap pages are already returned by [`release_free_heap`]).
pub(crate) fn trim_working_set() {
    imp::trim_working_set();
}

/// Whether a thread started or exited in this process since the last call (clears the flag).
///
/// Windows thread-pool workers (`TppWorkerThread`, owned by TSF, COM, the Shell, WinSock…) come
/// and go on the OS's own schedule, minutes after the activity that needed them: measured 95–105 s
/// after a hide (after the 65 s settle trim) and again ~4.5 min later. Each start or exit runs
/// `DLL_THREAD_ATTACH`/`DETACH` in every loaded DLL and faults ~0.9–1.4 MiB back into the private
/// working set of an otherwise idle process (docs/perf/Q-shelf-memory-attribution.md). The
/// maintenance tick checks this flag to trim once more, with no extra timer or wakeup. Always
/// `false` where there is no working-set trim (Linux, macOS).
pub(crate) fn take_thread_churn() -> bool {
    imp::take_thread_churn()
}

#[cfg(windows)]
mod imp {
    use core::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    static THREAD_CHURN: AtomicBool = AtomicBool::new(false);

    /// PE TLS callback: the loader calls it on every thread start and exit in the process, under
    /// the loader lock, so it only stores an atomic. `.CRT$XLY` sorts after the CRT's and std's
    /// own callbacks and before the terminating `.CRT$XLZ`.
    #[used]
    #[link_section = ".CRT$XLY"]
    static ON_THREAD_CHANGE: TlsCallback = on_thread_change;

    type TlsCallback = unsafe extern "system" fn(*mut c_void, u32, *mut c_void);

    unsafe extern "system" fn on_thread_change(_module: *mut c_void, reason: u32, _: *mut c_void) {
        const DLL_THREAD_ATTACH: u32 = 2;
        const DLL_THREAD_DETACH: u32 = 3;
        if reason == DLL_THREAD_ATTACH || reason == DLL_THREAD_DETACH {
            THREAD_CHURN.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn take_thread_churn() -> bool {
        // Reading the static also keeps the callback's object file in the final link.
        std::hint::black_box(&ON_THREAD_CHANGE);
        THREAD_CHURN.swap(false, Ordering::Relaxed)
    }

    use windows_sys::Win32::System::{
        Memory::{
            GetProcessHeap, HeapCompact, HeapOptimizeResources, HeapSetInformation,
            SetProcessWorkingSetSizeEx,
        },
        Threading::GetCurrentProcess,
    };

    pub(super) fn init_allocator() {}

    pub(super) fn release_free_heap() {
        unsafe {
            let heap = GetProcessHeap();
            if !heap.is_null() {
                HeapCompact(heap, 0);
            }
            // Decommit the free pages every heap in the process still holds (ours, SQLite's, the
            // system DLLs'), not only compact the default one: 1.1-1.3 MiB less committed after
            // the shelf closes (docs/perf/A-process-memory.md).
            #[repr(C)]
            struct HeapOptimizeResourcesInformation {
                version: u32,
                flags: u32,
            }
            let info = HeapOptimizeResourcesInformation { version: 1, flags: 0 };
            HeapSetInformation(
                std::ptr::null_mut(),
                HeapOptimizeResources,
                (&raw const info).cast(),
                std::mem::size_of::<HeapOptimizeResourcesInformation>(),
            );
        }
    }

    pub(super) fn trim_working_set() {
        unsafe {
            SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
        }
    }
}

/// glibc keeps freed memory in its arenas (the main heap only shrinks from the top, and per-thread
/// arenas never shrink on their own). `malloc_trim(0)` releases the free pages of every arena,
/// including the middle of the heap (`MADV_DONTNEED`, glibc 2.8+).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod imp {
    const M_ARENA_MAX: std::ffi::c_int = -8;

    extern "C" {
        fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }

    pub(super) fn init_allocator() {
        unsafe {
            // Cap glibc per-thread arenas early in main before worker threads spawn. With default
            // 8 * nproc arenas, a dozen mostly-idle agent threads each reserve a 64 MiB arena and
            // pin fragmented Private_Dirty pages that outlive short-lived workers.
            let _ = mallopt(M_ARENA_MAX, 2);
        }
    }

    pub(super) fn release_free_heap() {
        unsafe {
            malloc_trim(0);
        }
    }

    pub(super) fn trim_working_set() {}

    pub(super) fn take_thread_churn() -> bool {
        false
    }
}

/// macOS's default zone allocator keeps freed regions for reuse. Pressure relief with a NULL zone
/// and goal 0 asks every malloc zone to return as much free memory as it can.
#[cfg(target_os = "macos")]
mod imp {
    extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }

    pub(super) fn init_allocator() {}

    pub(super) fn release_free_heap() {
        unsafe {
            malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }

    pub(super) fn trim_working_set() {}

    pub(super) fn take_thread_churn() -> bool {
        false
    }
}

#[cfg(not(any(windows, all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
mod imp {
    pub(super) fn init_allocator() {}

    pub(super) fn release_free_heap() {}
    pub(super) fn trim_working_set() {}

    pub(super) fn take_thread_churn() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn release_calls_are_safe_to_repeat() {
        super::init_allocator();
        let keep: Vec<Vec<u8>> = (0..64).map(|i| vec![i as u8; 64 * 1024]).collect();
        drop(keep);
        for _ in 0..3 {
            super::release_free_heap();
            super::trim_working_set();
        }
        // The heap still works afterwards.
        let after = vec![7u8; 256 * 1024];
        assert_eq!(after[after.len() - 1], 7);
    }

    #[cfg(windows)]
    #[test]
    fn thread_start_and_exit_set_the_churn_flag() {
        std::thread::spawn(|| {}).join().unwrap();
        assert!(super::take_thread_churn(), "TLS callback ran");
        // Cleared by the read. Other tests may start threads concurrently, so only check that
        // another thread sets it again.
        std::thread::spawn(|| {}).join().unwrap();
        assert!(super::take_thread_churn());
    }
}
