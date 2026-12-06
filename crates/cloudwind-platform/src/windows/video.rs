//! Windows video playback (docs/perf/VIDEO_PLAYBACK.md): Media Foundation's Media Engine in
//! frame-server mode, Direct3D 11 hardware decode and scaling to the panel size, a CPU readback
//! into the shared [`FrameRing`]; audio, A/V sync, seeking and mute are the Media Engine's.
//!
//! It runs in a helper process ([`run_video_helper`], started by [`open_video`]), so nothing of
//! Media Foundation, Direct3D, the decoders or the audio stack ever loads into the shelf. The
//! flat entry points (`MFStartup`, `D3D11CreateDevice`, …) are resolved with `GetProcAddress`
//! rather than imported, so linking this code doesn't add `mfplat.dll` or `d3d11.dll` to the
//! executable's import table (the agent and the helper are the same executable).
//!
//! [`open_video_in_process`] runs the same engine on a thread of the calling process. The shelf
//! doesn't use it; the video bench compares it with the helper (what stays loaded afterwards).

use std::{
    ffi::{c_void, OsString},
    io::{BufRead, Write},
    os::windows::{ffi::OsStrExt, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc, OnceLock,
    },
};

use windows::{
    core::{implement, Interface, BSTR, HRESULT, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, HANDLE, HMODULE, INVALID_HANDLE_VALUE, RECT, WAIT_OBJECT_0},
        Graphics::{
            Direct3D11::{
                ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
                D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
            },
            Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
            Imaging::{
                CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmap,
                IWICImagingFactory, WICBitmapCacheOnLoad, WICBitmapLockRead, WICRect,
            },
        },
        Media::MediaFoundation::{
            IMFAttributes, IMFDXGIDeviceManager, IMFMediaEngine, IMFMediaEngineClassFactory,
            IMFMediaEngineEx, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl,
            CLSID_MFMediaEngineClassFactory, MFARGB, MF_MEDIA_ENGINE_CALLBACK,
            MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT_ENDED,
            MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
            MF_MEDIA_ENGINE_EVENT_PAUSE, MF_MEDIA_ENGINE_EVENT_PLAYING,
            MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC, MF_MEDIA_ENGINE_SEEK_MODE_APPROXIMATE,
            MF_MEDIA_ENGINE_SEEK_MODE_NORMAL, MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
            MFSTARTUP_FULL, MF_VERSION,
        },
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
            LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
            Memory::{
                CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
                FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
            },
            Threading::{GetCurrentProcess, TerminateProcess, WaitForSingleObject},
            Memory::{GetProcessHeaps, HeapCompact, SetProcessWorkingSetSizeEx, HEAP_FLAGS, SETPROCESSWORKINGSETSIZEEX_FLAGS},
        },
    },
};

use super::wait_for_compositor_frame;
use crate::{
    video::{
        fit_frame, ring_bytes, Command, FrameRing, VideoPlayer, VideoState, VideoStatus,
        HELPER_ARG,
    },
    PlatformError, Result,
};

// ---------------------------------------------------------------------------------------------
// Flat entry points, resolved at run time (never in the import table).
// ---------------------------------------------------------------------------------------------

type MfStartup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type MfShutdown = unsafe extern "system" fn() -> HRESULT;
type MfCreateAttributes = unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT;
type MfCreateDxgiDeviceManager = unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT;
type D3d11CreateDevice = unsafe extern "system" fn(
    *mut c_void,
    i32,
    HMODULE,
    u32,
    *const i32,
    u32,
    u32,
    *mut *mut c_void,
    *mut i32,
    *mut *mut c_void,
) -> HRESULT;

struct Api {
    mf_startup: MfStartup,
    mf_shutdown: MfShutdown,
    mf_create_attributes: MfCreateAttributes,
    mf_create_dxgi_device_manager: MfCreateDxgiDeviceManager,
    d3d11_create_device: Option<D3d11CreateDevice>,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let load = |name: PCWSTR| LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok();
        let mfplat = load(windows::core::w!("mfplat.dll"))?;
        let get = |module: HMODULE, name: &[u8]| GetProcAddress(module, windows::core::PCSTR(name.as_ptr()));
        let d3d11 = load(windows::core::w!("d3d11.dll"));
        Some(Api {
            mf_startup: std::mem::transmute::<_, MfStartup>(get(mfplat, b"MFStartup\0")?),
            mf_shutdown: std::mem::transmute::<_, MfShutdown>(get(mfplat, b"MFShutdown\0")?),
            mf_create_attributes: std::mem::transmute::<_, MfCreateAttributes>(get(mfplat, b"MFCreateAttributes\0")?),
            mf_create_dxgi_device_manager: std::mem::transmute::<_, MfCreateDxgiDeviceManager>(
                get(mfplat, b"MFCreateDXGIDeviceManager\0")?,
            ),
            d3d11_create_device: d3d11
                .and_then(|m| get(m, b"D3D11CreateDevice\0"))
                .map(|f| std::mem::transmute::<_, D3d11CreateDevice>(f)),
        })
    })
    .as_ref()
}

