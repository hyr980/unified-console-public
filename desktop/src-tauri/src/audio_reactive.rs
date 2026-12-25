//! Windows WASAPI Loopback 系统音频频谱采集（零外部依赖）。
//!
//! 并行读取当前启用的系统输出设备（Loopback），不碰麦克风、不录音、不落盘；
//! 提取 24 段对数频带 + bass/mid/high/level 能量，以 ~30fps 推送事件给前端点阵背景。
//! 关闭开关后停止采集并释放 COM 对象。

use serde::Serialize;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tauri::{AppHandle, Emitter};

pub const BAND_COUNT: usize = 24;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioSpectrumFrame {
    pub active: bool,
    pub level: f32,
    pub bass: f32,
    pub mid: f32,
    pub high: f32,
    pub bands: [f32; BAND_COUNT],
}

impl Default for AudioSpectrumFrame {
    fn default() -> Self {
        Self {
            active: false,
            level: 0.0,
            bass: 0.0,
            mid: 0.0,
            high: 0.0,
            bands: [0.0; BAND_COUNT],
        }
    }
}

pub struct AudioReactiveState {
    running: Arc<AtomicBool>,
    latest: Arc<Mutex<AudioSpectrumFrame>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AudioReactiveState {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            latest: Arc::new(Mutex::new(AudioSpectrumFrame::default())),
            worker: Mutex::new(None),
        }
    }

    pub fn latest_frame(&self) -> AudioSpectrumFrame {
        self.latest.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn set_enabled(&self, app: &AppHandle, enabled: bool) -> Result<bool, String> {
        let mut guard = self.worker.lock().map_err(|e| e.to_string())?;
        if !enabled {
            self.running.store(false, Ordering::SeqCst);
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
            let zero = AudioSpectrumFrame::default();
            if let Ok(mut f) = self.latest.lock() {
                *f = zero.clone();
            }
            let _ = app.emit_to("main", "uc-audio-spectrum", &zero);
            return Ok(false);
        }

        // 若旧线程已退出则清理句柄；若仍在运行直接返回 true
        if let Some(ref handle) = *guard {
            if !handle.is_finished() && self.running.load(Ordering::SeqCst) {
                return Ok(true);
            }
        }
        if let Some(handle) = guard.take() {
            let _ = handle.join();
        }

        #[cfg(target_os = "windows")]
        {
            self.running.store(true, Ordering::SeqCst);
            let running = self.running.clone();
            let latest = self.latest.clone();
            let app_handle = app.clone();
            let handle = std::thread::Builder::new()
                .name("uc-wasapi-loopback".into())
                .spawn(move || {
                    win_loopback::run_capture_loop(running, latest, app_handle);
                })
                .map_err(|e| format!("启动音频响应线程失败：{e}"))?;
            *guard = Some(handle);
            Ok(true)
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = app;
            Ok(false)
        }
    }

    /// 只置退出标志，**不等线程收尾**。
    ///
    /// ⚠️ 2026-12-11 复审（L3）：`CloseRequested` 跑在 UI 线程，原来这里同步 `join()`。
    /// 采集线程每 33ms 转一圈，正常情况是瞬时的；但声卡驱动的 WASAPI COM 调用
    /// （`IAudioClient::Stop`、设备枚举）卡住时，主线程会跟着一起卡死，窗口关不掉。
    #[allow(dead_code)]
    pub fn signal_stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// 置标志 + **后台** join：交给退出流程用，别让退出路径等线程收尾。
    pub fn stop_detached(&self) {
        self.running.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(handle) = guard.take() {
                std::thread::spawn(move || {
                    let _ = handle.join();
                });
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod win_loopback {
    use super::{AudioSpectrumFrame, BAND_COUNT};
    use std::f32::consts::PI;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };
    use std::time::{Duration, Instant};
    use tauri::{AppHandle, Emitter};

    const FFT_N: usize = 512;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xBCDE0395,
        data2: 0xE52F,
        data3: 0x467C,
        data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    };
    const IID_IMM_DEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xA95664D2,
        data2: 0x9614,
        data3: 0x4F35,
        data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
    };
    const IID_IAUDIO_CLIENT: Guid = Guid {
        data1: 0x1CB9AD4C,
        data2: 0xDBFA,
        data3: 0x4C32,
        data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
    };
    const IID_IAUDIO_CAPTURE_CLIENT: Guid = Guid {
        data1: 0xC8ADBD64,
        data2: 0xE71E,
        data3: 0x48A0,
        data4: [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
    };
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: Guid = Guid {
        data1: 0x00000003,
        data2: 0x0000,
        data3: 0x0010,
        data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    };
    const KSDATAFORMAT_SUBTYPE_PCM: Guid = Guid {
        data1: 0x00000001,
        data2: 0x0000,
        data3: 0x0010,
        data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    };

    const COINIT_MULTITHREADED: u32 = 0x0;
    const CLSCTX_ALL: u32 = 0x17;
    const E_RENDER: u32 = 0;
    const DEVICE_STATE_ACTIVE: u32 = 1;
    const AUDCLNT_SHAREMODE_SHARED: u32 = 0;
    const AUDCLNT_STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
    const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x2;
    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

    #[repr(C, packed)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct WaveFormatEx {
        w_format_tag: u16,
        n_channels: u16,
        n_samples_per_sec: u32,
        n_avg_bytes_per_sec: u32,
        n_block_align: u16,
        w_bits_per_sample: u16,
        cb_size: u16,
    }

    #[repr(C, packed)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct WaveFormatExtensible {
        format: WaveFormatEx,
        w_valid_bits_per_sample: u16,
        dw_channel_mask: u32,
        sub_format: Guid,
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
        fn CoTaskMemFree(pv: *mut c_void);
    }

    #[inline]
    unsafe fn vtable_fn(obj: *mut c_void, index: usize) -> *const c_void {
        let vtbl = *(obj as *const *const *const c_void);
        *vtbl.add(index)
    }

    #[inline]
    unsafe fn com_release(obj: *mut c_void) {
        if !obj.is_null() {
            let f: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(vtable_fn(obj, 2));
            f(obj);
        }
    }

    #[derive(Clone, Copy)]
    enum SampleFormat {
        F32,
        I16,
        I24,
        I32,
    }

    struct ComSession {
        audio_client: *mut c_void,
        capture_client: *mut c_void,
        sample_rate: u32,
        channels: usize,
        format: SampleFormat,
    }

    impl Drop for ComSession {
        fn drop(&mut self) {
            unsafe {
                if !self.audio_client.is_null() {
                    let stop_fn: extern "system" fn(*mut c_void) -> i32 =
                        std::mem::transmute(vtable_fn(self.audio_client, 11));
                    let _ = stop_fn(self.audio_client);
                }
                com_release(self.capture_client);
                com_release(self.audio_client);
            }
        }
    }

    // Own the enumerator, collection and per-device reference on the capture
    // thread so refreshes and failure paths release all COM references.
    struct ComRef(*mut c_void);

    impl Drop for ComRef {
        fn drop(&mut self) {
            unsafe { com_release(self.0) }
        }
    }

    unsafe fn render_devices() -> Option<Vec<(Vec<u16>, ComRef)>> {
        let mut ptr_enum = ptr::null_mut();
        let hr = CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            ptr::null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut ptr_enum,
        );
        if hr < 0 || ptr_enum.is_null() {
            return None;
        }
        let en = ComRef(ptr_enum);
        let enumerate: extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(vtable_fn(en.0, 3));
        let mut ptr_collection = ptr::null_mut();
        if enumerate(en.0, E_RENDER, DEVICE_STATE_ACTIVE, &mut ptr_collection) < 0
            || ptr_collection.is_null()
        {
            return None;
        }
        let collection = ComRef(ptr_collection);
        let count_fn: extern "system" fn(*mut c_void, *mut u32) -> i32 =
            std::mem::transmute(vtable_fn(collection.0, 3));
        let item: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(vtable_fn(collection.0, 4));
        let mut count = 0;
        if count_fn(collection.0, &mut count) < 0 {
            return None;
        }
        let mut devices = Vec::with_capacity(count as usize);
        for i in 0..count {
            let mut raw = ptr::null_mut();
            if item(collection.0, i, &mut raw) < 0 || raw.is_null() {
                continue;
            }
            let device = ComRef(raw);
            let get_id: extern "system" fn(*mut c_void, *mut *mut u16) -> i32 =
                std::mem::transmute(vtable_fn(device.0, 5));
            let mut id = ptr::null_mut();
            let result = get_id(device.0, &mut id);
            if id.is_null() {
                continue;
            }
            if result >= 0 {
                let mut len = 0;
                while *id.add(len) != 0 {
                    len += 1;
                }
                devices.push((std::slice::from_raw_parts(id, len).to_vec(), device));
            }
            CoTaskMemFree(id.cast());
        }
        Some(devices)
    }

    unsafe fn open_loopback_session(device: *mut c_void) -> Option<ComSession> {
        let mut audio_client: *mut c_void = ptr::null_mut();
        let activate: extern "system" fn(
            *mut c_void,
            *const Guid,
            u32,
            *mut c_void,
            *mut *mut c_void,
        ) -> i32 = std::mem::transmute(vtable_fn(device, 3));
        let hr = activate(
            device,
            &IID_IAUDIO_CLIENT,
            CLSCTX_ALL,
            ptr::null_mut(),
            &mut audio_client,
        );
        if hr < 0 || audio_client.is_null() {
            return None;
        }

        let mut mix_fmt_ptr: *mut WaveFormatEx = ptr::null_mut();
        let get_mix_format: extern "system" fn(*mut c_void, *mut *mut WaveFormatEx) -> i32 =
            std::mem::transmute(vtable_fn(audio_client, 8));
        let hr = get_mix_format(audio_client, &mut mix_fmt_ptr);
        if hr < 0 || mix_fmt_ptr.is_null() {
            com_release(audio_client);
            return None;
        }

        let wfx = *mix_fmt_ptr;
        let tag = wfx.w_format_tag;
        let bits = wfx.w_bits_per_sample;
        let channels = (wfx.n_channels as usize).max(1);
        let sample_rate = wfx.n_samples_per_sec.max(8000);

        let subtype = if tag == WAVE_FORMAT_EXTENSIBLE && wfx.cb_size >= 22 {
            Some((*(mix_fmt_ptr as *const WaveFormatExtensible)).sub_format)
        } else {
            None
        };
        let float =
            tag == WAVE_FORMAT_IEEE_FLOAT || subtype == Some(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
        let pcm = tag == WAVE_FORMAT_PCM || subtype == Some(KSDATAFORMAT_SUBTYPE_PCM);
        let sample_fmt = match (float, pcm, bits) {
            (true, _, 32) => Some(SampleFormat::F32),
            (_, true, 16) => Some(SampleFormat::I16),
            (_, true, 24) => Some(SampleFormat::I24),
            (_, true, 32) => Some(SampleFormat::I32),
            _ => None,
        };
        let sample_fmt = sample_fmt
            .filter(|_| usize::from(wfx.n_block_align) == channels * usize::from(bits / 8));
        let Some(format) = sample_fmt else {
            CoTaskMemFree(mix_fmt_ptr as *mut c_void);
            com_release(audio_client);
            return None;
        };

        let initialize: extern "system" fn(
            *mut c_void,
            u32,
            u32,
            i64,
            i64,
            *const WaveFormatEx,
            *const Guid,
        ) -> i32 = std::mem::transmute(vtable_fn(audio_client, 3));
        // 100ms 共享环形缓冲（单位 100ns）
        let hr = initialize(
            audio_client,
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            1_000_000,
            0,
            mix_fmt_ptr,
            ptr::null(),
        );
        CoTaskMemFree(mix_fmt_ptr as *mut c_void);
        if hr < 0 {
            com_release(audio_client);
            return None;
        }

        let mut capture_client: *mut c_void = ptr::null_mut();
        let get_service: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
            std::mem::transmute(vtable_fn(audio_client, 14));
        let hr = get_service(
            audio_client,
            &IID_IAUDIO_CAPTURE_CLIENT,
            &mut capture_client,
        );
        if hr < 0 || capture_client.is_null() {
            com_release(audio_client);
            return None;
        }

        let start_fn: extern "system" fn(*mut c_void) -> i32 =
            std::mem::transmute(vtable_fn(audio_client, 10));
        if start_fn(audio_client) < 0 {
            com_release(capture_client);
            com_release(audio_client);
            return None;
        }

        Some(ComSession {
            audio_client,
            capture_client,
            sample_rate,
            channels,
            format,
        })
    }

    struct SpectrumAnalyzer {
        ring: [f32; FFT_N],
        write_pos: usize,
        hann: [f32; FFT_N],
        smooth_bands: [f32; BAND_COUNT],
        gain_env: f32,
        last_sound_at: Instant,
        was_active: bool,
    }

    impl SpectrumAnalyzer {
        fn new() -> Self {
            let mut hann = [0.0f32; FFT_N];
            for (i, w) in hann.iter_mut().enumerate() {
                *w = 0.5 * (1.0 - (2.0 * PI * (i as f32) / ((FFT_N - 1) as f32)).cos());
            }
            Self {
                ring: [0.0; FFT_N],
                write_pos: 0,
                hann,
                smooth_bands: [0.0; BAND_COUNT],
                gain_env: 0.08,
                last_sound_at: Instant::now() - Duration::from_secs(5),
                was_active: false,
            }
        }

        #[inline]
        fn push_sample(&mut self, s: f32) {
            self.ring[self.write_pos] = s;
            self.write_pos = (self.write_pos + 1) & (FFT_N - 1);
        }

        fn push_silence(&mut self, count: usize) {
            let n = count.min(FFT_N);
            for _ in 0..n {
                self.push_sample(0.0);
            }
        }

        fn analyze(&mut self, sample_rate: u32) -> Option<AudioSpectrumFrame> {
            let mut re = [0.0f32; FFT_N];
            let mut im = [0.0f32; FFT_N];
            let mut sum_sq = 0.0f32;
            for i in 0..FFT_N {
                let s = self.ring[(self.write_pos + i) & (FFT_N - 1)];
                sum_sq += s * s;
                re[i] = s * self.hann[i];
            }
            let rms = (sum_sq / FFT_N as f32).sqrt();
            let now = Instant::now();
            if rms > 0.0018 {
                self.last_sound_at = now;
            }
            let silent_for = now.saturating_duration_since(self.last_sound_at);
            let is_silent = silent_for > Duration::from_millis(1400);

            let mut raw_bands = [0.0f32; BAND_COUNT];
            if !is_silent && rms > 0.0008 {
                fft_radix2(&mut re, &mut im);
                // 24 段对数频带：45Hz ~ 13.5kHz
                let min_hz = 45.0f32;
                let max_hz = 13_500.0f32;
                let ratio = (max_hz / min_hz).powf(1.0 / BAND_COUNT as f32);
                let bin_hz = sample_rate as f32 / FFT_N as f32;
                let half = FFT_N / 2;

                let mut frame_peak = 0.0f32;
                for b in 0..BAND_COUNT {
                    let f0 = min_hz * ratio.powi(b as i32);
                    let f1 = f0 * ratio;
                    if f0 > sample_rate as f32 * 0.45 {
                        continue;
                    }
                    let i0 = ((f0 / bin_hz).floor() as usize).clamp(1, half - 1);
                    let i1 = ((f1 / bin_hz).ceil() as usize).clamp(i0 + 1, half);
                    let mut acc = 0.0f32;
                    for k in i0..i1 {
                        acc += (re[k] * re[k] + im[k] * im[k]).sqrt();
                    }
                    let avg = acc / ((i1 - i0) as f32) / (FFT_N as f32 * 0.25);
                    // 轻微高频补偿，让中高频细节清晰而低频不过曝
                    let tilt = 0.85 + 0.65 * (b as f32 / (BAND_COUNT - 1) as f32);
                    let v = avg * tilt;
                    if v > frame_peak {
                        frame_peak = v;
                    }
                    raw_bands[b] = v;
                }

                // 慢速自动增益：小音量和大音量都能呈现舒适幅度
                let target_env = frame_peak.max(0.035);
                if target_env > self.gain_env {
                    self.gain_env += (target_env - self.gain_env) * 0.16;
                } else {
                    self.gain_env += (target_env - self.gain_env) * 0.018;
                }
                let inv = 1.0 / self.gain_env.max(0.035);
                for v in &mut raw_bands {
                    // 轻微压缩曲线，低能量更柔和、高能量不爆表
                    *v = (*v * inv).clamp(0.0, 1.0).powf(0.78);
                }
            }

            // 平滑攻击/释放包络
            let mut max_smooth = 0.0f32;
            for b in 0..BAND_COUNT {
                let target = raw_bands[b];
                let cur = self.smooth_bands[b];
                let alpha = if target > cur { 0.52 } else { 0.18 };
                let next = cur + (target - cur) * alpha;
                let clean = if next < 0.003 { 0.0 } else { next };
                self.smooth_bands[b] = clean;
                if clean > max_smooth {
                    max_smooth = clean;
                }
            }

            let active = !is_silent || max_smooth > 0.008;
            if !active && !self.was_active {
                // 持续静音期间不发冗余事件，彻底省电
                return None;
            }
            self.was_active = active;

            let bass = mean(&self.smooth_bands[0..5]);
            let mid = mean(&self.smooth_bands[5..14]);
            let high = mean(&self.smooth_bands[14..BAND_COUNT]);
            let level = (bass * 0.45 + mid * 0.35 + high * 0.20).clamp(0.0, 1.0);

            Some(AudioSpectrumFrame {
                active,
                level,
                bass,
                mid,
                high,
                bands: self.smooth_bands,
            })
        }
    }

    #[inline]
    fn mean(slice: &[f32]) -> f32 {
        if slice.is_empty() {
            return 0.0;
        }
        let sum: f32 = slice.iter().sum();
        (sum / slice.len() as f32).clamp(0.0, 1.0)
    }

    /// 512 点原地基-2 Cooley-Tukey FFT。
    fn fft_radix2(re: &mut [f32; FFT_N], im: &mut [f32; FFT_N]) {
        let mut j = 0usize;
        for i in 1..FFT_N {
            let mut bit = FFT_N >> 1;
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
        while len <= FFT_N {
            let ang = -2.0 * PI / (len as f32);
            let wlen_re = ang.cos();
            let wlen_im = ang.sin();
            let half = len >> 1;
            let mut i = 0usize;
            while i < FFT_N {
                let mut w_re = 1.0f32;
                let mut w_im = 0.0f32;
                for k in 0..half {
                    let u_re = re[i + k];
                    let u_im = im[i + k];
                    let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                    let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                    re[i + k] = u_re + v_re;
                    im[i + k] = u_im + v_im;
                    re[i + k + half] = u_re - v_re;
                    im[i + k + half] = u_im - v_im;
                    let next_re = w_re * wlen_re - w_im * wlen_im;
                    w_im = w_re * wlen_im + w_im * wlen_re;
                    w_re = next_re;
                }
                i += len;
            }
            len <<= 1;
        }
    }

    struct EndpointCapture {
        session: ComSession,
        analyzer: SpectrumAnalyzer,
    }

    impl EndpointCapture {
        // A bad endpoint only drops its own session. Limit packets per turn so
        // one constantly busy device cannot starve the others.
        unsafe fn drain(&mut self) -> bool {
            let s = &self.session;
            let get_next_packet: extern "system" fn(*mut c_void, *mut u32) -> i32 =
                std::mem::transmute(vtable_fn(s.capture_client, 5));
            let get_buffer: extern "system" fn(
                *mut c_void,
                *mut *mut u8,
                *mut u32,
                *mut u32,
                *mut u64,
                *mut u64,
            ) -> i32 = std::mem::transmute(vtable_fn(s.capture_client, 3));
            let release: extern "system" fn(*mut c_void, u32) -> i32 =
                std::mem::transmute(vtable_fn(s.capture_client, 4));

            let mut got_audio = false;
            for _ in 0..32 {
                let mut packet_len = 0;
                if get_next_packet(s.capture_client, &mut packet_len) < 0 {
                    return false;
                }
                if packet_len == 0 {
                    break;
                }
                let mut data: *mut u8 = ptr::null_mut();
                let mut frames = 0;
                let mut flags = 0;
                if get_buffer(
                    s.capture_client,
                    &mut data,
                    &mut frames,
                    &mut flags,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ) < 0
                {
                    return false;
                }
                if frames > 0 {
                    if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT != 0 {
                        self.analyzer.push_silence(frames as usize);
                    } else {
                        got_audio = true;
                        let width = match s.format {
                            SampleFormat::I16 => 2,
                            SampleFormat::I24 => 3,
                            SampleFormat::F32 | SampleFormat::I32 => 4,
                        };
                        let stride = width * s.channels;
                        let payload = std::slice::from_raw_parts(data, frames as usize * stride);
                        for frame in payload.chunks_exact(stride) {
                            let sum: f32 = frame
                                .chunks_exact(width)
                                .map(|v| decode_sample(s.format, v))
                                .sum();
                            self.analyzer.push_sample(sum / s.channels as f32);
                        }
                    }
                }
                if release(s.capture_client, frames) < 0 {
                    return false;
                }
            }
            if !got_audio {
                self.analyzer.push_silence(64);
            }
            true
        }
    }

    fn decode_sample(format: SampleFormat, v: &[u8]) -> f32 {
        match format {
            SampleFormat::F32 => {
                let n = f32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                if n.is_finite() {
                    n.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            }
            SampleFormat::I16 => i16::from_le_bytes([v[0], v[1]]) as f32 / 32768.0,
            SampleFormat::I24 => {
                (i32::from_le_bytes([0, v[0], v[1], v[2]]) >> 8) as f32 / 8_388_608.0
            }
            SampleFormat::I32 => {
                i32::from_le_bytes([v[0], v[1], v[2], v[3]]) as f32 / 2_147_483_648.0
            }
        }
    }

    fn combine_spectra(frames: impl IntoIterator<Item = AudioSpectrumFrame>) -> AudioSpectrumFrame {
        let mut combined = AudioSpectrumFrame::default();
        for frame in frames {
            combined.active |= frame.active;
            // Take the strongest contribution per band: a silent device cannot
            // dilute playback, and mirrored devices do not double the effect.
            for (out, incoming) in combined.bands.iter_mut().zip(frame.bands) {
                *out = out.max(incoming);
            }
        }
        combined.bass = mean(&combined.bands[..5]);
        combined.mid = mean(&combined.bands[5..14]);
        combined.high = mean(&combined.bands[14..]);
        combined.level =
            (combined.bass * 0.45 + combined.mid * 0.35 + combined.high * 0.20).clamp(0.0, 1.0);
        combined
    }

    pub fn run_capture_loop(
        running: Arc<AtomicBool>,
        latest: Arc<Mutex<AudioSpectrumFrame>>,
        app: AppHandle,
    ) {
        let co_hr = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) };
        if co_hr < 0 && co_hr != RPC_E_CHANGED_MODE {
            return;
        }
        let mut sessions = std::collections::HashMap::<Vec<u16>, EndpointCapture>::new();
        let mut next_scan = Instant::now();
        let mut last_emit = Instant::now();
        let mut was_active = false;
        while running.load(Ordering::SeqCst) {
            let now = Instant::now();
            if now >= next_scan {
                next_scan = now + Duration::from_secs(2);
                if let Some(devices) = unsafe { render_devices() } {
                    sessions.retain(|id, _| devices.iter().any(|(present, _)| present == id));
                    for (id, device) in devices {
                        if !running.load(Ordering::Relaxed) {
                            break;
                        }
                        if let std::collections::hash_map::Entry::Vacant(slot) = sessions.entry(id)
                        {
                            if let Some(session) = unsafe { open_loopback_session(device.0) } {
                                slot.insert(EndpointCapture {
                                    session,
                                    analyzer: SpectrumAnalyzer::new(),
                                });
                            }
                        }
                    }
                }
            }
            sessions.retain(|_, endpoint| unsafe { endpoint.drain() });
            let now = Instant::now();
            if now.duration_since(last_emit) >= Duration::from_millis(33) {
                last_emit = now;
                let merged = combine_spectra(sessions.values_mut().filter_map(|endpoint| {
                    endpoint.analyzer.analyze(endpoint.session.sample_rate)
                }));
                if merged.active || was_active {
                    was_active = merged.active;
                    if let Ok(mut g) = latest.lock() {
                        *g = merged.clone();
                    }
                    let _ = app.emit_to("main", "uc-audio-spectrum", &merged);
                }
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        drop(sessions);
        if co_hr >= 0 {
            unsafe { CoUninitialize() };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn outputs_contribute_independent_bands_without_dilution_or_amplification() {
            let mut headphones = AudioSpectrumFrame {
                active: true,
                ..Default::default()
            };
            headphones.bands[0] = 0.8;
            let mut speakers = AudioSpectrumFrame {
                active: true,
                ..Default::default()
            };
            speakers.bands[20] = 0.6;
            let combined = combine_spectra([
                headphones.clone(),
                speakers,
                headphones,
                AudioSpectrumFrame::default(),
            ]);
            assert!(combined.active);
            assert_eq!(combined.bands[0], 0.8);
            assert_eq!(combined.bands[20], 0.6);
            assert!(combined.bass > 0.0 && combined.high > 0.0 && combined.mid == 0.0);
            let silent = combine_spectra([]);
            assert!(!silent.active && silent.level == 0.0);
        }

        #[test]
        fn packed_pcm_and_float_are_decoded_safely() {
            assert_eq!(decode_sample(SampleFormat::I24, &[0, 0, 128]), -1.0);
            assert_eq!(
                decode_sample(SampleFormat::I32, &0x4000_0000i32.to_le_bytes()),
                0.5
            );
            assert_eq!(
                decode_sample(SampleFormat::I16, &(-16384i16).to_le_bytes()),
                -0.5
            );
            assert_eq!(
                decode_sample(SampleFormat::F32, &f32::NAN.to_le_bytes()),
                0.0
            );
        }
    }
}
