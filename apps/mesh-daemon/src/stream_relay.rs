//! Built-in live game capture, audio loopback, and input injection for
//! "Stream with mesh".
//!
//! Lets the Mesh-Compute mobile app (and browser fallback) play games running
//! on this host directly inside one app — no separate Moonlight client or
//! external encoder binary required.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};

/// Packet kind tags for `/api/v1/stream/media`.
pub const PACKET_VIDEO_JPEG: u8 = 1;
pub const PACKET_AUDIO_PCM16: u8 = 2;
pub const PACKET_STATUS_JSON: u8 = 3;

#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct AudioFrame {
    pub sample_rate: u32,
    pub channels: u16,
    pub pcm_le: Vec<u8>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    MouseMoveRel { dx: i32, dy: i32 },
    MouseMoveAbs { x: f32, y: f32 },
    MouseButton { button: String, down: bool },
    MouseWheel { delta: i32 },
    Key { code: String, down: bool },
    Text { text: String },
    SetMode {
        #[serde(default)]
        background_mode: Option<bool>,
        #[serde(default)]
        background_input: Option<bool>,
    },
    ReleaseAll,
    /// Ask the app to close, as its own X button would.
    CloseWindow,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum InputPayload {
    Batch { events: Vec<InputEvent> },
    Single(InputEvent),
}

impl InputPayload {
    pub fn into_events(self) -> Vec<InputEvent> {
        match self {
            Self::Batch { events } => events,
            Self::Single(ev) => vec![ev],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CaptureSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub quality: u32,
}

impl Default for CaptureSpec {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
            quality: 62,
        }
    }
}