fn os(op: &'static str) -> impl Fn(windows::core::Error) -> PlatformError {
    move |e| PlatformError::Os {
        op,
        code: i64::from(e.code().0),
    }
}

// ---------------------------------------------------------------------------------------------
// The engine.
// ---------------------------------------------------------------------------------------------

/// What the Media Engine told us (its callback runs on a Media Foundation thread).
#[derive(Default)]
struct Events {
    metadata: AtomicBool,
    error: AtomicBool,
    ended: AtomicBool,
    /// 1 = playing, 2 = paused (last of the two events seen), 0 = neither yet.
    run: AtomicU32,
}

#[implement(IMFMediaEngineNotify)]
struct Notify(Arc<Events>);

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, _param1: usize, _param2: u32) -> windows::core::Result<()> {
        let e = event as i32;
        if e == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 {
            self.0.metadata.store(true, Ordering::Release);
        } else if e == MF_MEDIA_ENGINE_EVENT_ERROR.0 {
            self.0.error.store(true, Ordering::Release);
        } else if e == MF_MEDIA_ENGINE_EVENT_ENDED.0 {
            self.0.ended.store(true, Ordering::Release);
        } else if e == MF_MEDIA_ENGINE_EVENT_PLAYING.0 {
            self.0.ended.store(false, Ordering::Release);
            self.0.run.store(1, Ordering::Release);
        } else if e == MF_MEDIA_ENGINE_EVENT_PAUSE.0 {
            self.0.run.store(2, Ordering::Release);
        }
        Ok(())
    }
}

/// Where decoded frames go: a GPU render target read back through a staging texture, or (no
/// usable Direct3D 11 video device) a WIC bitmap the Media Engine fills in software.
enum Target {
    Gpu {
        ctx: ID3D11DeviceContext,
        texture: ID3D11Texture2D,
        staging: ID3D11Texture2D,
    },
    Cpu {
        bitmap: IWICBitmap,
    },
}

struct Engine {
    engine: IMFMediaEngine,
    events: Arc<Events>,
    device: Option<ID3D11Device>,
    _manager: Option<IMFDXGIDeviceManager>,
    target: Option<Target>,
    size: (u32, u32),
}

