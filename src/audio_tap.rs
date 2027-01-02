//! Non-blocking audio sample tap and adaptive 3-band FFT analyzer for the particle visualizer.

use rodio::Source;
use std::f32::consts::TAU;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const FFT_SIZE: usize = 2048;

struct Ring {
    buf: [f32; FFT_SIZE * 2],
    pos: usize,
    sample_rate: u32,
    at: Option<Instant>,
    epoch: u64,
    write_seq: u64,
}

/// Shared mono ring buffer fed by `TapSource` on the audio thread.
#[derive(Clone)]
pub struct AudioTap {
    inner: Arc<Mutex<Ring>>,
}

impl Default for AudioTap {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioTap {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Ring {
                buf: [0.0; FFT_SIZE * 2],
                pos: 0,
                sample_rate: 44_100,
                at: None,
                epoch: 0,
                write_seq: 0,
            })),
        }
    }

    pub fn bump_epoch(&self) {
        if let Ok(mut ring) = self.inner.lock() {
            ring.epoch = ring.epoch.wrapping_add(1);
        }
    }

    pub fn push_batch(&self, samples: &[f32], sample_rate: u32) {
        if samples.is_empty() {
            return;
        }
        let Ok(mut ring) = self.inner.try_lock() else {
            return;
        };
        ring.sample_rate = sample_rate.max(8_000);
        ring.at = Some(Instant::now());
        let cap = ring.buf.len();
        for &s in samples {
            let p = ring.pos;
            ring.buf[p] = s;
            ring.pos = (p + 1) % cap;
        }
        ring.write_seq = ring.write_seq.wrapping_add(1);
    }

    /// Copies the most recent `FFT_SIZE` samples only when newer audio arrived since `last_seq`.
    /// Returns `Some((sample_rate, epoch, write_seq, updated))` if audio played in the last 250 ms.
    pub fn recent_if_new(&self, last_seq: u64, out: &mut [f32; FFT_SIZE]) -> Option<(u32, u64, u64, bool)> {
        let Ok(ring) = self.inner.lock() else {
            return None;
        };
        if ring.at?.elapsed() > Duration::from_millis(250) {
            return None;
        }
        let seq = ring.write_seq;
        if seq == last_seq {
            return Some((ring.sample_rate, ring.epoch, seq, false));
        }
        let cap = ring.buf.len();
        let pos = ring.pos;
        let start = (pos + cap - FFT_SIZE) % cap;
        if start + FFT_SIZE <= cap {
            out.copy_from_slice(&ring.buf[start..start + FFT_SIZE]);
        } else {
            let first = cap - start;
            out[..first].copy_from_slice(&ring.buf[start..]);
            out[first..].copy_from_slice(&ring.buf[..FFT_SIZE - first]);
        }
        Some((ring.sample_rate, ring.epoch, seq, true))
    }

    /// Returns the most recent `FFT_SIZE` samples, sample rate, and epoch if audio played in the last 250 ms.
    #[allow(dead_code)]
    pub fn recent(&self, out: &mut [f32; FFT_SIZE]) -> Option<(u32, u64)> {
        let (sr, epoch, _, _) = self.recent_if_new(u64::MAX, out)?;
        Some((sr, epoch))
    }
}

/// Transparent `rodio::Source` wrapper that copies mono-downmixed samples into `AudioTap`.
pub struct TapSource<S> {
    inner: S,
    tap: AudioTap,
    channels: usize,
    sample_rate: u32,
    chan_idx: usize,
    chan_sum: f32,
    batch: [f32; 256],
    batch_len: usize,
}

impl<S> TapSource<S>
where
    S: Source<Item = f32>,
{
    pub fn new(inner: S, tap: AudioTap) -> Self {
        let channels = usize::from(inner.channels().get()).max(1);
        let sample_rate = inner.sample_rate().get();
        Self {
            inner,
            tap,
            channels,
            sample_rate,
            chan_idx: 0,
            chan_sum: 0.0,
            batch: [0.0; 256],
            batch_len: 0,
        }
    }

    #[inline]
    fn flush_batch(&mut self) {
        if self.batch_len > 0 {
            self.tap
                .push_batch(&self.batch[..self.batch_len], self.sample_rate);
            self.batch_len = 0;
        }
    }
}