impl CaptureSpec {
    pub fn clamped(width: u32, height: u32, fps: u32, quality: u32) -> Self {
        // Keep width/height even and within reasonable LAN streaming bounds.
        let w = (width.clamp(480, 1280) / 2) * 2;
        let h = (height.clamp(270, 720) / 2) * 2;
        Self {
            width: w,
            height: h,
            fps: fps.clamp(15, 60),
            quality: quality.clamp(35, 85),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StreamTargetConfig {
    pub pid: Option<u32>,
    pub exe_stem: Option<String>,
    pub prev_fg_hwnd: Option<isize>,
    pub background_mode: bool,
    pub background_input: bool,
    /// A desktop app: real input, delivered only while its window is in front.
    pub direct: bool,
    /// Root processes of the *other* players' game instances. A window that
    /// belongs to one of these is never this seat's picture, even when the
    /// executable name matches.
    pub exclude_roots: Vec<u32>,
}

impl Default for StreamTargetConfig {
    fn default() -> Self {
        Self {
            pid: None,
            exe_stem: None,
            prev_fg_hwnd: None,
            background_mode: true,
            background_input: true,
            direct: false,
            exclude_roots: Vec::new(),
        }
    }
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct StreamRelay {
    video_tx: watch::Sender<Option<Arc<VideoFrame>>>,
    audio_tx: broadcast::Sender<Arc<AudioFrame>>,
    viewers: Arc<AtomicUsize>,
    running: Arc<AtomicBool>,
    spec: Arc<Mutex<CaptureSpec>>,
    held_keys: Mutex<HashSet<u16>>,
    held_mouse: Mutex<u8>,
    frame_seq: Arc<AtomicU64>,
    target: Arc<Mutex<StreamTargetConfig>>,
    resolved_hwnd: Arc<Mutex<Option<isize>>>,
    virt_cursor: Arc<Mutex<(i32, i32)>>,
    /// Last time a viewer attached, detached or sent input (ms since epoch).
    last_active_ms: Arc<AtomicU64>,
}

impl Default for StreamRelay {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamRelay {
    pub fn new() -> Self {
        let (video_tx, _) = watch::channel(None);
        let (audio_tx, _) = broadcast::channel(24);
        Self {
            video_tx,
            audio_tx,
            viewers: Arc::new(AtomicUsize::new(0)),
            running: Arc::new(AtomicBool::new(false)),
            spec: Arc::new(Mutex::new(CaptureSpec::default())),
            held_keys: Mutex::new(HashSet::new()),
            held_mouse: Mutex::new(0),
            frame_seq: Arc::new(AtomicU64::new(0)),
            target: Arc::new(Mutex::new(StreamTargetConfig::default())),
            resolved_hwnd: Arc::new(Mutex::new(None)),
            virt_cursor: Arc::new(Mutex::new((320, 180))),
            last_active_ms: Arc::new(AtomicU64::new(now_epoch_ms())),
        }
    }

    pub fn viewer_count(&self) -> usize {
        self.viewers.load(Ordering::SeqCst)
    }

    /// Milliseconds since a viewer last attached, detached or sent input.
    pub fn idle_ms(&self) -> u64 {
        now_epoch_ms().saturating_sub(self.last_active_ms.load(Ordering::Relaxed))
    }

    /// True once the capture loop has found this seat's game window.
    pub fn has_window(&self) -> bool {
        self.resolved_hwnd.lock().unwrap().is_some()
    }

    pub fn set_exclude_roots(&self, roots: Vec<u32>) {
        self.target.lock().unwrap().exclude_roots = roots;
        *self.resolved_hwnd.lock().unwrap() = None;
    }

    pub fn current_foreground_hwnd() -> Option<isize> {
        #[cfg(windows)]
        {
            win_impl::foreground_hwnd()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn set_target_game(
        &self,
        pid: Option<u32>,
        exe_stem: Option<String>,
        background_mode: bool,
        prev_fg_hwnd: Option<isize>,
    ) {
        let mut t = self.target.lock().unwrap();
        t.pid = pid;
        t.exe_stem = exe_stem.map(|s| s.to_ascii_lowercase());
        t.prev_fg_hwnd = prev_fg_hwnd;
        t.background_mode = background_mode;
        t.background_input = background_mode;
        *self.resolved_hwnd.lock().unwrap() = None;
        drop(t);
        #[cfg(windows)]
        if let (Some(pid), true) = (pid, background_mode) {
            let target = Arc::clone(&self.target);
            std::thread::spawn(move || win_impl::hide_while_starting(target, pid));
        }
    }

    pub fn set_direct(&self, direct: bool) {
        self.target.lock().unwrap().direct = direct;
    }

    pub fn set_input_mode(&self, background_mode: Option<bool>, background_input: Option<bool>) {
        let mut t = self.target.lock().unwrap();
        if let Some(bm) = background_mode {
            t.background_mode = bm;
        }
        if let Some(bi) = background_input {
            t.background_input = bi;
        }
    }

    pub fn update_spec(&self, spec: CaptureSpec) {
        *self.spec.lock().unwrap() = spec;
    }

    pub fn subscribe_viewer(&self, spec: Option<CaptureSpec>) -> ViewerGuard {
        if let Some(s) = spec {
            self.update_spec(s);
        }
        let prev = self.viewers.fetch_add(1, Ordering::SeqCst);
        self.last_active_ms.store(now_epoch_ms(), Ordering::Relaxed);
        if prev == 0 {
            self.ensure_workers_started();
        }
        ViewerGuard {
            last_active_ms: Arc::clone(&self.last_active_ms),
            viewers: Arc::clone(&self.viewers),
            running: Arc::clone(&self.running),
            video_rx: self.video_tx.subscribe(),
            audio_rx: self.audio_tx.subscribe(),
        }
    }

    pub fn stop_all(&self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.video_tx.send(None);
        self.release_all_inputs();
        *self.resolved_hwnd.lock().unwrap() = None;
    }

    pub fn apply_events(&self, events: &[InputEvent]) {
        self.last_active_ms.store(now_epoch_ms(), Ordering::Relaxed);
        let target_cfg = self.target.lock().unwrap().clone();
        let hwnd = *self.resolved_hwnd.lock().unwrap();
        for ev in events {
            match ev {
                InputEvent::ReleaseAll => self.release_all_inputs(),
                InputEvent::CloseWindow => {
                    #[cfg(windows)]
                    win_impl::ask_to_close(hwnd);
                }
                InputEvent::SetMode {
                    background_mode,
                    background_input,
                } => {
                    self.set_input_mode(*background_mode, *background_input);
                }
                _ => {
                    #[cfg(windows)]
                    if target_cfg.direct {
                        // Never let real input reach anything but the app.
                        if let Some(ev) = win_impl::aim_at_window(ev, hwnd) {
                            win_impl::apply_input_event(
                                &ev,
                                &self.held_keys,
                                &self.held_mouse,
                                None,
                                &self.virt_cursor,
                            );
                        }
                        continue;
                    }
                    #[cfg(windows)]
                    win_impl::apply_input_event(
                        ev,
                        &self.held_keys,
                        &self.held_mouse,
                        if target_cfg.background_input { hwnd } else { None },
                        &self.virt_cursor,
                    );
                    #[cfg(not(windows))]
                    let _ = (ev, &target_cfg, hwnd);
                }
            }
        }
    }

    pub fn release_all_inputs(&self) {
        let target_cfg = self.target.lock().unwrap().clone();
        let hwnd = *self.resolved_hwnd.lock().unwrap();
        #[cfg(windows)]
        win_impl::release_all(
            &self.held_keys,
            &self.held_mouse,
            if target_cfg.background_input { hwnd } else { None },
        );
        #[cfg(not(windows))]
        {
            let _ = (&target_cfg, hwnd);
            self.held_keys.lock().unwrap().clear();
            *self.held_mouse.lock().unwrap() = 0;
        }
    }

    fn ensure_workers_started(&self) {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let running = Arc::clone(&self.running);
        let viewers = Arc::clone(&self.viewers);
        let spec = Arc::clone(&self.spec);
        let video_tx = self.video_tx.clone();
        let frame_seq = Arc::clone(&self.frame_seq);
        let target = Arc::clone(&self.target);
        let resolved_hwnd = Arc::clone(&self.resolved_hwnd);
        std::thread::Builder::new()
            .name("mesh-stream-video".into())
            .spawn(move || {
                #[cfg(windows)]
                win_impl::video_capture_loop(
                    running,
                    viewers,
                    spec,
                    video_tx,
                    frame_seq,
                    target,
                    resolved_hwnd,
                );
                #[cfg(not(windows))]
                {
                    let _ = (running, viewers, spec, video_tx, frame_seq, target, resolved_hwnd);
                }
            })
            .ok();

        let running_a = Arc::clone(&self.running);
        let viewers_a = Arc::clone(&self.viewers);
        let audio_tx = self.audio_tx.clone();
        std::thread::Builder::new()
            .name("mesh-stream-audio".into())
            .spawn(move || {
                #[cfg(windows)]
                win_impl::audio_capture_loop(running_a, viewers_a, audio_tx);
                #[cfg(not(windows))]
                {
                    let _ = (running_a, viewers_a, audio_tx);
                }
            })
            .ok();
    }
}

pub struct ViewerGuard {
    last_active_ms: Arc<AtomicU64>,
    viewers: Arc<AtomicUsize>,
    running: Arc<AtomicBool>,
    pub video_rx: watch::Receiver<Option<Arc<VideoFrame>>>,
    pub audio_rx: broadcast::Receiver<Arc<AudioFrame>>,
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.last_active_ms.store(now_epoch_ms(), Ordering::Relaxed);
        let prev = self.viewers.fetch_sub(1, Ordering::SeqCst);
        if prev <= 1 {
            self.running.store(false, Ordering::SeqCst);
        }
    }
}

/// Encode one binary packet for `/api/v1/stream/media`:
/// `[1B kind][4B payload_len LE][2B param1 LE][2B param2 LE][payload...]`
pub fn encode_media_packet(kind: u8, param1: u16, param2: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&param1.to_le_bytes());
    out.extend_from_slice(&param2.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};
    use windows::core::GUID;
    use windows::Win32::Foundation::{BOOL, HGLOBAL, HWND, LPARAM, POINT, RECT, WPARAM};
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, GetMonitorInfoW, DISPLAY_DEVICEW, MONITORINFOEXW,
        ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
        EnumDisplayMonitors, GetDC, GetDeviceCaps, ReleaseDC, SelectObject, SetStretchBltMode,
        StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, COLORONCOLOR, DESKTOPHORZRES,
        DESKTOPVERTRES, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, SRCCOPY,
    };
    use windows::Win32::Graphics::GdiPlus::{
        EncoderQuality, GdipCreateBitmapFromScan0, GdipDisposeImage, GdipSaveImageToStream,
        GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBitmap, GpImage,
        EncoderParameter, EncoderParameters, Status,
    };
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::System::Com::StructuredStorage::{
        CreateStreamOnHGlobal, GetHGlobalFromStream,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE,
        MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY, VK_0, VK_1, VK_2, VK_3,
        VK_4, VK_5, VK_6, VK_7, VK_8, VK_9, VK_A, VK_B, VK_BACK, VK_C, VK_CONTROL, VK_D,
        VK_DELETE, VK_DOWN, VK_E, VK_END, VK_ESCAPE, VK_F, VK_F1, VK_F10, VK_F11, VK_F12,
        VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_G, VK_H, VK_HOME, VK_I,
        VK_INSERT, VK_J, VK_K, VK_L, VK_LEFT, VK_LSHIFT, VK_M, VK_MENU, VK_N, VK_NEXT, VK_O,
        VK_P, VK_PRIOR, VK_Q, VK_R, VK_RETURN, VK_RIGHT, VK_S, VK_SHIFT, VK_SPACE, VK_T,
        VK_TAB, VK_U, VK_UP, VK_V, VK_W, VK_X, VK_Y, VK_Z,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetForegroundWindow, GetSystemMetrics, IsIconic, ShowWindow, SW_SHOWNOACTIVATE,
        SM_CXVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, GetWindowLongPtrW,
        GetWindowRect, GetWindowThreadProcessId, IsWindow, IsWindowVisible, PostMessageW,
        SetForegroundWindow, SetLayeredWindowAttributes, SetProcessDPIAware, SetWindowLongPtrW,
        SetWindowPos, GWL_EXSTYLE, HWND_BOTTOM, LWA_ALPHA, SM_CXSCREEN, SM_CYSCREEN,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOOWNERZORDER, WM_CHAR, WM_KEYDOWN,
        WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE,
        WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };

    const JPEG_ENCODER_CLSID: GUID = GUID::from_u128(0x557cf401_1a04_11d3_9a73_0000f81ef32e);
    const PIXEL_FORMAT_32BPP_RGB: i32 = 0x0002_2009;
    const ENCODER_PARAM_VALUE_TYPE_LONG: u32 = 4;
    const WAVE_FORMAT_PCM_TAG: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
        GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    struct GdiPlusGuard(usize);
    impl Drop for GdiPlusGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe { GdiplusShutdown(self.0) };
            }
        }
    }

    struct CaptureSurface {
        mem_dc: HDC,
        dib: HBITMAP,
        old_obj: HGDIOBJ,
        bits: *mut u8,
        width: u32,
        height: u32,
    }

    impl CaptureSurface {
        fn create(screen_dc: HDC, width: u32, height: u32) -> Option<Self> {
            unsafe {
                let mem_dc = CreateCompatibleDC(screen_dc);
                if mem_dc.is_invalid() {
                    return None;
                }
                SetStretchBltMode(mem_dc, COLORONCOLOR);
                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                };
                let mut bits: *mut c_void = std::ptr::null_mut();
                let Ok(dib) =
                    CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                else {
                    let _ = DeleteDC(mem_dc);
                    return None;
                };
                if dib.is_invalid() || bits.is_null() {
                    let _ = DeleteDC(mem_dc);
                    return None;
                }
                let old_obj = SelectObject(mem_dc, HGDIOBJ(dib.0));
                Some(Self {
                    mem_dc,
                    dib,
                    old_obj,
                    bits: bits as *mut u8,
                    width,
                    height,
                })
            }
        }
    }