impl Engine {
    unsafe fn open(path: &Path) -> Result<Self> {
        let api = api().ok_or(PlatformError::Unsupported("Media Foundation"))?;
        let mut raw = std::ptr::null_mut();
        (api.mf_create_attributes)(&mut raw, 3).ok().map_err(os("MFCreateAttributes"))?;
        let attrs = IMFAttributes::from_raw(raw);
        let events = Arc::new(Events::default());
        let notify: IMFMediaEngineNotify = Notify(Arc::clone(&events)).into();
        attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify).map_err(os("engine callback"))?;
        attrs
            .SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)
            .map_err(os("engine format"))?;
        let force_cpu = std::env::var_os("SLIPSTREAM_VIDEO_CPU").is_some();
        let (device, manager) = match (force_cpu, Self::gpu(api)) {
            (false, Some((device, manager))) => {
                attrs.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager).map_err(os("engine dxgi"))?;
                (Some(device), Some(manager))
            }
            _ => (None, None),
        };
        let factory: IMFMediaEngineClassFactory =
            CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(os("media engine factory"))?;
        let engine = factory.CreateInstance(0, &attrs).map_err(os("media engine"))?;
        engine.SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC).ok();
        let url = BSTR::from_wide(&path.as_os_str().encode_wide().collect::<Vec<u16>>());
        engine.SetSource(&url).map_err(os("media engine source"))?;
        Ok(Self {
            engine,
            events,
            device,
            _manager: manager,
            target: None,
            size: (0, 0),
        })
    }

    /// A hardware Direct3D 11 device with video support, shared with the Media Engine.
    unsafe fn gpu(api: &Api) -> Option<(ID3D11Device, IMFDXGIDeviceManager)> {
        const HARDWARE: i32 = 1;
        const BGRA_SUPPORT: u32 = 0x20;
        const VIDEO_SUPPORT: u32 = 0x800;
        const SDK_VERSION: u32 = 7;
        let create = api.d3d11_create_device?;
        let mut device = std::ptr::null_mut();
        create(
            std::ptr::null_mut(),
            HARDWARE,
            HMODULE::default(),
            BGRA_SUPPORT | VIDEO_SUPPORT,
            std::ptr::null(),
            0,
            SDK_VERSION,
            &mut device,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
        .ok()
        .ok()?;
        let device = ID3D11Device::from_raw(device);
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let mut token = 0u32;
        let mut manager = std::ptr::null_mut();
        (api.mf_create_dxgi_device_manager)(&mut token, &mut manager).ok().ok()?;
        let manager = IMFDXGIDeviceManager::from_raw(manager);
        manager.ResetDevice(&device, token).ok()?;
        Some((device, manager))
    }

    /// Once the native size is known: the output size in `max` and its render target.
    unsafe fn prepare_target(&mut self, ring: &FrameRing, max: (u32, u32)) -> Result<bool> {
        if self.target.is_some() {
            return Ok(true);
        }
        let (mut nw, mut nh) = (0u32, 0u32);
        if self.engine.GetNativeVideoSize(Some(&mut nw), Some(&mut nh)).is_err() || nw == 0 || nh == 0 {
            return Ok(false);
        }
        let (w, h) = fit_frame(nw, nh, max.0, max.1);
        if !ring.set_frame_size(w, h) {
            return Err(PlatformError::InvalidArgument("frame larger than the ring".into()));
        }
        self.size = (w, h);
        self.target = Some(match &self.device {
            Some(device) => {
                let mut desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut texture = None;
                device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(os("render target"))?;
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut staging = None;
                device.CreateTexture2D(&desc, None, Some(&mut staging)).map_err(os("staging texture"))?;
                Target::Gpu {
                    ctx: device.GetImmediateContext().map_err(os("d3d context"))?,
                    texture: texture.unwrap(),
                    staging: staging.unwrap(),
                }
            }
            None => {
                let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(os("wic factory"))?;
                let bitmap = wic
                    .CreateBitmap(w, h, &GUID_WICPixelFormat32bppBGRA, WICBitmapCacheOnLoad)
                    .map_err(os("wic bitmap"))?;
                Target::Cpu { bitmap }
            }
        });
        Ok(true)
    }

    /// `true` when the Media Engine has a new frame for the current presentation time.
    unsafe fn new_frame(&self) -> bool {
        let mut pts = 0i64;
        let hr = (Interface::vtable(&self.engine).OnVideoStreamTick)(self.engine.as_raw(), &mut pts);
        hr.0 == 0 // S_OK; S_FALSE = no new frame
    }

    /// Copy the current frame into the ring.
    unsafe fn transfer(&self, ring: &FrameRing) -> Result<()> {
        let (w, h) = self.size;
        let dst = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        let black = MFARGB { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbAlpha: 255 };
        let row = w as usize * 4;
        match self.target.as_ref() {
            Some(Target::Gpu { ctx, texture, staging }) => {
                self.engine
                    .TransferVideoFrame(texture, None, &dst, Some(&black))
                    .map_err(os("TransferVideoFrame"))?;
                ctx.CopyResource(staging, texture);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(os("map frame"))?;
                ring.publish(|slot| {
                    let src = mapped.pData as *const u8;
                    for y in 0..h as usize {
                        let from = std::slice::from_raw_parts(src.add(y * mapped.RowPitch as usize), row);
                        slot[y * row..(y + 1) * row].copy_from_slice(from);
                    }
                });
                ctx.Unmap(staging, 0);
            }
            Some(Target::Cpu { bitmap }) => {
                self.engine
                    .TransferVideoFrame(bitmap, None, &dst, Some(&black))
                    .map_err(os("TransferVideoFrame"))?;
                let rect = WICRect { X: 0, Y: 0, Width: w as i32, Height: h as i32 };
                let lock = bitmap.Lock(&rect, WICBitmapLockRead.0 as u32).map_err(os("lock frame"))?;
                let stride = lock.GetStride().map_err(os("frame stride"))? as usize;
                let mut len = 0u32;
                let mut data = std::ptr::null_mut();
                lock.GetDataPointer(&mut len, &mut data).map_err(os("frame data"))?;
                ring.publish(|slot| {
                    for y in 0..h as usize {
                        let from = std::slice::from_raw_parts(data.add(y * stride), row);
                        slot[y * row..(y + 1) * row].copy_from_slice(from);
                    }
                });
            }
            None => {}
        }
        Ok(())
    }

    unsafe fn seconds_ms(v: f64) -> u64 {
        if v.is_finite() && v > 0.0 {
            (v * 1000.0) as u64
        } else {
            0
        }
    }

    unsafe fn seek(&self, ms: u64, exact: bool) {
        let t = ms as f64 / 1000.0;
        match self.engine.cast::<IMFMediaEngineEx>() {
            Ok(ex) => {
                let mode = if exact { MF_MEDIA_ENGINE_SEEK_MODE_NORMAL } else { MF_MEDIA_ENGINE_SEEK_MODE_APPROXIMATE };
                let _ = ex.SetCurrentTimeEx(t, mode);
            }
            Err(_) => {
                let _ = self.engine.SetCurrentTime(t);
            }
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

/// Internal control messages: a [`Command`], or stop (in-process player only).
enum Ctl {
    Cmd(Command),
    Stop,
}

/// Run one video until `Stop` (or the sender goes away). Publishes frames and status into
/// `ring`. Waits on the compositor clock only while something can change on screen (loading,
/// playing, settling a seek); paused, it sleeps on the command channel. Only Media Foundation's
/// own error makes it report `Unsupported`: a slow load (a big file, a slow or cloud drive, a
/// cold start) stays `Loading` for as long as it takes.
unsafe fn serve(ring: &FrameRing, path: &Path, max: (u32, u32), rx: Receiver<Ctl>, on_idle: &dyn Fn()) {
    let unsupported = |ring: &FrameRing| ring.set_status(VideoState::Unsupported, 0, 0, false);
    let mut engine = match Engine::open(path) {
        Ok(engine) => engine,
        Err(_) => return unsupported(ring),
    };
    let mut want_play = false;
    let mut muted = false;
    // Ticks to keep polling after a seek or at start, until a frame shows up.
    let mut settle: u32 = u32::MAX;
    let mut have_frame = false;
    let mut was_idle = false;
    // A file with sound but no picture (an audio-only .mp4): ready once its metadata is in.
    let mut audio_only = false;
    loop {
        // Commands: block while nothing can change on screen.
        let idle = have_frame && !want_play && settle == 0;
        if idle && !was_idle {
            on_idle();
        }
        was_idle = idle;
        let next = if idle {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            rx.try_recv().map_err(|e| match e {
                mpsc::TryRecvError::Empty => RecvTimeoutError::Timeout,
                mpsc::TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
            })
        };
        match next {
            Ok(Ctl::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(Ctl::Cmd(cmd)) => {
                match cmd {
                    Command::Play => {
                        if engine.events.ended.swap(false, Ordering::AcqRel) {
                            engine.seek(0, true);
                        }
                        want_play = true;
                        let _ = engine.engine.Play();
                    }
                    Command::Pause => {
                        want_play = false;
                        let _ = engine.engine.Pause();
                    }
                    Command::Seek { position_ms, exact } => {
                        engine.events.ended.store(false, Ordering::Release);
                        engine.seek(position_ms, exact);
                        settle = 30;
                    }
                    Command::Mute(m) => {
                        muted = m;
                        let _ = engine.engine.SetMuted(m);
                    }
                }
                publish_status(&engine, ring, have_frame, want_play, muted);
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if engine.events.error.load(Ordering::Acquire) {
            return unsupported(ring);
        }
        wait_for_compositor_frame();
        if engine.target.is_none() && !audio_only {
            if !engine.events.metadata.load(Ordering::Acquire) {
                continue;
            }
            if !engine.engine.HasVideo().as_bool() {
                audio_only = true;
                have_frame = true;
                settle = 0;
            } else {
                match engine.prepare_target(ring, max) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(_) => return unsupported(ring),
                }
            }
        }
        if audio_only {
            // No frames to move; the position still does while playing.
        } else if engine.new_frame() && engine.transfer(ring).is_ok() {
            have_frame = true;
            settle = 0;
        } else if settle != u32::MAX {
            settle = settle.saturating_sub(1);
        }
        if engine.events.ended.load(Ordering::Acquire) {
            want_play = false;
        }
        publish_status(&engine, ring, have_frame, want_play, muted);
    }
}

unsafe fn publish_status(engine: &Engine, ring: &FrameRing, have_frame: bool, want_play: bool, muted: bool) {
    let state = if !have_frame {
        VideoState::Loading
    } else if engine.events.ended.load(Ordering::Acquire) {
        VideoState::Ended
    } else if want_play {
        VideoState::Playing
    } else {
        VideoState::Paused
    };
    ring.set_status(
        state,
        Engine::seconds_ms(engine.engine.GetCurrentTime()),
        Engine::seconds_ms(engine.engine.GetDuration()),
        muted,
    );
}

unsafe fn startup() -> bool {
    let Some(api) = api() else { return false };
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    (api.mf_startup)(MF_VERSION, MFSTARTUP_FULL).is_ok()
}

unsafe fn shutdown() {
    if let Some(api) = api() {
        let _ = (api.mf_shutdown)();
    }
    CoUninitialize();
}

// ---------------------------------------------------------------------------------------------
// Helper process.
// ---------------------------------------------------------------------------------------------

/// The helper's `main`: `<exe> --slipstream-video-helper <mapping> <max_w> <max_h> <path>`.
/// Never returns. Exits as soon as its stdin closes (the shelf stopped playback, or died).
pub(crate) fn run_video_helper(args: Vec<OsString>) -> ! {
    let exit = |code: u32| -> ! {
        // Skip DLL detach: Media Foundation's threads may hold the loader lock, and there's
        // nothing to flush. The OS releases the mapping, the device and the audio session.
        unsafe {
            let _ = TerminateProcess(GetCurrentProcess(), code);
        }
        std::process::exit(code as i32)
    };
    let [name, w, h, path] = args.as_slice() else { exit(2) };
    let (Some(w), Some(h)) = (w.to_str().and_then(|v| v.parse().ok()), h.to_str().and_then(|v| v.parse().ok()))
    else {
        exit(2)
    };
    let path = PathBuf::from(path);
    let name: Vec<u16> = name.encode_wide().chain([0]).collect();

    // Control: stdin lines. EOF (the player was dropped, or the shelf died) ends the process.
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("video-control".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if let Some(cmd) = Command::parse(&line) {
                    if tx.send(Ctl::Cmd(cmd)).is_err() {
                        break;
                    }
                }
            }
            exit(0)
        })
        .ok();

    unsafe {
        let Ok(mapping) = OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(name.as_ptr())) else {
            exit(3)
        };
        let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, ring_bytes(w, h));
        if view.Value.is_null() {
            exit(3)
        }
        let ring = FrameRing::new(view.Value.cast(), ring_bytes(w, h));
        if !startup() {
            ring.set_status(VideoState::Unsupported, 0, 0, false);
            exit(4)
        }
        serve(&ring, &path, (w, h), rx, &trim_self);
        // Unsupported or failed: the status is in the ring; nothing else to do.
        exit(0)
    }
}

/// The shelf's side: a shared section for the ring and the helper's stdin for commands.
struct HelperPlayer {
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    ring: FrameRing,
    child: Child,
    stdin: Option<ChildStdin>,
}

impl HelperPlayer {
    fn send(&mut self, cmd: Command) {
        if let Some(stdin) = self.stdin.as_mut() {
            if stdin.write_all(cmd.to_line().as_bytes()).and_then(|_| stdin.flush()).is_err() {
                self.stdin = None;
            }
        }
    }
}

impl VideoPlayer for HelperPlayer {
    fn play(&mut self) {
        self.send(Command::Play);
    }
    fn pause(&mut self) {
        self.send(Command::Pause);
    }
    fn seek(&mut self, position_ms: u64, exact: bool) {
        self.send(Command::Seek { position_ms, exact });
    }
    fn set_muted(&mut self, muted: bool) {
        self.send(Command::Mute(muted));
    }
    fn status(&self) -> VideoStatus {
        let mut status = self.ring.status();
        // The helper only exits on its own after writing a verdict; gone without one (crashed,
        // killed, failed to start) is `Stopped`, not a statement about the file.
        if status.state != VideoState::Unsupported {
            let exited = || unsafe { WaitForSingleObject(HANDLE(self.child.as_raw_handle()), 0) == WAIT_OBJECT_0 };
            if self.stdin.is_none() || exited() {
                status.state = VideoState::Stopped;
            }
        }
        status
    }
    fn read_frame(&self, after: u64, sink: &mut dyn FnMut(u32, u32, &[u8])) -> Option<u64> {
        self.ring.read(after, sink)
    }
}

impl Drop for HelperPlayer {
    fn drop(&mut self) {
        // Closing stdin ends the helper; killing it too makes the release immediate even if it
        // is still starting up. We never wait for it on the UI thread.
        self.stdin = None;
        let _ = self.child.kill();
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
        }
    }
}