impl<S> Iterator for TapSource<S>
where
    S: Source<Item = f32>,
{
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        let sample = self.inner.next()?;
        self.chan_sum += sample;
        self.chan_idx += 1;
        if self.chan_idx >= self.channels {
            let mono = self.chan_sum / self.channels as f32;
            self.chan_sum = 0.0;
            self.chan_idx = 0;
            self.batch[self.batch_len] = mono;
            self.batch_len += 1;
            if self.batch_len == self.batch.len() {
                self.flush_batch();
            }
        }
        Some(sample)
    }
}

impl<S> Source for TapSource<S>
where
    S: Source<Item = f32>,
{
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> std::num::NonZero<u16> {
        self.inner.channels()
    }

    fn sample_rate(&self) -> std::num::NonZero<u32> {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.chan_idx = 0;
        self.chan_sum = 0.0;
        self.batch_len = 0;
        self.inner.try_seek(pos)
    }
}

#[cfg(windows)]
pub mod loopback {
    //! Per-process WASAPI loopback capture on Windows so external audio processes (Spotify Soloist)
    //! feed the same `AudioTap` without touching the playback pipeline.

    use super::AudioTap;
    use anyhow::{Context, Result};
    use std::mem::{ManuallyDrop, size_of};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;
    use windows::Win32::Foundation::{CloseHandle, E_NOINTERFACE, HANDLE, S_OK, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
        AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
        IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Vtbl,
        IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        WAVEFORMATEX, eConsole, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows::Win32::System::Com::{
        BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize, IAgileObject,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
    use windows::Win32::System::Variant::VT_BLOB;
    use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

    pub struct Loopback {
        stop: Arc<AtomicBool>,
        inv_gain: Arc<AtomicU32>,
        vol_epoch: Arc<AtomicU32>,
        last_pct: std::cell::Cell<u8>,
        last_slider_bits: std::cell::Cell<u32>,
        tap: AudioTap,
        thread: Option<JoinHandle<()>>,
    }

    impl Loopback {
        pub fn start(pid: u32, tap: AudioTap, volume_pct: u8, slider: f32) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let inv_gain = Arc::new(AtomicU32::new(gain_from_percent(volume_pct).to_bits()));
            let vol_epoch = Arc::new(AtomicU32::new(1));
            let stop_c = stop.clone();
            let gain_c = inv_gain.clone();
            let epoch_c = vol_epoch.clone();
            let tap_c = tap.clone();
            let thread = std::thread::Builder::new()
                .name("soloist-loopback".into())
                .spawn(move || {
                    if let Err(e) = run_capture(pid, tap_c, stop_c, gain_c, epoch_c) {
                        eprintln!("Soloist loopback stopped: {e:#}");
                    }
                })
                .ok();
            Self {
                stop,
                inv_gain,
                vol_epoch,
                last_pct: std::cell::Cell::new(volume_pct),
                last_slider_bits: std::cell::Cell::new(slider.to_bits()),
                tap,
                thread,
            }
        }

        pub fn set_volume_percent(&self, volume_pct: u8, slider: f32) {
            let pct_changed = self.last_pct.replace(volume_pct) != volume_pct;
            let slider_changed = self.last_slider_bits.replace(slider.to_bits()) != slider.to_bits();
            if pct_changed {
                self.inv_gain
                    .store(gain_from_percent(volume_pct).to_bits(), Ordering::Relaxed);
            }
            if pct_changed || slider_changed {
                self.vol_epoch.fetch_add(1, Ordering::Relaxed);
                self.tap.bump_epoch();
            }
        }
    }

    impl Drop for Loopback {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// Undoes Soloist's volume curve (`-0.5 dB` per percent below 100%, matching `level^3`).
    fn gain_from_percent(pct: u8) -> f32 {
        if pct == 0 {
            return 1.0;
        }
        let atten_db = (100.0 - f32::from(pct.min(100))) * 0.5;
        10.0f32.powf(atten_db / 20.0).min(1000.0)
    }

    #[repr(C)]
    struct CompletionHandler {
        vtable: *const IActivateAudioInterfaceCompletionHandler_Vtbl,
        refs: AtomicU32,
        event: isize,
    }

    impl CompletionHandler {
        const VTABLE: IActivateAudioInterfaceCompletionHandler_Vtbl =
            IActivateAudioInterfaceCompletionHandler_Vtbl {
                base__: IUnknown_Vtbl {
                    QueryInterface: Self::query_interface,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                ActivateCompleted: Self::activate_completed,
            };

        fn new_com(event: HANDLE) -> IActivateAudioInterfaceCompletionHandler {
            let ptr = Box::into_raw(Box::new(Self {
                vtable: &Self::VTABLE,
                refs: AtomicU32::new(1),
                event: event.0 as isize,
            }));
            unsafe { IActivateAudioInterfaceCompletionHandler::from_raw(ptr.cast()) }
        }

        unsafe extern "system" fn query_interface(
            this: *mut core::ffi::c_void,
            riid: *const GUID,
            ppv: *mut *mut core::ffi::c_void,
        ) -> HRESULT {
            if ppv.is_null() || riid.is_null() {
                return E_NOINTERFACE;
            }
            let iid = unsafe { *riid };
            if iid == IUnknown::IID
                || iid == IActivateAudioInterfaceCompletionHandler::IID
                || iid == IAgileObject::IID
            {
                unsafe {
                    *ppv = this;
                }
                unsafe { Self::add_ref(this) };
                S_OK
            } else {
                unsafe {
                    *ppv = std::ptr::null_mut();
                }
                E_NOINTERFACE
            }
        }

        unsafe extern "system" fn add_ref(this: *mut core::ffi::c_void) -> u32 {
            let me = unsafe { &*(this as *const Self) };
            me.refs.fetch_add(1, Ordering::Relaxed) + 1
        }

        unsafe extern "system" fn release(this: *mut core::ffi::c_void) -> u32 {
            let me = unsafe { &*(this as *const Self) };
            let prev = me.refs.fetch_sub(1, Ordering::Release);
            if prev == 1 {
                std::sync::atomic::fence(Ordering::Acquire);
                drop(unsafe { Box::from_raw(this as *mut Self) });
            }
            prev - 1
        }

        unsafe extern "system" fn activate_completed(
            this: *mut core::ffi::c_void,
            _op: *mut core::ffi::c_void,
        ) -> HRESULT {
            let me = unsafe { &*(this as *const Self) };
            unsafe {
                let _ = SetEvent(HANDLE(me.event as *mut core::ffi::c_void));
            }
            S_OK
        }
    }

    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    struct EventGuard(HANDLE);
    impl Drop for EventGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn activate_process_client(pid: u32) -> Result<IAudioClient> {
        let event = unsafe { CreateEventW(None, false, false, None)? };
        let _event_guard = EventGuard(event);

        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        // Wrap in ManuallyDrop because PROPVARIANT's Drop calls PropVariantClear -> CoTaskMemFree
        // on VT_BLOB::pBlobData, which here points to stack-allocated `params`.
        let prop = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: (&raw mut params).cast::<u8>(),
                        },
                    },
                }),
            },
        });

        let handler = CompletionHandler::new_com(event);
        let op = unsafe {
            ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*prop),
                &handler,
            )?
        };
        if unsafe { WaitForSingleObject(event, 2000) } != WAIT_OBJECT_0 {
            anyhow::bail!("timed out activating process loopback");
        }
        let mut hr = windows::core::HRESULT(0);
        let mut unk = None;
        unsafe { op.GetActivateResult(&mut hr, &mut unk)? };
        hr.ok()?;
        let unk = unk.context("missing activated IAudioClient")?;
        Ok(unk.cast()?)
    }

    fn activate_default_render_client() -> Result<(IAudioClient, *mut WAVEFORMATEX)> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mix = client.GetMixFormat()?;
            Ok((client, mix))
        }
    }

    fn run_capture(
        pid: u32,
        tap: AudioTap,
        stop: Arc<AtomicBool>,
        inv_gain: Arc<AtomicU32>,
        vol_epoch: Arc<AtomicU32>,
    ) -> Result<()> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        let _com = ComGuard;

        let event = unsafe { CreateEventW(None, false, false, None)? };
        let _event_guard = EventGuard(event);

        // Prefer per-process loopback so only Soloist audio drives the visualizer; fall back
        // to the default render endpoint on older Windows builds without process loopback.
        let (client, channels, rate, bits, is_float) = match activate_process_client(pid) {
            Ok(client) => {
                let fmt = WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                    nChannels: 2,
                    nSamplesPerSec: 44_100,
                    nAvgBytesPerSec: 44_100 * 8,
                    nBlockAlign: 8,
                    wBitsPerSample: 32,
                    cbSize: 0,
                };
                unsafe {
                    client
                        .Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            200_000,
                            0,
                            &fmt,
                            None,
                        )
                        .or_else(|_| {
                            client.Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                AUDCLNT_STREAMFLAGS_LOOPBACK
                                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                                200_000,
                                0,
                                &fmt,
                                None,
                            )
                        })?;
                    client.SetEventHandle(event)?;
                }
                (client, 2usize, 44_100u32, 32u16, true)
            }
            Err(_) => {
                let (client, mix) = activate_default_render_client()?;
                let fmt = unsafe { *mix };
                let is_float = fmt.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
                    || (fmt.wFormatTag == WAVE_FORMAT_EXTENSIBLE && fmt.wBitsPerSample == 32);
                unsafe {
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        200_000,
                        0,
                        mix,
                        None,
                    )?;
                    CoTaskMemFree(Some(mix.cast()));
                    client.SetEventHandle(event)?;
                }
                (
                    client,
                    (fmt.nChannels as usize).max(1),
                    fmt.nSamplesPerSec.max(8_000),
                    fmt.wBitsPerSample,
                    is_float,
                )
            }
        };

        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        unsafe { client.Start()? };

        let mut mono = Vec::with_capacity(2048);
        let mut trim = 1.0f32;
        let mut seen_epoch = vol_epoch.load(Ordering::Relaxed);
        let mut settle_until = std::time::Instant::now() + Duration::from_millis(1200);
        const TARGET_PEAK: f32 = 0.55;
        while !stop.load(Ordering::Relaxed) {
            unsafe {
                let _ = WaitForSingleObject(event, 40);
            }
            let ep = vol_epoch.load(Ordering::Relaxed);
            if ep != seen_epoch {
                seen_epoch = ep;
                settle_until = std::time::Instant::now() + Duration::from_millis(1200);
            }
            loop {
                let packet_frames = unsafe { capture.GetNextPacketSize()? };
                if packet_frames == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                unsafe {
                    capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                }
                mono.clear();
                let silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data.is_null();
                if !silent && frames > 0 {
                    let base = f32::from_bits(inv_gain.load(Ordering::Relaxed));
                    let gain = (base * trim).clamp(0.1, 2000.0);
                    let total = frames as usize * channels;
                    let mut raw_peak = 0.0f32;
                    if is_float && bits == 32 {
                        let slice =
                            unsafe { std::slice::from_raw_parts(data.cast::<f32>(), total) };
                        for frame in slice.chunks_exact(channels) {
                            let raw = frame.iter().sum::<f32>() / channels as f32;
                            raw_peak = raw_peak.max(raw.abs());
                            mono.push((raw * gain).clamp(-2.0, 2.0));
                        }
                    } else if bits == 16 && (is_float || bits == 16) {
                        let _ = WAVE_FORMAT_PCM;
                        let slice =
                            unsafe { std::slice::from_raw_parts(data.cast::<i16>(), total) };
                        for frame in slice.chunks_exact(channels) {
                            let sum: f32 = frame.iter().map(|&v| v as f32 / 32768.0).sum();
                            let raw = sum / channels as f32;
                            raw_peak = raw_peak.max(raw.abs());
                            mono.push((raw * gain).clamp(-2.0, 2.0));
                        }
                    }
                    if raw_peak > 2e-6 && !mono.is_empty() {
                        let post_peak = raw_peak * gain;
                        let ratio = (TARGET_PEAK / post_peak.max(1e-6)).clamp(0.2, 5.0);
                        let settling = std::time::Instant::now() <= settle_until;
                        if settling {
                            let alpha = if post_peak < TARGET_PEAK { 0.18 } else { 0.35 };
                            trim = (trim * (1.0 + (ratio - 1.0) * alpha)).clamp(0.05, 500.0);
                        } else if post_peak > 0.98 {
                            trim = (trim * 0.85).clamp(0.05, 500.0);
                        } else if post_peak < 0.12 {
                            trim = (trim * 1.01).clamp(0.05, 500.0);
                        }
                        tap.push_batch(&mono, rate);
                    }
                }
                unsafe {
                    capture.ReleaseBuffer(frames)?;
                }
            }
        }
        unsafe {
            let _ = client.Stop();
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn loopback_capture_starts_and_stops_cleanly() {
            let tap = AudioTap::new();
            let lb = Loopback::start(std::process::id(), tap, 64, 0.5);
            std::thread::sleep(std::time::Duration::from_millis(250));
            lb.set_volume_percent(80, 0.8);
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(lb);
        }

        #[test]
        fn soloist_percent_inverse_matches_cubic_slider() {
            assert!((gain_from_percent(100) - 1.0).abs() < 1e-4);
            // At slider = 0.5, Soloist percent = 64 (-18 dB), inverse ~ 7.94 (1 / 0.5^3 = 8.0).
            assert!((gain_from_percent(64) - 7.943).abs() < 0.05);
            // At slider = 0.2, Soloist percent = 16 (-42 dB), inverse ~ 125.89 (1 / 0.2^3 = 125).
            assert!((gain_from_percent(16) - 125.89).abs() < 0.5);
        }
    }
}

