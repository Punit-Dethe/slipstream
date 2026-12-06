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

#[cfg(windows)]
mod imp {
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
}

#[cfg(not(any(windows, all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
mod imp {
    pub(super) fn init_allocator() {}

    pub(super) fn release_free_heap() {}
    pub(super) fn trim_working_set() {}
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
}