pub(crate) fn open_video(path: &Path, max_w: u32, max_h: u32) -> Result<Box<dyn VideoPlayer>> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let bytes = ring_bytes(max_w, max_h);
    let name = format!(
        "Local\\SlipstreamVideo-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe {
        let mapping = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            None,
            PAGE_READWRITE,
            (bytes as u64 >> 32) as u32,
            bytes as u32,
            PCWSTR(wide.as_ptr()),
        )
        .map_err(os("CreateFileMapping"))?;
        let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, bytes);
        if view.Value.is_null() {
            let _ = CloseHandle(mapping);
            return Err(PlatformError::Os { op: "MapViewOfFile", code: 0 });
        }
        let ring = FrameRing::new(view.Value.cast(), bytes);
        ring.init(max_w, max_h);
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let spawned = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .arg(HELPER_ARG)
                .arg(&name)
                .arg(max_w.to_string())
                .arg(max_h.to_string())
                .arg(path)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
        });
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                let _ = UnmapViewOfFile(view);
                let _ = CloseHandle(mapping);
                return Err(e.into());
            }
        };
        let stdin = child.stdin.take();
        Ok(Box::new(HelperPlayer { mapping, view, ring, child, stdin }))
    }
}

// ---------------------------------------------------------------------------------------------
// In-process variant (measurement only, see the module docs).
// ---------------------------------------------------------------------------------------------