const BANDS: [(f32, f32); 3] = [(30.0, 150.0), (250.0, 2500.0), (5000.0, 14000.0)];
const MEMORY: [f32; 3] = [1.0, 3.0, 1.0];
const MIN_SPAN: f32 = 6.0;
const SILENT: [f32; 3] = [-70.0, -80.0, -95.0];

fn per_frame(rate: f32, dt: f32) -> f32 {
    1.0 - (1.0 - rate).powf(dt * 60.0)
}

/// Adaptive 3-band audio analyzer matching `docs/notes/particle-visualizer/src/visualizer.rs`.
pub struct Analyzer {
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    samples: [f32; FFT_SIZE],
    re: [f32; FFT_SIZE],
    im: [f32; FFT_SIZE],
    window: [f32; FFT_SIZE],
    smoothed: [f32; FFT_SIZE / 2],
    range: [Option<(f32, f32)>; 3],
    last_epoch: u64,
    last_write_seq: u64,
    last_target: (f32, f32, f32),
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl Analyzer {
    pub fn new() -> Self {
        let mut window = [0.0f32; FFT_SIZE];
        let n = FFT_SIZE as f32;
        for (i, w) in window.iter_mut().enumerate() {
            let x = TAU * i as f32 / n;
            *w = 0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos();
        }
        Self {
            bass: 0.0,
            mid: 0.0,
            treble: 0.0,
            samples: [0.0; FFT_SIZE],
            re: [0.0; FFT_SIZE],
            im: [0.0; FFT_SIZE],
            window,
            smoothed: [0.0; FFT_SIZE / 2],
            range: [None; 3],
            last_epoch: 0,
            last_write_seq: 0,
            last_target: (0.0, 0.0, 0.0),
        }
    }

    pub fn update(&mut self, tap: Option<&AudioTap>, dt: f32, t: f32) {
        let (bass, mid, treble) = if let Some((sr, epoch, seq, updated)) =
            tap.and_then(|tap| tap.recent_if_new(self.last_write_seq, &mut self.samples))
        {
            if epoch != self.last_epoch {
                self.last_epoch = epoch;
                self.range = [None; 3];
            }
            if !updated {
                self.last_target
            } else {
                self.last_write_seq = seq;
                for i in 0..FFT_SIZE {
                    self.re[i] = self.samples[i] * self.window[i];
                    self.im[i] = 0.0;
                }
                fft_in_place(&mut self.re, &mut self.im);
                let smoothing = 0.72f32.powf(dt * 60.0);
                for k in 0..(FFT_SIZE / 2) {
                    let mag =
                        (self.re[k] * self.re[k] + self.im[k] * self.im[k]).sqrt() / FFT_SIZE as f32;
                    self.smoothed[k] = smoothing * self.smoothed[k] + (1.0 - smoothing) * mag;
                }
                let mut v = [0.0f32; 3];
                for i in 0..3 {
                    let db = band_db(&self.smoothed, BANDS[i].0, BANDS[i].1, sr);
                    let (lo, hi) = self.range[i].get_or_insert((db - MIN_SPAN, db));
                    let k = 1.0 - (-dt / MEMORY[i]).exp();
                    *hi = if db > *hi { db } else { *hi + (db - *hi) * k };
                    *lo = if db < *lo { db } else { *lo + (db - *lo) * k };
                    let place = ((db - *lo) / (*hi - *lo).max(MIN_SPAN)).clamp(0.0, 1.0);
                    v[i] = place * ((db - SILENT[i]) / 20.0).clamp(0.0, 1.0);
                }
                let target = (v[0], v[1], v[2]);
                self.last_target = target;
                target
            }
        } else {
            self.last_write_seq = 0;
            let beat = (0.5 + 0.5 * (t * 2.4).sin()).powf(3.0);
            (
                0.16 + beat * 0.38,
                0.20 + 0.16 * (t * 1.3 + 1.0).sin(),
                0.14 + 0.12 * (t * 3.7 + 2.0).sin(),
            )
        };
        self.bass += (bass - self.bass) * per_frame(if bass > self.bass { 0.55 } else { 0.12 }, dt);
        self.mid += (mid - self.mid) * per_frame(if mid > self.mid { 0.20 } else { 0.05 }, dt);
        self.treble +=
            (treble - self.treble) * per_frame(if treble > self.treble { 0.50 } else { 0.12 }, dt);
    }
}

fn band_db(smoothed: &[f32], lo_hz: f32, hi_hz: f32, rate: u32) -> f32 {
    let per_bin = rate as f32 / FFT_SIZE as f32;
    let a = ((lo_hz / per_bin).floor() as usize).max(1);
    let b = ((hi_hz / per_bin).ceil() as usize).min(smoothed.len() - 1);
    let power = smoothed[a..=b].iter().map(|m| m * m).sum::<f32>() / (b - a + 1) as f32;
    10.0 * power.max(1e-24).log10()
}

/// In-place radix-2 Cooley-Tukey FFT (`re.len()` must be a power of two).
fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let ang = -TAU / len as f32;
        let (w_sin, w_cos) = ang.sin_cos();
        for start in (0..n).step_by(len) {
            let mut wr = 1.0f32;
            let mut wi = 0.0f32;
            for k in 0..half {
                let u_idx = start + k;
                let v_idx = u_idx + half;
                let tr = re[v_idx] * wr - im[v_idx] * wi;
                let ti = re[v_idx] * wi + im[v_idx] * wr;
                re[v_idx] = re[u_idx] - tr;
                im[v_idx] = im[u_idx] - ti;
                re[u_idx] += tr;
                im[u_idx] += ti;
                let next_wr = wr * w_cos - wi * w_sin;
                wi = wr * w_sin + wi * w_cos;
                wr = next_wr;
            }
        }
        len <<= 1;
    }
}

