//! Procedural screen-recording-like test clips for the video playback measurements
//! (docs/perf/VIDEO_PLAYBACK.md). Nothing is downloaded: every frame is drawn here and encoded
//! with Media Foundation's sink writer (hardware encoders allowed).
//!
//! ```powershell
//! cargo run --release -p cloudwind-platform --example video_fixtures -- $env:TEMP\slipstream-video
//! ```
//!
//! Writes `rec-1080p60-h264.mp4`, `rec-2160p30-h264.mp4`, `rec-1080p60-hevc.mp4` and
//! `rec-2160p30-hevc.mp4` (12 s each, AAC stereo with a beep on every second), plus
//! `rec-1080p60-h264-b.mp4`, a second clip whose first frame is identical to the first one's (as
//! screen recordings often are) so only playback tells them apart. The frame number is drawn as
//! big 7-segment digits; the cursor moves along a Lissajous path; text rows scroll.

#[cfg(not(windows))]
fn main() {
    eprintln!("video_fixtures needs Windows Media Foundation");
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    imp::main()
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use windows::{
        core::{HSTRING, GUID},
        Win32::{
            Media::MediaFoundation::*,
            System::Com::{CoInitializeEx, COINIT_MULTITHREADED},
        },
    };

    const SECONDS: u32 = 12;
    const RATE: u32 = 48_000;

    struct Clip {
        name: &'static str,
        w: u32,
        h: u32,
        fps: u32,
        codec: GUID,
        bitrate: u32,
        /// Distinguishes clips after the first frame (accent colour and scroll direction).
        variant: u8,
    }

    pub fn main() -> windows::core::Result<()> {
        let out = std::env::args()
            .nth(1)
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("slipstream-video"));
        std::fs::create_dir_all(&out).ok();
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        }
        let clips = [
            Clip { name: "rec-1080p60-h264", w: 1920, h: 1080, fps: 60, codec: MFVideoFormat_H264, bitrate: 8_000_000, variant: 0 },
            Clip { name: "rec-1080p60-h264-b", w: 1920, h: 1080, fps: 60, codec: MFVideoFormat_H264, bitrate: 8_000_000, variant: 1 },
            Clip { name: "rec-2160p30-h264", w: 3840, h: 2160, fps: 30, codec: MFVideoFormat_H264, bitrate: 20_000_000, variant: 0 },
            Clip { name: "rec-1080p60-hevc", w: 1920, h: 1080, fps: 60, codec: MFVideoFormat_HEVC, bitrate: 6_000_000, variant: 0 },
            Clip { name: "rec-2160p30-hevc", w: 3840, h: 2160, fps: 30, codec: MFVideoFormat_HEVC, bitrate: 16_000_000, variant: 0 },
        ];
        for clip in &clips {
            let path = out.join(format!("{}.mp4", clip.name));
            let start = std::time::Instant::now();
            match unsafe { write_clip(&path, clip) } {
                Ok(()) => println!("{} ({:.1} s)", path.display(), start.elapsed().as_secs_f32()),
                Err(e) => println!("{}: skipped ({e})", path.display()),
            }
        }
        unsafe { MFShutdown()? };
        Ok(())
    }

    fn pack(hi: u32, lo: u32) -> u64 {
        (u64::from(hi) << 32) | u64::from(lo)
    }

    unsafe fn write_clip(path: &std::path::Path, clip: &Clip) -> windows::core::Result<()> {
        let _ = std::fs::remove_file(path);
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.unwrap();
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.to_string_lossy().as_ref()), None, &attrs)?;

        let video_type = |subtype: &GUID, bitrate: Option<u32>| -> windows::core::Result<IMFMediaType> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            if let Some(b) = bitrate {
                t.SetUINT32(&MF_MT_AVG_BITRATE, b)?;
            }
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pack(clip.w, clip.h))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pack(clip.fps, 1))?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            Ok(t)
        };
        let vs = writer.AddStream(&video_type(&clip.codec, Some(clip.bitrate))?)?;
        writer.SetInputMediaType(vs, &video_type(&MFVideoFormat_NV12, None)?, None)?;

        let audio_type = |subtype: &GUID, avg: u32| -> windows::core::Result<IMFMediaType> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg)?;
            if *subtype == MFAudioFormat_PCM {
                t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            }
            Ok(t)
        };
        let aus = writer.AddStream(&audio_type(&MFAudioFormat_AAC, 24_000)?)?;
        writer.SetInputMediaType(aus, &audio_type(&MFAudioFormat_PCM, RATE * 4)?, None)?;
        writer.BeginWriting()?;

        let frames = SECONDS * clip.fps;
        let frame_len = (clip.w * clip.h * 3 / 2) as usize;
        let mut canvas = vec![0u8; frame_len];
        let audio_chunk = RATE / 50; // 20 ms
        let mut audio_written = 0u32;
        for f in 0..frames {
            let t100 = i64::from(f) * 10_000_000 / i64::from(clip.fps);
            // Audio up to this frame's time, in 20 ms chunks.
            let audio_until = (u64::from(f + 1) * u64::from(RATE) / u64::from(clip.fps)) as u32;
            while audio_written < audio_until {
                let n = audio_chunk.min(RATE * SECONDS - audio_written);
                if n == 0 {
                    break;
                }
                let buf = MFCreateMemoryBuffer(n * 4)?;
                let mut ptr = std::ptr::null_mut();
                buf.Lock(&mut ptr, None, None)?;
                let out = std::slice::from_raw_parts_mut(ptr.cast::<i16>(), (n * 2) as usize);
                for i in 0..n {
                    let s = audio_written + i;
                    let in_second = s % RATE;
                    // A 60 ms 880 Hz beep at every whole second, a quiet 220 Hz hum otherwise.
                    let (freq, amp) = if in_second < RATE * 6 / 100 { (880.0, 9000.0) } else { (220.0, 1200.0) };
                    let v = (amp * (2.0 * std::f32::consts::PI * freq * s as f32 / RATE as f32).sin()) as i16;
                    out[(i * 2) as usize] = v;
                    out[(i * 2 + 1) as usize] = v;
                }
                buf.Unlock()?;
                buf.SetCurrentLength(n * 4)?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(&buf)?;
                sample.SetSampleTime(i64::from(audio_written) * 10_000_000 / i64::from(RATE))?;
                sample.SetSampleDuration(i64::from(n) * 10_000_000 / i64::from(RATE))?;
                writer.WriteSample(aus, &sample)?;
                audio_written += n;
            }

            draw_frame(&mut canvas, clip, f);
            let buf = MFCreateMemoryBuffer(frame_len as u32)?;
            let mut ptr = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(canvas.as_ptr(), ptr, frame_len);
            buf.Unlock()?;
            buf.SetCurrentLength(frame_len as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(t100)?;
            sample.SetSampleDuration(10_000_000 / i64::from(clip.fps))?;
            writer.WriteSample(vs, &sample)?;
        }
        writer.Finalize()
    }

    /// BT.709 limited-range YUV for an sRGB colour.
    fn yuv(rgb: u32) -> (u8, u8, u8) {
        let r = ((rgb >> 16) & 0xff) as f32;
        let g = ((rgb >> 8) & 0xff) as f32;
        let b = (rgb & 0xff) as f32;
        let y = 16.0 + (0.1826 * r + 0.6142 * g + 0.0620 * b);
        let u = 128.0 + (-0.1006 * r - 0.3386 * g + 0.4392 * b);
        let v = 128.0 + (0.4392 * r - 0.3989 * g - 0.0403 * b);
        (y as u8, u as u8, v as u8)
    }

    struct Painter<'a> {
        buf: &'a mut [u8],
        w: i32,
        h: i32,
    }

    impl Painter<'_> {
        fn rect(&mut self, x: i32, y: i32, rw: i32, rh: i32, rgb: u32) {
            let (yy, u, v) = yuv(rgb);
            let x0 = x.clamp(0, self.w) & !1;
            let y0 = y.clamp(0, self.h) & !1;
            let x1 = (x + rw).clamp(0, self.w) & !1;
            let y1 = (y + rh).clamp(0, self.h) & !1;
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            let w = self.w as usize;
            for row in y0..y1 {
                let start = row as usize * w;
                self.buf[start + x0 as usize..start + x1 as usize].fill(yy);
            }
            let uv_base = w * self.h as usize;
            for row in (y0 / 2)..(y1 / 2) {
                let start = uv_base + row as usize * w;
                for col in (x0 / 2)..(x1 / 2) {
                    self.buf[start + col as usize * 2] = u;
                    self.buf[start + col as usize * 2 + 1] = v;
                }
            }
        }

        /// One 7-segment digit, `s` = segment thickness.
        fn digit(&mut self, x: i32, y: i32, s: i32, d: u32, rgb: u32) {
            const SEG: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
            let l = s * 4;
            let bits = SEG[d as usize % 10];
            let segs = [
                (x + s, y, l, s),
                (x + s + l, y + s, s, l),
                (x + s + l, y + 2 * s + l, s, l),
                (x + s, y + 2 * s + 2 * l, l, s),
                (x, y + 2 * s + l, s, l),
                (x, y + s, s, l),
                (x + s, y + s + l, l, s),
            ];
            for (i, (sx, sy, sw, sh)) in segs.into_iter().enumerate() {
                if bits & (1 << i) != 0 {
                    self.rect(sx, sy, sw, sh, rgb);
                }
            }
        }
    }

    fn draw_frame(buf: &mut [u8], clip: &Clip, f: u32) {
        let (w, h) = (clip.w as i32, clip.h as i32);
        let k = w as f32 / 1920.0;
        let px = |v: f32| (v * k) as i32;
        let mut p = Painter { buf, w, h };
        let accent = if clip.variant == 0 { 0x0a84ff } else { 0x30d158 };
        // Desktop, a window, its sidebar and title bar: the identical first frame.
        p.rect(0, 0, w, h, 0x1c1c1e);
        p.rect(px(120.0), px(90.0), w - px(240.0), h - px(180.0), 0x2c2c2e);
        p.rect(px(120.0), px(90.0), w - px(240.0), px(44.0), 0x3a3a3c);
        p.rect(px(120.0), px(134.0), px(300.0), h - px(224.0), 0x242426);
        let t = f as f32 / clip.fps as f32;
        // Scrolling "text" rows; the second clip scrolls the other way after frame 0.
        let dir = if clip.variant == 0 { 1.0 } else { -1.0 };
        let scroll = (t * 90.0 * dir) as i32;
        let top = px(150.0);
        let bottom = h - px(110.0);
        let row_h = px(34.0);
        for i in -2i32..60 {
            let y = top + px(i as f32 * 34.0) - scroll.rem_euclid(row_h * 4);
            if y < top || y + px(14.0) > bottom {
                continue;
            }
            let len = px(260.0 + ((i * 97).rem_euclid(13)) as f32 * 70.0);
            p.rect(px(460.0), y, len.min(w - px(600.0)), px(14.0), 0x8e8e93);
        }
        // Sidebar items, one highlighted per second.
        for i in 0..12 {
            let colour = if i == (t as i32) % 12 && f > 0 { accent } else { 0x48484a };
            p.rect(px(140.0), px(160.0 + i as f32 * 46.0), px(260.0), px(28.0), colour);
        }
        // Frame counter.
        let digits = format!("{f:04}");
        for (i, c) in digits.chars().enumerate() {
            p.digit(w - px(560.0) + px(i as f32 * 120.0), px(170.0), px(16.0), c.to_digit(10).unwrap(), 0xffffff);
        }
        // Progress bar and a cursor on a Lissajous path.
        p.rect(px(120.0), h - px(70.0), ((w - px(240.0)) as f32 * t / SECONDS as f32) as i32, px(10.0), accent);
        if f > 0 {
            let cx = w / 2 + (w as f32 * 0.3 * (t * 1.3).sin()) as i32;
            let cy = h / 2 + (h as f32 * 0.3 * (t * 1.9).cos()) as i32;
            p.rect(cx, cy, px(22.0), px(30.0), 0xffffff);
        }
    }
}