    impl Drop for CaptureSurface {
        fn drop(&mut self) {
            unsafe {
                if !self.old_obj.is_invalid() {
                    SelectObject(self.mem_dc, self.old_obj);
                }
                if !self.dib.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.dib.0));
                }
                if !self.mem_dc.is_invalid() {
                    let _ = DeleteDC(self.mem_dc);
                }
            }
        }
    }

    pub fn capture_one_jpeg(spec: CaptureSpec) -> Option<VideoFrame> {
        unsafe {
            let _ = SetProcessDPIAware();
            let mut token = 0usize;
            let input = GdiplusStartupInput {
                GdiplusVersion: 1,
                ..Default::default()
            };
            if GdiplusStartup(&mut token, &input, std::ptr::null_mut()) != Status(0) {
                return None;
            }
            let _gdip = GdiPlusGuard(token);

            let screen_dc = GetDC(HWND::default());
            if screen_dc.is_invalid() {
                return None;
            }
            let (src_w, src_h) = screen_dimensions(screen_dc);
            let (out_w, out_h) = fit_dimensions(src_w, src_h, spec.width, spec.height);
            let surface = CaptureSurface::create(screen_dc, out_w, out_h);
            let _ = ReleaseDC(HWND::default(), screen_dc);
            let surface = surface?;

            let live_dc = GetDC(HWND::default());
            if live_dc.is_invalid() {
                return None;
            }
            let blt_ok = StretchBlt(
                surface.mem_dc,
                0,
                0,
                out_w as i32,
                out_h as i32,
                live_dc,
                0,
                0,
                src_w,
                src_h,
                SRCCOPY,
            )
            .as_bool();
            let _ = ReleaseDC(HWND::default(), live_dc);
            if !blt_ok {
                return None;
            }
            let jpeg = encode_dib_to_jpeg(
                surface.bits,
                surface.width,
                surface.height,
                spec.quality,
            )?;
            Some(VideoFrame {
                seq: 1,
                width: out_w,
                height: out_h,
                jpeg,
            })
        }
    }

    pub fn foreground_hwnd() -> Option<isize> {
        unsafe {
            let h = GetForegroundWindow();
            if h.0.is_null() {
                None
            } else {
                Some(h.0 as isize)
            }
        }
    }

    fn collect_descendant_pids(
        root_pid: u32,
        stem_hint: Option<&str>,
        exclude_roots: &[u32],
    ) -> Vec<u32> {
        let mut pids = vec![root_pid];
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return pids;
            };
            let mut entries = Vec::new();
            let mut pe = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut pe).is_ok() {
                loop {
                    let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                    let exe_name = String::from_utf16_lossy(&pe.szExeFile[..len]).to_ascii_lowercase();
                    entries.push((pe.th32ProcessID, pe.th32ParentProcessID, exe_name));
                    if Process32NextW(snap, &mut pe).is_err() {
                        break;
                    }
                }
            }
            let _ = windows::Win32::Foundation::CloseHandle(snap);

            let mut changed = true;
            while changed {
                changed = false;
                for (pid, ppid, _) in &entries {
                    // Windows reuses process numbers, so a matching parent
                    // number alone can name a stranger's program.
                    if pids.contains(ppid) && !pids.contains(pid) && born_after(*pid, *ppid) {
                        pids.push(*pid);
                        changed = true;
                    }
                }
            }
            if let Some(stem) = stem_hint {
                // Everything that belongs to another player's instance is off
                // limits, even when its executable name matches ours.
                let mut foreign: Vec<u32> = exclude_roots.to_vec();
                let mut grew = true;
                while grew {
                    grew = false;
                    for (pid, ppid, _) in &entries {
                        if foreign.contains(ppid) && !foreign.contains(pid) {
                            foreign.push(*pid);
                            grew = true;
                        }
                    }
                }
                for (pid, _, name) in &entries {
                    if name.starts_with(stem) && !pids.contains(pid) && !foreign.contains(pid) {
                        pids.push(*pid);
                    }
                }
            }
        }
        pids
    }

    /// Whether `child` started no earlier than `parent`. `false` when either
    /// cannot be asked, so nothing unproven is ever shown.
    fn born_after(child: u32, parent: u32) -> bool {
        use windows::Win32::Foundation::{CloseHandle, FILETIME};
        use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let born = |pid: u32| {
            // SAFETY: the handle is closed before returning, and every out
            // pointer is a live local.
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
                let (mut made, mut b, mut c, mut d) =
                    (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
                let asked = GetProcessTimes(process, &mut made, &mut b, &mut c, &mut d);
                let _ = CloseHandle(process);
                asked.ok()?;
                Some((u64::from(made.dwHighDateTime) << 32) | u64::from(made.dwLowDateTime))
            }
        };
        matches!((born(child), born(parent)), (Some(c), Some(p)) if c >= p)
    }

    fn find_game_hwnd(
        root_pid: u32,
        stem_hint: Option<&str>,
        exclude_roots: &[u32],
    ) -> Option<HWND> {
        let pids = collect_descendant_pids(root_pid, stem_hint, exclude_roots);
        struct SearchState {
            pids: Vec<u32>,
            best: Option<(isize, i32)>,
        }
        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let state = &mut *(lparam.0 as *mut SearchState);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if !state.pids.contains(&pid) {
                return BOOL(1);
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                if w >= 200 && h >= 150 {
                    let area = w * h;
                    if state.best.map(|(_, ba)| area > ba).unwrap_or(true) {
                        state.best = Some((hwnd.0 as isize, area));
                    }
                }
            }
            BOOL(1)
        }
        let mut st = SearchState { pids, best: None };
        unsafe {
            let _ = EnumWindows(Some(enum_cb), LPARAM(&mut st as *mut _ as isize));
        }
        st.best.map(|(h, _)| HWND(h as *mut c_void))
    }

    fn secondary_monitor_rect() -> Option<RECT> {
        struct MonSearch {
            rects: Vec<RECT>,
        }
        unsafe extern "system" fn mon_cb(
            _hm: HMONITOR,
            _hdc: HDC,
            rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let st = &mut *(lparam.0 as *mut MonSearch);
            if !rect.is_null() {
                st.rects.push(*rect);
            }
            BOOL(1)
        }
        let mut st = MonSearch { rects: Vec::new() };
        unsafe {
            let _ = EnumDisplayMonitors(HDC::default(), None, Some(mon_cb), LPARAM(&mut st as *mut _ as isize));
        }
        st.rects.into_iter().find(|r| r.left != 0 || r.top != 0)
    }

    /// Screens with different scaling only agree on positions when the thread
    /// asks for real pixels (per-monitor awareness, version 2).
    fn use_real_pixels() {
        unsafe {
            SetThreadDpiAwarenessContext(-4);
        }
    }

    /// The game's drawing area in screen coordinates, without title bar or
    /// borders, kept inside `monitor`.
    unsafe fn client_on_screen(hwnd: HWND, monitor: &RECT) -> RECT {
        let mut client = RECT::default();
        let mut origin = POINT { x: 0, y: 0 };
        if GetClientRect(hwnd, &mut client).is_err()
            || !ClientToScreen(hwnd, &mut origin).as_bool()
            || client.right < 200
            || client.bottom < 150
        {
            return *monitor;
        }
        RECT {
            left: origin.x.max(monitor.left),
            top: origin.y.max(monitor.top),
            right: (origin.x + client.right).min(monitor.right),
            bottom: (origin.y + client.bottom).min(monitor.bottom),
        }
    }

    /// The Desktop Duplication output number of the monitor at `rect`.
    ///
    /// Matched on the exact rectangle, so the host's own screen can never be
    /// picked by mistake.
    unsafe fn duplication_output(rect: &RECT) -> Option<u32> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let adapter = factory.EnumAdapters1(0).ok()?;
        for index in 0..8 {
            let output = adapter.EnumOutputs(index).ok()?;
            let desc = output.GetDesc().ok()?;
            let d = desc.DesktopCoordinates;
            if (d.left, d.top, d.right, d.bottom) == (rect.left, rect.top, rect.right, rect.bottom) {
                return Some(index);
            }
        }
        None
    }

    /// Reads one monitor through Desktop Duplication, the method game
    /// streamers use. GDI copies come out black for DirectX games on a virtual
    /// display; this does not. FFmpeg does the capture and JPEG encoding.
    struct Duplicator {
        child: std::process::Child,
        /// The part of the monitor being read: x, y, width, height.
        crop: (i32, i32, i32, i32),
        latest: Arc<Mutex<Option<Vec<u8>>>>,
    }

    /// The FFmpeg shipped beside the app, or whatever is on PATH.
    fn ffmpeg_path() -> std::path::PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join("ffmpeg").join("ffmpeg.exe")))
            .filter(|path| path.is_file())
            .unwrap_or_else(|| "ffmpeg".into())
    }

    impl Duplicator {
        fn start(
            output: u32,
            crop: (i32, i32, i32, i32),
            fps: u32,
            width: u32,
            height: u32,
        ) -> Option<Self> {
            use std::io::Read;
            use std::os::windows::process::CommandExt;
            let filter = format!(
                "ddagrab=output_idx={output}:framerate={fps}:draw_mouse=0:\
                 offset_x={}:offset_y={}:video_size={}x{},\
                 hwdownload,format=bgra,scale={width}:{height},format=yuvj420p",
                crop.0, crop.1, crop.2, crop.3
            );
            let mut child = std::process::Command::new(ffmpeg_path())
                .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", &filter])
                .args(["-c:v", "mjpeg", "-q:v", "6", "-f", "image2pipe", "-"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .creation_flags(0x0800_0000)
                .spawn()
                .ok()?;
            let mut out = child.stdout.take()?;
            let latest = Arc::new(Mutex::new(None));
            let slot = Arc::clone(&latest);
            std::thread::spawn(move || {
                let mut pending: Vec<u8> = Vec::new();
                let mut chunk = vec![0u8; 64 * 1024];
                while let Ok(read) = out.read(&mut chunk) {
                    if read == 0 {
                        break;
                    }
                    pending.extend_from_slice(&chunk[..read]);
                    // Each picture ends with the JPEG end-of-image marker.
                    while let Some(end) = pending.windows(2).position(|w| w == [0xFF, 0xD9]) {
                        let frame: Vec<u8> = pending.drain(..end + 2).collect();
                        *slot.lock().unwrap() = Some(frame);
                    }
                    if pending.len() > 8 * 1024 * 1024 {
                        pending.clear();
                    }
                }
            });
            Some(Self { child, crop, latest })
        }
    }

    impl Drop for Duplicator {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// The rectangle of an installed virtual display, if there is one. A game
    /// placed there renders on a real Windows monitor that nobody can see.
    fn virtual_monitor_rect() -> Option<RECT> {
        unsafe extern "system" fn each(
            monitor: HMONITOR,
            _dc: HDC,
            _rect: *mut RECT,
            found: LPARAM,
        ) -> BOOL {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(monitor, &mut info.monitorInfo as *mut _).as_bool() {
                return BOOL(1);
            }
            let mut device = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if EnumDisplayDevicesW(PCWSTR(info.szDevice.as_ptr()), 0, &mut device, 0).as_bool()
                || device.DeviceID[0] != 0
            {
                let id = String::from_utf16_lossy(&device.DeviceID).to_ascii_uppercase();
                // The hardware id of the Virtual Display Driver's monitor.
                if id.contains("MTT1337") || id.contains("MTTVDD") {
                    *(found.0 as *mut Option<RECT>) = Some(info.monitorInfo.rcMonitor);
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
        let mut found: Option<RECT> = None;
        unsafe {
            let _ = EnumDisplayMonitors(
                HDC::default(),
                None,
                Some(each),
                LPARAM(&mut found as *mut _ as isize),
            );
        }
        found
    }

    /// Whether most of the window lies on `monitor`.
    unsafe fn window_is_on(hwnd: HWND, monitor: &RECT) -> bool {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return false;
        }
        let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        x >= monitor.left && x < monitor.right && y >= monitor.top && y < monitor.bottom
    }

    /// Put the game window beyond the right edge of every monitor.
    ///
    /// The window stays a normal, fully drawn window, so it keeps rendering and
    /// can still be captured; it is simply nowhere the host can see it. An
    /// earlier see-through trick gave up and made the window visible again
    /// after a few black frames, which is exactly what DirectX games produce
    /// while loading.
    fn monitor_of(hwnd: HWND) -> Option<RECT> {
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info)
                .as_bool()
                .then_some(info.rcMonitor)
        }
    }

    unsafe fn enforce_background_window(hwnd: HWND, prev_fg: Option<isize>) {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let virtual_display = virtual_monitor_rect();
        if let Some(monitor) = virtual_display {
            if !window_is_on(hwnd, &monitor) {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    monitor.left,
                    monitor.top,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSIZE,
                );
            }
        }
        let edge = GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let mut rect = RECT::default();
        if virtual_display.is_none() && GetWindowRect(hwnd, &mut rect).is_ok() && rect.left < edge {
            let _ = SetWindowPos(
                hwnd,
                HWND_BOTTOM,
                edge + 64,
                top,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSIZE,
            );
        }
        if let Some(fg) = prev_fg {
            if GetForegroundWindow() == hwnd {
                let restore = HWND(fg as *mut c_void);
                if IsWindow(restore).as_bool() {
                    let _ = SetForegroundWindow(restore);
                }
            }
        }
    }

    /// Hide the game as soon as its window appears, whether or not anybody is
    /// watching yet. Games often open a splash and then a second window, so
    /// keep looking for a while.
    pub fn hide_while_starting(target: Arc<Mutex<StreamTargetConfig>>, pid: u32) {
        use_real_pixels();
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            let cfg = target.lock().unwrap().clone();
            if cfg.pid != Some(pid) {
                return;
            }
            if cfg.background_mode {
                if let Some(h) = find_game_hwnd(pid, cfg.exe_stem.as_deref(), &cfg.exclude_roots) {
                    unsafe { enforce_background_window(h, cfg.prev_fg_hwnd.filter(|_| !cfg.direct)) };
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetWindowDpiAwarenessContext(hwnd: *mut c_void) -> isize;
        fn SetThreadDpiAwarenessContext(ctx: isize) -> isize;
    }

    /// Makes this thread see a window in the same DPI mode the window itself
    /// runs in, so `GetWindowRect`, `GetClientRect` and `PrintWindow` all agree.
    ///
    /// Without this a DPI-unaware window on a 150 % laptop panel is printed at
    /// its virtualised size into a bitmap sized from physical pixels, which
    /// leaves the picture in a corner of a black frame.
    struct DpiScope(isize);

    impl DpiScope {
        fn match_window(hwnd: HWND) -> Self {
            unsafe {
                let ctx = GetWindowDpiAwarenessContext(hwnd.0);
                if ctx == 0 {
                    return Self(0);
                }
                Self(SetThreadDpiAwarenessContext(ctx))
            }
        }
    }

    impl Drop for DpiScope {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    SetThreadDpiAwarenessContext(self.0);
                }
            }
        }
    }

    /// Where the playable picture sits inside a window's full bitmap.
    #[derive(Clone, Copy)]
    struct WindowMetrics {
        win_w: i32,
        win_h: i32,
        cx: i32,
        cy: i32,
        cw: i32,
        ch: i32,
    }

    /// The window's size and its client area. Streaming only the client area
    /// drops the title bar and borders of a windowed game.
    unsafe fn window_metrics(hwnd: HWND) -> Option<WindowMetrics> {
        let mut wr = RECT::default();
        if GetWindowRect(hwnd, &mut wr).is_err() {
            return None;
        }
        let win_w = (wr.right - wr.left).max(1);
        let win_h = (wr.bottom - wr.top).max(1);
        let mut cr = RECT::default();
        let mut origin = POINT { x: 0, y: 0 };
        let have_client = GetClientRect(hwnd, &mut cr).is_ok()
            && ClientToScreen(hwnd, &mut origin).as_bool();
        let (cx, cy, cw, ch) = if have_client && cr.right >= 64 && cr.bottom >= 64 {
            (
                (origin.x - wr.left).clamp(0, win_w - 1),
                (origin.y - wr.top).clamp(0, win_h - 1),
                cr.right.min(win_w),
                cr.bottom.min(win_h),
            )
        } else {
            (0, 0, win_w, win_h)
        };
        Some(WindowMetrics { win_w, win_h, cx, cy, cw, ch })
    }

    unsafe fn capture_hwnd_to_surface(
        hwnd: HWND,
        screen_dc: HDC,
        surface: &CaptureSurface,
    ) -> bool {
        let Some(m) = window_metrics(hwnd) else {
            return false;
        };
        if m.win_w < 64 || m.win_h < 64 {
            return false;
        }
        let tmp_dc = CreateCompatibleDC(screen_dc);
        if tmp_dc.is_invalid() {
            return false;
        }
        let tmp_bmp = CreateCompatibleBitmap(screen_dc, m.win_w, m.win_h);
        if tmp_bmp.is_invalid() {
            let _ = DeleteDC(tmp_dc);
            return false;
        }
        let old = SelectObject(tmp_dc, HGDIOBJ(tmp_bmp.0));
        // PW_RENDERFULLCONTENT (2) captures DirectX/DWM hardware swapchains even while backgrounded.
        let pw_ok = PrintWindow(hwnd, tmp_dc, PRINT_WINDOW_FLAGS(2)).as_bool();
        let blt_ok = if pw_ok {
            StretchBlt(
                surface.mem_dc,
                0,
                0,
                surface.width as i32,
                surface.height as i32,
                tmp_dc,
                m.cx,
                m.cy,
                m.cw,
                m.ch,
                SRCCOPY,
            )
            .as_bool()
        } else {
            false
        };
        let _ = SelectObject(tmp_dc, old);
        let _ = DeleteObject(HGDIOBJ(tmp_bmp.0));
        let _ = DeleteDC(tmp_dc);
        blt_ok
    }

    pub fn video_capture_loop(
        running: Arc<AtomicBool>,
        viewers: Arc<AtomicUsize>,
        spec_lock: Arc<Mutex<CaptureSpec>>,
        video_tx: watch::Sender<Option<Arc<VideoFrame>>>,
        frame_seq: Arc<AtomicU64>,
        target_cfg: Arc<Mutex<StreamTargetConfig>>,
        resolved_hwnd: Arc<Mutex<Option<isize>>>,
    ) {
        unsafe {
            use_real_pixels();
            let mut token = 0usize;
            let input = GdiplusStartupInput {
                GdiplusVersion: 1,
                ..Default::default()
            };
            if GdiplusStartup(&mut token, &input, std::ptr::null_mut()) != Status(0) {
                tracing::warn!("GdiplusStartup failed; video capture unavailable");
                return;
            }
            let _gdip = GdiPlusGuard(token);

            let mut surface: Option<CaptureSurface> = None;
            let mut duplicator: Option<Duplicator> = None;

            while running.load(Ordering::SeqCst) && viewers.load(Ordering::SeqCst) > 0 {
                let tick_start = Instant::now();
                let spec = *spec_lock.lock().unwrap();
                let tcfg = target_cfg.lock().unwrap().clone();
                let frame_interval = Duration::from_millis((1000 / spec.fps.max(1)) as u64);

                let screen_dc = GetDC(HWND::default());
                if !screen_dc.is_invalid() {
                    // Locate or validate target game window if a game stream is active.
                    let mut target_hwnd: Option<HWND> = None;
                    if let Some(pid) = tcfg.pid {
                        let cached = (*resolved_hwnd.lock().unwrap())
                            .map(|h| HWND(h as *mut c_void))
                            .filter(|h| IsWindow(*h).as_bool() && IsWindowVisible(*h).as_bool());
                        target_hwnd = cached.or_else(|| find_game_hwnd(pid, tcfg.exe_stem.as_deref(), &tcfg.exclude_roots));
                        if let Some(h) = target_hwnd {
                            let new = resolved_hwnd.lock().unwrap().replace(h.0 as isize)
                                != Some(h.0 as isize);
                            if tcfg.background_mode {
                                // Handing focus back would blank the game again.
                                let back = tcfg.prev_fg_hwnd.filter(|_| !tcfg.direct);
                                enforce_background_window(h, back);
                            }
                            if tcfg.direct && new {
                                let _ = aim_at_window(&InputEvent::ReleaseAll, Some(h.0 as isize));
                            }
                        }
                    }

                    // A game on the virtual display is captured from that
                    // display, which works where reading the window does not.
                    // With more than one player the copies overlap on that one
                    // monitor, so each is read from its own window instead.
                    let alone = tcfg.exclude_roots.is_empty();
                    // A desktop app stays on the real screen and is read there.
                    let shown_on = |h: HWND| {
                        if tcfg.direct {
                            // Never what somebody else has open on top of it,
                            // and never the whole monitor because the window is
                            // minimised or tiny.
                            monitor_of(h).filter(|_| {
                                !IsIconic(h).as_bool()
                                    && window_metrics(h).is_some_and(|m| m.cw >= 200 && m.ch >= 150)
                                    && !covered(h)
                            })
                        } else {
                            virtual_monitor_rect().filter(|m| window_is_on(h, m))
                        }
                    };
                    let on_virtual = target_hwnd.filter(|_| alone).and_then(|h| {
                        shown_on(h).map(|m| client_on_screen(h, &m))
                    });
                    // Prefer Desktop Duplication for a game on the virtual
                    // display. The whole monitor is sent, so only the game
                    // should ever be on it.
                    let wanted = on_virtual.zip(target_hwnd.and_then(shown_on)).map(|(g, m)| {
                        // Only the game's own area, in even pixel sizes.
                        let crop = (
                            g.left - m.left,
                            g.top - m.top,
                            (g.right - g.left) & !1,
                            (g.bottom - g.top) & !1,
                        );
                        (m, crop)
                    });
                    if duplicator.as_ref().map(|d| d.crop) != wanted.map(|(_, c)| c) {
                        duplicator = wanted.and_then(|(m, crop)| {
                            duplication_output(&m).and_then(|output| {
                                Duplicator::start(
                                    output,
                                    crop,
                                    spec.fps.min(30),
                                    spec.width,
                                    spec.height,
                                )
                            })
                        });
                    }
                    if let Some(d) = &mut duplicator {
                        if matches!(d.child.try_wait(), Ok(None)) {
                            let frame = d.latest.lock().unwrap().take();
                            if let Some(jpeg) = frame {
                                let seq = frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
                                let _ = video_tx.send(Some(Arc::new(VideoFrame {
                                    seq,
                                    width: spec.width,
                                    height: spec.height,
                                    jpeg,
                                })));
                            }
                            let _ = ReleaseDC(HWND::default(), screen_dc);
                            std::thread::sleep(frame_interval);
                            continue;
                        }
                        duplicator = None;
                    }
                    // Read and print the window in its own DPI mode (see `DpiScope`).
                    let _dpi_scope = target_hwnd
                        .filter(|_| on_virtual.is_none())
                        .map(DpiScope::match_window);
                    let (src_w, src_h) = if let Some(m) = on_virtual {
                        (m.right - m.left, m.bottom - m.top)
                    } else if let Some(h) = target_hwnd {
                        match window_metrics(h) {
                            Some(m) if m.cw >= 200 && m.ch >= 150 => (m.cw, m.ch),
                            _ => screen_dimensions(screen_dc),
                        }
                    } else {
                        screen_dimensions(screen_dc)
                    };
                    let (out_w, out_h) = fit_dimensions(src_w, src_h, spec.width, spec.height);

                    let needs_recreate = match &surface {
                        Some(s) => s.width != out_w || s.height != out_h,
                        None => true,
                    };
                    if needs_recreate {
                        surface = CaptureSurface::create(screen_dc, out_w, out_h);
                    }

                    // Only the game window is ever sent. If it cannot be read,
                    // nothing is: copying the screen instead would show every
                    // player whatever the host happens to have open.
                    let ok = match (&surface, target_hwnd) {
                        (Some(s), Some(h)) => match on_virtual {
                            Some(m) => StretchBlt(
                                s.mem_dc,
                                0,
                                0,
                                s.width as i32,
                                s.height as i32,
                                screen_dc,
                                m.left,
                                m.top,
                                src_w,
                                src_h,
                                SRCCOPY,
                            )
                            .as_bool(),
                            None => capture_hwnd_to_surface(h, screen_dc, s),
                        },
                        _ => false,
                    };
                    let _ = ReleaseDC(HWND::default(), screen_dc);

                    if ok {
                        if let Some(s) = &surface {
                            if let Some(jpeg) =
                                encode_dib_to_jpeg(s.bits, s.width, s.height, spec.quality)
                            {
                                let seq = frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
                                let _ = video_tx.send(Some(Arc::new(VideoFrame {
                                    seq,
                                    width: s.width,
                                    height: s.height,
                                    jpeg,
                                })));
                            }
                        }
                    }
                }

                let elapsed = tick_start.elapsed();
                if elapsed < frame_interval {
                    std::thread::sleep(frame_interval - elapsed);
                }
            }
        }
    }

    unsafe fn screen_dimensions(screen_dc: HDC) -> (i32, i32) {
        let dw = GetDeviceCaps(screen_dc, DESKTOPHORZRES);
        let dh = GetDeviceCaps(screen_dc, DESKTOPVERTRES);
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let w = if dw > 0 { dw } else { sw }.max(640);
        let h = if dh > 0 { dh } else { sh }.max(360);
        (w, h)
    }

    fn fit_dimensions(src_w: i32, src_h: i32, max_w: u32, max_h: u32) -> (u32, u32) {
        let sw = src_w.max(1) as f32;
        let sh = src_h.max(1) as f32;
        let scale = (max_w as f32 / sw).min(max_h as f32 / sh).min(1.0);
        let w = (((sw * scale).round() as u32).max(320) / 2) * 2;
        let h = (((sh * scale).round() as u32).max(180) / 2) * 2;
        (w, h)
    }

    unsafe fn encode_dib_to_jpeg(
        bits: *mut u8,
        width: u32,
        height: u32,
        quality: u32,
    ) -> Option<Vec<u8>> {
        let mut gp_bitmap: *mut GpBitmap = std::ptr::null_mut();
        let status = GdipCreateBitmapFromScan0(
            width as i32,
            height as i32,
            (width * 4) as i32,
            PIXEL_FORMAT_32BPP_RGB,
            Some(bits as *const u8),
            &mut gp_bitmap,
        );
        if status != Status(0) || gp_bitmap.is_null() {
            return None;
        }

        let stream = match CreateStreamOnHGlobal(HGLOBAL::default(), true) {
            Ok(s) => s,
            Err(_) => {
                let _ = GdipDisposeImage(gp_bitmap as *mut GpImage);
                return None;
            }
        };

        let mut q_val: u32 = quality.clamp(20, 95);
        let params = EncoderParameters {
            Count: 1,
            Parameter: [EncoderParameter {
                Guid: EncoderQuality,
                NumberOfValues: 1,
                Type: ENCODER_PARAM_VALUE_TYPE_LONG,
                Value: (&mut q_val as *mut u32) as *mut c_void,
            }],
        };

        let save_status = GdipSaveImageToStream(
            gp_bitmap as *mut GpImage,
            &stream,
            &JPEG_ENCODER_CLSID,
            &params,
        );
        let _ = GdipDisposeImage(gp_bitmap as *mut GpImage);
        if save_status != Status(0) {
            return None;
        }

        let hglobal = GetHGlobalFromStream(&stream).ok()?;
        let size = GlobalSize(hglobal);
        if size == 0 {
            return None;
        }
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr as *const u8, size);
        let bytes = slice.to_vec();
        let _ = GlobalUnlock(hglobal);
        Some(bytes)
    }

    pub fn audio_capture_loop(
        running: Arc<AtomicBool>,
        viewers: Arc<AtomicUsize>,
        audio_tx: broadcast::Sender<Arc<AudioFrame>>,
    ) {
        unsafe {
            let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let should_uninit = com_hr.is_ok();

            let res = run_wasapi_loopback(&running, &viewers, &audio_tx);
            if let Err(e) = res {
                tracing::debug!(error = %e, "WASAPI audio loopback inactive");
            }

            if should_uninit {
                CoUninitialize();
            }
        }
    }

    unsafe fn run_wasapi_loopback(
        running: &AtomicBool,
        viewers: &AtomicUsize,
        audio_tx: &broadcast::Sender<Arc<AudioFrame>>,
    ) -> anyhow::Result<()> {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let mix_ptr = client.GetMixFormat()?;
        if mix_ptr.is_null() {
            anyhow::bail!("empty WASAPI mix format");
        }
        let mix = *mix_ptr;
        let sample_rate = mix.nSamplesPerSec;
        let channels = mix.nChannels.max(1);
        let bits_per_sample = mix.wBitsPerSample;
        let block_align = mix.nBlockAlign.max(1) as usize;

        let fmt_tag = mix.wFormatTag;
        let is_float = if fmt_tag == WAVE_FORMAT_IEEE_FLOAT_TAG {
            true
        } else if fmt_tag == WAVE_FORMAT_EXTENSIBLE_TAG {
            let ext = *(mix_ptr as *const WAVEFORMATEXTENSIBLE);
            let sub = ext.SubFormat;
            sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        } else if fmt_tag == WAVE_FORMAT_PCM_TAG {
            false
        } else {
            CoTaskMemFree(Some(mix_ptr as *const c_void));
            anyhow::bail!("unsupported WASAPI format tag {fmt_tag}");
        };

        // 40 ms buffer in 100-ns units
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            400_000,
            0,
            mix_ptr,
            None,
        )?;
        CoTaskMemFree(Some(mix_ptr as *const c_void));

        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;

        let out_channels: u16 = if channels >= 2 { 2 } else { 1 };
        while running.load(Ordering::SeqCst) && viewers.load(Ordering::SeqCst) > 0 {
            std::thread::sleep(Duration::from_millis(12));
            loop {
                let pkt_len = match capture.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(_) => break,
                };
                if pkt_len == 0 {
                    break;
                }
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut flags: u32 = 0;
                if capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }

                if num_frames > 0
                    && (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) == 0
                    && !data_ptr.is_null()
                {
                    let total_bytes = (num_frames as usize) * block_align;
                    let raw = std::slice::from_raw_parts(data_ptr, total_bytes);
                    let pcm_le = convert_to_pcm16(
                        raw,
                        num_frames as usize,
                        channels as usize,
                        out_channels as usize,
                        bits_per_sample,
                        is_float,
                    );
                    if !pcm_le.is_empty() && pcm_le.iter().any(|&b| b != 0) {
                        let _ = audio_tx.send(Arc::new(AudioFrame {
                            sample_rate,
                            channels: out_channels,
                            pcm_le,
                        }));
                    }
                }

                let _ = capture.ReleaseBuffer(num_frames);
            }
        }

        let _ = client.Stop();
        Ok(())
    }

    fn convert_to_pcm16(
        raw: &[u8],
        frames: usize,
        in_ch: usize,
        out_ch: usize,
        bits: u16,
        is_float: bool,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(frames * out_ch * 2);
        if is_float && bits == 32 {
            let stride = in_ch * 4;
            for f in 0..frames {
                let base = f * stride;
                if base + stride > raw.len() {
                    break;
                }
                for ch in 0..out_ch {
                    let src_ch = ch.min(in_ch - 1);
                    let idx = base + src_ch * 4;
                    let sample =
                        f32::from_le_bytes([raw[idx], raw[idx + 1], raw[idx + 2], raw[idx + 3]]);
                    let clamped = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
                    out.extend_from_slice(&clamped.to_le_bytes());
                }
            }
        } else if !is_float && bits == 16 {
            let stride = in_ch * 2;
            for f in 0..frames {
                let base = f * stride;
                if base + stride > raw.len() {
                    break;
                }
                for ch in 0..out_ch {
                    let src_ch = ch.min(in_ch - 1);
                    let idx = base + src_ch * 2;
                    out.push(raw[idx]);
                    out.push(raw[idx + 1]);
                }
            }
        }
        out
    }

    pub fn ask_to_close(hwnd: Option<isize>) {
        use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
        let Some(hwnd) = hwnd else {
            return;
        };
        // SAFETY: a stale handle makes the call fail, nothing more.
        let _ = unsafe { PostMessageW(HWND(hwnd as *mut c_void), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }

    /// Whether another program's window lies over this one. Its own menus and
    /// dialogs do not count.
    fn covered(hwnd: HWND) -> bool {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindow, GetWindowLongPtrW, GWL_EXSTYLE, GW_HWNDPREV, WS_EX_TRANSPARENT,
        };
        // SAFETY: window queries only; a window that closes meanwhile makes
        // them fail, which ends or skips the step.
        unsafe {
            let mut mine = RECT::default();
            if GetWindowRect(hwnd, &mut mine).is_err() {
                return true;
            }
            let mut above = hwnd;
            while let Ok(next) = GetWindow(above, GW_HWNDPREV) {
                above = next;
                if !IsWindowVisible(above).as_bool() || IsIconic(above).as_bool() || same_program(above, hwnd) {
                    continue;
                }
                let mut hidden = 0u32;
                let _ = DwmGetWindowAttribute(above, DWMWA_CLOAKED, std::ptr::from_mut(&mut hidden).cast(), 4);
                // Click-through overlays draw nothing of anyone's.
                let through = GetWindowLongPtrW(above, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0;
                let mut rect = RECT::default();
                if hidden != 0 || through || GetWindowRect(above, &mut rect).is_err() {
                    continue;
                }
                // The invisible resize border overlaps neighbours slightly.
                const EDGE: i32 = 12;
                if rect.left + EDGE < mine.right
                    && rect.right - EDGE > mine.left
                    && rect.top + EDGE < mine.bottom
                    && rect.bottom - EDGE > mine.top
                {
                    return true;
                }
            }
            false
        }
    }

    /// Whether `front` is `hwnd` or another window of the same program, such
    /// as a menu or a save dialog, which must keep the focus.
    unsafe fn same_program(front: HWND, hwnd: HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
        let (mut a, mut b) = (0u32, 0u32);
        GetWindowThreadProcessId(front, Some(&mut a));
        GetWindowThreadProcessId(hwnd, Some(&mut b));
        front == hwnd || (a != 0 && a == b)
    }

    /// Bring the app's window to the front and translate a position inside it
    /// to a position on the screen. `None` means the event must be dropped.
    pub fn aim_at_window(ev: &InputEvent, hwnd: Option<isize>) -> Option<InputEvent> {
        use windows::Win32::Graphics::Gdi::ClientToScreen;
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetWindowThreadProcessId,
        };
        let hwnd = HWND(hwnd? as *mut c_void);
        unsafe {
            if !IsWindow(hwnd).as_bool() {
                return None;
            }
            let front = GetForegroundWindow();
            if !same_program(front, hwnd) {
                // Windows only lets the thread that owns the front window hand
                // it over, so borrow that thread's input for a moment.
                let mine = GetCurrentThreadId();
                let theirs = GetWindowThreadProcessId(front, None);
                // A tapped Alt lifts the lock that stops a background
                // process from changing the front window.
                send_vk(VK_MENU, false, true);
                send_vk(VK_MENU, false, false);
                let _ = AttachThreadInput(mine, theirs, true);
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
                let _ = AttachThreadInput(mine, theirs, false);
                if !same_program(GetForegroundWindow(), hwnd) {
                    return None;
                }
            }
            let InputEvent::MouseMoveAbs { x, y } = ev else {
                return Some(ev.clone());
            };
            let _scope = DpiScope::match_window(hwnd);
            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client).ok()?;
            let mut point = windows::Win32::Foundation::POINT {
                x: (x.clamp(0.0, 1.0) * (client.right - 1).max(0) as f32) as i32,
                y: (y.clamp(0.0, 1.0) * (client.bottom - 1).max(0) as f32) as i32,
            };
            if !ClientToScreen(hwnd, &mut point).as_bool() {
                return None;
            }
            let _ = windows::Win32::UI::WindowsAndMessaging::SetCursorPos(point.x, point.y);
            // The cursor is already there; a zero relative move tells the app.
            Some(InputEvent::MouseMoveRel { dx: 0, dy: 0 })
        }
    }

    pub fn apply_input_event(
        ev: &InputEvent,
        held_keys: &Mutex<HashSet<u16>>,
        held_mouse: &Mutex<u8>,
        target_hwnd: Option<isize>,
        virt_cursor: &Mutex<(i32, i32)>,
    ) {
        unsafe {
            let bg_hwnd = target_hwnd
                .map(|h| HWND(h as *mut c_void))
                .filter(|h| IsWindow(*h).as_bool());
            // Client-area maths must use the window's own DPI mode, or a
            // click lands off target on a scaled laptop panel.
            let _dpi_scope = bg_hwnd.map(DpiScope::match_window);

            let make_lparam_xy = |x: i32, y: i32| -> LPARAM {
                let lo = (x as u16) as usize;
                let hi = (y as u16) as usize;
                LPARAM(((hi << 16) | lo) as isize)
            };

            match ev {
                InputEvent::MouseMoveRel { dx, dy } => {
                    if let Some(hwnd) = bg_hwnd {
                        let mut cr = RECT::default();
                        let _ = GetClientRect(hwnd, &mut cr);
                        let mut c = virt_cursor.lock().unwrap();
                        c.0 = (c.0 + *dx).clamp(0, cr.right.max(1) - 1);
                        c.1 = (c.1 + *dy).clamp(0, cr.bottom.max(1) - 1);
                        let _ = PostMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), make_lparam_xy(c.0, c.1));
                        return;
                    }
                    let inp = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: *dx,
                                dy: *dy,
                                dwFlags: MOUSEEVENTF_MOVE,
                                ..Default::default()
                            },
                        },
                    };
                    let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
                }
                InputEvent::MouseMoveAbs { x, y } => {
                    if let Some(hwnd) = bg_hwnd {
                        let mut cr = RECT::default();
                        let _ = GetClientRect(hwnd, &mut cr);
                        let cx = (x.clamp(0.0, 1.0) * (cr.right.max(1) as f32)).round() as i32;
                        let cy = (y.clamp(0.0, 1.0) * (cr.bottom.max(1) as f32)).round() as i32;
                        *virt_cursor.lock().unwrap() = (cx, cy);
                        let _ = PostMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), make_lparam_xy(cx, cy));
                        return;
                    }
                    let nx = (x.clamp(0.0, 1.0) * 65535.0).round() as i32;
                    let ny = (y.clamp(0.0, 1.0) * 65535.0).round() as i32;
                    let inp = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: nx,
                                dy: ny,
                                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                                ..Default::default()
                            },
                        },
                    };
                    let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
                }
                InputEvent::MouseButton { button, down } => {
                    let (bit, flag) = match button.as_str() {
                        "right" => (
                            2u8,
                            if *down {
                                MOUSEEVENTF_RIGHTDOWN
                            } else {
                                MOUSEEVENTF_RIGHTUP
                            },
                        ),
                        "middle" => (
                            4u8,
                            if *down {
                                MOUSEEVENTF_MIDDLEDOWN
                            } else {
                                MOUSEEVENTF_MIDDLEUP
                            },
                        ),
                        _ => (
                            1u8,
                            if *down {
                                MOUSEEVENTF_LEFTDOWN
                            } else {
                                MOUSEEVENTF_LEFTUP
                            },
                        ),
                    };
                    {
                        let mut mask = held_mouse.lock().unwrap();
                        if *down {
                            *mask |= bit;
                        } else {
                            *mask &= !bit;
                        }
                    }
                    if let Some(hwnd) = bg_hwnd {
                        let c = *virt_cursor.lock().unwrap();
                        let msg = match (button.as_str(), *down) {
                            ("right", true) => WM_RBUTTONDOWN,
                            ("right", false) => WM_RBUTTONUP,
                            ("middle", true) => WM_MBUTTONDOWN,
                            ("middle", false) => WM_MBUTTONUP,
                            (_, true) => WM_LBUTTONDOWN,
                            (_, false) => WM_LBUTTONUP,
                        };
                        let wp = if *down {
                            match button.as_str() {
                                "right" => WPARAM(0x0002),
                                "middle" => WPARAM(0x0010),
                                _ => WPARAM(0x0001),
                            }
                        } else {
                            WPARAM(0)
                        };
                        let _ = PostMessageW(hwnd, msg, wp, make_lparam_xy(c.0, c.1));
                        return;
                    }
                    let inp = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dwFlags: flag,
                                ..Default::default()
                            },
                        },
                    };
                    let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
                }
                InputEvent::MouseWheel { delta } => {
                    if let Some(hwnd) = bg_hwnd {
                        let c = *virt_cursor.lock().unwrap();
                        let wp = WPARAM(((*delta * 120) << 16) as usize);
                        let _ = PostMessageW(hwnd, WM_MOUSEWHEEL, wp, make_lparam_xy(c.0, c.1));
                        return;
                    }
                    let inp = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                mouseData: (*delta * 120) as u32,
                                dwFlags: MOUSEEVENTF_WHEEL,
                                ..Default::default()
                            },
                        },
                    };
                    let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
                }
                InputEvent::Key { code, down } => {
                    let upper = code.trim().to_ascii_uppercase();
                    if upper == "WHEEL_UP" || upper == "WHEEL_DOWN" {
                        if *down {
                            let delta = if upper == "WHEEL_UP" { 1i32 } else { -1i32 };
                            let ev_w = InputEvent::MouseWheel { delta };
                            apply_input_event(&ev_w, held_keys, held_mouse, target_hwnd, virt_cursor);
                        }
                        return;
                    }
                    if upper == "MOUSE_LEFT" || upper == "MOUSE_RIGHT" || upper == "MOUSE_MIDDLE" {
                        let btn = if upper == "MOUSE_RIGHT" {
                            "right"
                        } else if upper == "MOUSE_MIDDLE" {
                            "middle"
                        } else {
                            "left"
                        };
                        let ev_btn = InputEvent::MouseButton {
                            button: btn.to_string(),
                            down: *down,
                        };
                        apply_input_event(&ev_btn, held_keys, held_mouse, target_hwnd, virt_cursor);
                        return;
                    }
                    let Some((vk, extended)) = resolve_virtual_key(code) else {
                        return;
                    };
                    {
                        let mut keys = held_keys.lock().unwrap();
                        if *down {
                            keys.insert(vk.0);
                        } else {
                            keys.remove(&vk.0);
                        }
                    }
                    if let Some(hwnd) = bg_hwnd {
                        post_vk(hwnd, vk, extended, *down);
                    } else {
                        send_vk(vk, extended, *down);
                    }
                }
                InputEvent::Text { text } => {
                    if let Some(hwnd) = bg_hwnd {
                        for unit in text.encode_utf16() {
                            let _ = PostMessageW(hwnd, WM_CHAR, WPARAM(unit as usize), LPARAM(1));
                        }
                        return;
                    }
                    let mut batch = Vec::new();
                    for unit in text.encode_utf16() {
                        batch.push(INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VIRTUAL_KEY(0),
                                    wScan: unit,
                                    dwFlags: KEYEVENTF_UNICODE,
                                    ..Default::default()
                                },
                            },
                        });
                        batch.push(INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VIRTUAL_KEY(0),
                                    wScan: unit,
                                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                                    ..Default::default()
                                },
                            },
                        });
                    }
                    if !batch.is_empty() {
                        let _ = SendInput(&batch, std::mem::size_of::<INPUT>() as i32);
                    }
                }
                InputEvent::ReleaseAll | InputEvent::CloseWindow | InputEvent::SetMode { .. } => {}
            }
        }
    }

    pub fn release_all(
        held_keys: &Mutex<HashSet<u16>>,
        held_mouse: &Mutex<u8>,
        target_hwnd: Option<isize>,
    ) {
        let bg_hwnd = unsafe {
            target_hwnd
                .map(|h| HWND(h as *mut c_void))
                .filter(|h| IsWindow(*h).as_bool())
        };
        let keys: Vec<u16> = {
            let mut set = held_keys.lock().unwrap();
            set.drain().collect()
        };
        for code in keys {
            let vk = VIRTUAL_KEY(code);
            let extended = is_extended_vk(vk);
            unsafe {
                if let Some(hwnd) = bg_hwnd {
                    post_vk(hwnd, vk, extended, false);
                } else {
                    send_vk(vk, extended, false);
                }
            }
        }
        let mouse_mask = {
            let mut m = held_mouse.lock().unwrap();
            let val = *m;
            *m = 0;
            val
        };
        unsafe {
            if let Some(hwnd) = bg_hwnd {
                if mouse_mask & 1 != 0 {
                    let _ = PostMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), LPARAM(0));
                }
                if mouse_mask & 2 != 0 {
                    let _ = PostMessageW(hwnd, WM_RBUTTONUP, WPARAM(0), LPARAM(0));
                }
                if mouse_mask & 4 != 0 {
                    let _ = PostMessageW(hwnd, WM_MBUTTONUP, WPARAM(0), LPARAM(0));
                }
                return;
            }
            if mouse_mask & 1 != 0 {
                let inp = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dwFlags: MOUSEEVENTF_LEFTUP,
                            ..Default::default()
                        },
                    },
                };
                let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
            }
            if mouse_mask & 2 != 0 {
                let inp = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dwFlags: MOUSEEVENTF_RIGHTUP,
                            ..Default::default()
                        },
                    },
                };
                let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
            }
            if mouse_mask & 4 != 0 {
                let inp = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dwFlags: MOUSEEVENTF_MIDDLEUP,
                            ..Default::default()
                        },
                    },
                };
                let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
            }
        }
    }

    unsafe fn post_vk(hwnd: HWND, vk: VIRTUAL_KEY, extended: bool, down: bool) {
        let scan = MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) as isize;
        let ext_bit = if extended { 1isize << 24 } else { 0 };
        let lparam = if down {
            1isize | (scan << 16) | ext_bit
        } else {
            1isize | (scan << 16) | ext_bit | (1isize << 30) | (1isize << 31)
        };
        let msg = if down { WM_KEYDOWN } else { WM_KEYUP };
        let _ = PostMessageW(hwnd, msg, WPARAM(vk.0 as usize), LPARAM(lparam));
    }

    unsafe fn send_vk(vk: VIRTUAL_KEY, extended: bool, down: bool) {
        let scan = MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) as u16;
        let mut flags = if scan != 0 {
            KEYEVENTF_SCANCODE
        } else {
            Default::default()
        };
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        let inp = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }

    fn is_extended_vk(vk: VIRTUAL_KEY) -> bool {
        matches!(
            vk,
            VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_INSERT | VK_DELETE | VK_HOME | VK_END
                | VK_PRIOR | VK_NEXT
        )
    }

    fn resolve_virtual_key(code: &str) -> Option<(VIRTUAL_KEY, bool)> {
        let upper = code.trim().to_ascii_uppercase();
        let vk = match upper.as_str() {
            "A" => VK_A,
            "B" => VK_B,
            "C" => VK_C,
            "D" => VK_D,
            "E" => VK_E,
            "F" => VK_F,
            "G" => VK_G,
            "H" => VK_H,
            "I" => VK_I,
            "J" => VK_J,
            "K" => VK_K,
            "L" => VK_L,
            "M" => VK_M,
            "N" => VK_N,
            "O" => VK_O,
            "P" => VK_P,
            "Q" => VK_Q,
            "R" => VK_R,
            "S" => VK_S,
            "T" => VK_T,
            "U" => VK_U,
            "V" => VK_V,
            "W" => VK_W,
            "X" => VK_X,
            "Y" => VK_Y,
            "Z" => VK_Z,
            "0" => VK_0,
            "1" => VK_1,
            "2" => VK_2,
            "3" => VK_3,
            "4" => VK_4,
            "5" => VK_5,
            "6" => VK_6,
            "7" => VK_7,
            "8" => VK_8,
            "9" => VK_9,
            "SPACE" | " " => VK_SPACE,
            "SHIFT" | "LSHIFT" => VK_LSHIFT,
            "CTRL" | "CONTROL" | "LCTRL" => VK_CONTROL,
            "ALT" | "LALT" => VK_MENU,
            "TAB" => VK_TAB,
            "ESC" | "ESCAPE" => VK_ESCAPE,
            "ENTER" | "RETURN" => VK_RETURN,
            "BACKSPACE" | "BACK" => VK_BACK,
            "UP" | "ARROWUP" => VK_UP,
            "DOWN" | "ARROWDOWN" => VK_DOWN,
            "LEFT" | "ARROWLEFT" => VK_LEFT,
            "RIGHT" | "ARROWRIGHT" => VK_RIGHT,
            "INSERT" => VK_INSERT,
            "DELETE" => VK_DELETE,
            "HOME" => VK_HOME,
            "END" => VK_END,
            "PAGEUP" => VK_PRIOR,
            "PAGEDOWN" => VK_NEXT,
            "F1" => VK_F1,
            "F2" => VK_F2,
            "F3" => VK_F3,
            "F4" => VK_F4,
            "F5" => VK_F5,
            "F6" => VK_F6,
            "F7" => VK_F7,
            "F8" => VK_F8,
            "F9" => VK_F9,
            "F10" => VK_F10,
            "F11" => VK_F11,
            "F12" => VK_F12,
            _ => return None,
        };
        let _ = VK_SHIFT;
        Some((vk, is_extended_vk(vk)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_packet_header_is_nine_bytes_little_endian() {
        let pkt = encode_media_packet(PACKET_VIDEO_JPEG, 1280, 720, &[0xFF, 0xD8, 0xFF]);
        assert_eq!(pkt.len(), 12);
        assert_eq!(pkt[0], PACKET_VIDEO_JPEG);
        assert_eq!(u32::from_le_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]), 3);
        assert_eq!(u16::from_le_bytes([pkt[5], pkt[6]]), 1280);
        assert_eq!(u16::from_le_bytes([pkt[7], pkt[8]]), 720);
        assert_eq!(&pkt[9..], &[0xFF, 0xD8, 0xFF]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_screen_capture_produces_valid_jpeg() {
        // Headless CI without an interactive desktop may fail GetDC/BitBlt, so
        // only assert JPEG structure when a desktop surface is returned.
        if let Some(frame) = win_impl::capture_one_jpeg(CaptureSpec::clamped(640, 360, 30, 60)) {
            assert!(frame.width >= 320 && frame.height >= 180);
            assert!(frame.jpeg.len() > 100);
            assert_eq!(&frame.jpeg[0..3], &[0xFF, 0xD8, 0xFF]);
        }
    }
}