struct InProcessPlayer {
    ring: Arc<(Vec<u64>, FrameRing)>,
    tx: Sender<Ctl>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl VideoPlayer for InProcessPlayer {
    fn play(&mut self) {
        let _ = self.tx.send(Ctl::Cmd(Command::Play));
    }
    fn pause(&mut self) {
        let _ = self.tx.send(Ctl::Cmd(Command::Pause));
    }
    fn seek(&mut self, position_ms: u64, exact: bool) {
        let _ = self.tx.send(Ctl::Cmd(Command::Seek { position_ms, exact }));
    }
    fn set_muted(&mut self, muted: bool) {
        let _ = self.tx.send(Ctl::Cmd(Command::Mute(muted)));
    }
    fn status(&self) -> VideoStatus {
        self.ring.1.status()
    }
    fn read_frame(&self, after: u64, sink: &mut dyn FnMut(u32, u32, &[u8])) -> Option<u64> {
        self.ring.1.read(after, sink)
    }
}

impl Drop for InProcessPlayer {
    fn drop(&mut self) {
        let _ = self.tx.send(Ctl::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The same engine on a thread of this process; stopping it shuts Media Foundation down
/// (`MFShutdown`, `CoUninitialize`). For the video bench only.
#[doc(hidden)]
pub fn open_video_in_process(path: &Path, max_w: u32, max_h: u32) -> Result<Box<dyn VideoPlayer>> {
    let mut mem = vec![0u64; ring_bytes(max_w, max_h).div_ceil(8)];
    let ring = unsafe { FrameRing::new(mem.as_mut_ptr().cast(), mem.len() * 8) };
    ring.init(max_w, max_h);
    let shared = Arc::new((mem, ring));
    let (tx, rx) = mpsc::channel();
    let ring_for_thread = Arc::clone(&shared);
    let path = path.to_path_buf();
    let thread = std::thread::Builder::new()
        .name("video-inproc".into())
        .spawn(move || unsafe {
            if startup() {
                serve(&ring_for_thread.1, &path, (max_w, max_h), rx, &|| {});
                shutdown();
            } else {
                ring_for_thread.1.set_status(VideoState::Unsupported, 0, 0, false);
            }
        })?;
    Ok(Box::new(InProcessPlayer { ring: shared, tx, thread: Some(thread) }))
}

/// The helper went idle (pre-rolled, or paused): give its working set back. Play faults the
/// pages back from the standby list (measured in docs/perf/VIDEO_PLAYBACK.md).
fn trim_self() {
    if std::env::var_os("SLIPSTREAM_VIDEO_NO_TRIM").is_some() {
        return;
    }
    unsafe {
        let mut heaps = [HANDLE::default(); 64];
        let n = GetProcessHeaps(&mut heaps) as usize;
        for heap in &heaps[..n.min(heaps.len())] {
            HeapCompact(*heap, HEAP_FLAGS(0));
        }
        let _ = SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, SETPROCESSWORKINGSETSIZEEX_FLAGS(0));
    }
}
