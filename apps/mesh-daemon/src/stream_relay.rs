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
}

impl Default for StreamTargetConfig {
    fn default() -> Self {
        Self {
            pid: None,
            exe_stem: None,
            prev_fg_hwnd: None,
            background_mode: true,
            background_input: true,
        }
    }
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
        }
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
        if prev == 0 {
            self.ensure_workers_started();
        }
        ViewerGuard {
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
        let target_cfg = self.target.lock().unwrap().clone();
        let hwnd = *self.resolved_hwnd.lock().unwrap();
        for ev in events {
            match ev {
                InputEvent::ReleaseAll => self.release_all_inputs(),
                InputEvent::SetMode {
                    background_mode,
                    background_input,
                } => {
                    self.set_input_mode(*background_mode, *background_input);
                }
                _ => {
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
    viewers: Arc<AtomicUsize>,
    running: Arc<AtomicBool>,
    pub video_rx: watch::Receiver<Option<Arc<VideoFrame>>>,
    pub audio_rx: broadcast::Receiver<Arc<AudioFrame>>,
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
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
    use windows::Win32::Foundation::{BOOL, HGLOBAL, HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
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
        EnumWindows, GetClientRect, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW,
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

    fn collect_descendant_pids(root_pid: u32, stem_hint: Option<&str>) -> Vec<u32> {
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
                    if pids.contains(ppid) && !pids.contains(pid) {
                        pids.push(*pid);
                        changed = true;
                    }
                }
            }
            if let Some(stem) = stem_hint {
                for (pid, _, name) in &entries {
                    if name.starts_with(stem) && !pids.contains(pid) {
                        pids.push(*pid);
                    }
                }
            }
        }
        pids
    }

    fn find_game_hwnd(root_pid: u32, stem_hint: Option<&str>) -> Option<HWND> {
        let pids = collect_descendant_pids(root_pid, stem_hint);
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

    unsafe fn enforce_background_window(hwnd: HWND, prev_fg: Option<isize>, use_cloak: bool) {
        let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSIZE;
        if let Some(mon) = secondary_monitor_rect() {
            let _ = SetWindowPos(hwnd, HWND_BOTTOM, mon.left + 8, mon.top + 8, 0, 0, flags);
        } else {
            let _ = SetWindowPos(
                hwnd,
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE,
            );
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let want = ex
                | (WS_EX_NOACTIVATE.0 as isize)
                | (WS_EX_TOOLWINDOW.0 as isize)
                | (WS_EX_TRANSPARENT.0 as isize)
                | (WS_EX_LAYERED.0 as isize);
            if want != ex {
                let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
            }
            let alpha = if use_cloak { 1u8 } else { 255u8 };
            let _ = SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), alpha, LWA_ALPHA);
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

    unsafe fn frame_has_nonblack_pixels(bits: *const u8, width: u32, height: u32) -> bool {
        if bits.is_null() || width < 16 || height < 16 {
            return false;
        }
        let stride = (width as usize) * 4;
        for gy in 1..=4 {
            let y = ((height as usize) * gy) / 5;
            for gx in 1..=4 {
                let x = ((width as usize) * gx) / 5;
                let off = y * stride + x * 4;
                if *bits.add(off) > 4 || *bits.add(off + 1) > 4 || *bits.add(off + 2) > 4 {
                    return true;
                }
            }
        }
        false
    }

    unsafe fn capture_hwnd_to_surface(
        hwnd: HWND,
        screen_dc: HDC,
        surface: &CaptureSurface,
    ) -> bool {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return false;
        }
        let win_w = (rect.right - rect.left).max(1);
        let win_h = (rect.bottom - rect.top).max(1);
        if win_w < 64 || win_h < 64 {
            return false;
        }
        let tmp_dc = CreateCompatibleDC(screen_dc);
        if tmp_dc.is_invalid() {
            return false;
        }
        let tmp_bmp = CreateCompatibleBitmap(screen_dc, win_w, win_h);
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
                0,
                0,
                win_w,
                win_h,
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
            let _ = SetProcessDPIAware();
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
            let mut use_cloak = true;
            let mut black_streak = 0u32;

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
                        target_hwnd = cached.or_else(|| find_game_hwnd(pid, tcfg.exe_stem.as_deref()));
                        if let Some(h) = target_hwnd {
                            *resolved_hwnd.lock().unwrap() = Some(h.0 as isize);
                            if tcfg.background_mode {
                                enforce_background_window(h, tcfg.prev_fg_hwnd, use_cloak);
                            }
                        }
                    }

                    let (src_w, src_h) = if let Some(h) = target_hwnd {
                        let mut r = RECT::default();
                        if GetWindowRect(h, &mut r).is_ok() && (r.right - r.left) >= 200 && (r.bottom - r.top) >= 150 {
                            (r.right - r.left, r.bottom - r.top)
                        } else {
                            screen_dimensions(screen_dc)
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

                    let ok = if let Some(s) = &surface {
                        if let Some(h) = target_hwnd {
                            let win_ok = capture_hwnd_to_surface(h, screen_dc, s);
                            if win_ok && use_cloak && !frame_has_nonblack_pixels(s.bits, s.width, s.height) {
                                black_streak += 1;
                                if black_streak >= 8 {
                                    // Some drivers pause alpha=1 DWM surfaces; stay at HWND_BOTTOM at full alpha.
                                    use_cloak = false;
                                }
                            } else {
                                black_streak = 0;
                            }
                            if win_ok {
                                true
                            } else {
                                StretchBlt(
                                    s.mem_dc,
                                    0,
                                    0,
                                    out_w as i32,
                                    out_h as i32,
                                    screen_dc,
                                    0,
                                    0,
                                    src_w,
                                    src_h,
                                    SRCCOPY,
                                )
                                .as_bool()
                            }
                        } else {
                            StretchBlt(
                                s.mem_dc,
                                0,
                                0,
                                out_w as i32,
                                out_h as i32,
                                screen_dc,
                                0,
                                0,
                                src_w,
                                src_h,
                                SRCCOPY,
                            )
                            .as_bool()
                        }
                    } else {
                        false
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
                InputEvent::ReleaseAll | InputEvent::SetMode { .. } => {}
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