/// Logarithmic spectrum for the Stereo 98 VFD/LED analyzer display.
pub fn stereo_spectrum(tap: &AudioTap) -> [f32; 24] {
    let mut samples = [0.0; FFT_SIZE];
    let Some((rate, _)) = tap.recent(&mut samples) else { return [0.0; 24] };
    let mut re = [0.0; FFT_SIZE];
    let mut im = [0.0; FFT_SIZE];
    for (i, value) in samples.iter().enumerate() {
        re[i] = value * (0.5 - 0.5 * (TAU * i as f32 / FFT_SIZE as f32).cos());
    }
    fft_in_place(&mut re, &mut im);
    let mut result = [0.0; 24];
    let step = rate as f32 / FFT_SIZE as f32;
    for (index, value) in result.iter_mut().enumerate() {
        let lo = 45.0 * (16000.0_f32 / 45.0).powf(index as f32 / 24.0);
        let hi = 45.0 * (16000.0_f32 / 45.0).powf((index + 1) as f32 / 24.0);
        let start = ((lo / step) as usize).clamp(1, FFT_SIZE / 2 - 1);
        let end = ((hi / step).ceil() as usize).clamp(start + 1, FFT_SIZE / 2);
        let magnitude = (start..end).map(|k| re[k].hypot(im[k])).fold(0.0_f32, f32::max) / FFT_SIZE as f32;
        *value = ((20.0 * magnitude.max(1e-8).log10() + 65.0) / 55.0).clamp(0.0, 1.0);
    }
    result
}

#[cfg(test)]
#[test]
fn stereo_spectrum_detects_a_tone_and_silence() {
    let tap = AudioTap::new();
    assert_eq!(stereo_spectrum(&tap), [0.0; 24]);
    let rate = 44_100;
    let samples: Vec<f32> = (0..FFT_SIZE)
        .map(|i| (TAU * 1000.0 * i as f32 / rate as f32).sin() * 0.5)
        .collect();
    tap.push_batch(&samples, rate);
    let bands = stereo_spectrum(&tap);
    let peak = bands.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
    assert!((11..=14).contains(&peak.0), "peak band {}", peak.0);
    assert!(*peak.1 > 0.5);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_detects_bass_mid_and_treble_tones() {
        let tap = AudioTap::new();
        let mut analyzer = Analyzer::new();
        let sr = 44_100.0;
        let mut buf = [0.0f32; FFT_SIZE];

        // 80 Hz tone -> bass dominates
        for (i, s) in buf.iter_mut().enumerate() {
            *s = (TAU * 80.0 * i as f32 / sr).sin();
        }
        tap.push_batch(&buf, sr as u32);
        for _ in 0..10 {
            analyzer.update(Some(&tap), 1.0 / 45.0, 0.0);
        }
        assert!(analyzer.bass > analyzer.mid && analyzer.bass > analyzer.treble);

        // 1000 Hz tone -> mid dominates
        let mut analyzer = Analyzer::new();
        for (i, s) in buf.iter_mut().enumerate() {
            *s = (TAU * 1000.0 * i as f32 / sr).sin();
        }
        tap.push_batch(&buf, sr as u32);
        for _ in 0..10 {
            analyzer.update(Some(&tap), 1.0 / 45.0, 0.0);
        }
        assert!(analyzer.mid > analyzer.bass && analyzer.mid > analyzer.treble);

        // 6000 Hz tone -> treble dominates
        let mut analyzer = Analyzer::new();
        for (i, s) in buf.iter_mut().enumerate() {
            *s = (TAU * 6000.0 * i as f32 / sr).sin();
        }
        tap.push_batch(&buf, sr as u32);
        for _ in 0..10 {
            analyzer.update(Some(&tap), 1.0 / 45.0, 0.0);
        }
        assert!(analyzer.treble > analyzer.bass && analyzer.treble > analyzer.mid);
    }

    #[test]
    fn recent_if_new_skips_unchanged_batches() {
        let tap = AudioTap::new();
        let mut buf = [0.0f32; FFT_SIZE];
        assert!(tap.recent_if_new(0, &mut buf).is_none());

        let samples = [0.25f32; 64];
        tap.push_batch(&samples, 48_000);
        let (sr, _, seq1, updated1) = tap.recent_if_new(0, &mut buf).unwrap();
        assert_eq!(sr, 48_000);
        assert!(updated1);
        assert!(seq1 > 0);

        let mut unchanged = [9.0f32; FFT_SIZE];
        let (_, _, seq2, updated2) = tap.recent_if_new(seq1, &mut unchanged).unwrap();
        assert!(!updated2);
        assert_eq!(seq2, seq1);
        assert_eq!(unchanged[0], 9.0, "buffer must not be copied when unchanged");

        tap.push_batch(&samples, 48_000);
        let (_, _, seq3, updated3) = tap.recent_if_new(seq1, &mut unchanged).unwrap();
        assert!(updated3);
        assert_ne!(seq3, seq1);
        assert_eq!(unchanged[FFT_SIZE - 1], 0.25);
    }
}
