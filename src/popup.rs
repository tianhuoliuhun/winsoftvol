//! Modern Windows 11 Fluent-style popup menu for the system tray icon.
//!
//! Replaces the classic Win32 `HMENU` with a rounded, DPI-aware, theme-aware
//! (auto dark/light) double-buffered GDI popup window featuring:
//! - Live volume percentage, mute button, and interactive drag slider
//! - Drawn pill toggle switches for software volume, night mode, and autostart
//! - Direct cap-preset pills, output device allow-list rows, and language pills
//! - Compact footer actions (Config / About / Quit)

use std::{
    cell::RefCell,
    collections::VecDeque,
    mem::size_of,
    sync::{Mutex, OnceLock},
};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
            },
            Gdi::{
                BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
                CreatePen, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint,
                FillRect, GetMonitorInfoW, MonitorFromPoint, RoundRect, SelectObject, SetBkMode,
                SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
                DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_SINGLELINE,
                DT_VCENTER, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HFONT, MONITORINFO,
                MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY,
                TRANSPARENT,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos,
            GetWindowLongPtrW, IsWindowVisible, PostMessageW, RegisterClassW, SetForegroundWindow,
            SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW, GWLP_USERDATA,
            HWND_TOPMOST, SWP_SHOWWINDOW, SW_HIDE, WM_ACTIVATE, WM_CREATE, WM_ERASEBKGND,
            WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
            WNDCLASSW, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        },
    },
};

use crate::i18n;

// Avoid pulling in an extra windows crate feature just for pointer capture during slider drags.
extern "system" {
    fn SetCapture(hwnd: HWND) -> HWND;
    fn ReleaseCapture() -> i32;
}

const CLASS_NAME: PCWSTR = w!("WinSoftVolFluentPopup");
const WA_INACTIVE: usize = 0;
const VK_ESCAPE: usize = 0x1B;
const WM_REFRESH_SIGNAL: u32 = 0x8001;

const BASE_WIDTH: i32 = 296;
const PAD_X: i32 = 12;
const PAD_TOP: i32 = 12;
const PAD_BOTTOM: i32 = 10;
const SECTION_GAP: i32 = 8;

/// User actions emitted by the popup window back to the main event loop.
#[derive(Debug, Clone)]
pub enum PopupAction {
    SetVolume(f32),
    AdjustVolume(f32),
    ToggleMute,
    ToggleSoftvol,
    ToggleNight,
    ToggleAutostart,
    SetCap(u32),
    SelectAllDevices,
    ToggleDevice(String),
    SetLanguage(i18n::Lang),
    OpenConfig,
    ShowAbout,
    Quit,
}

/// Snapshot of runtime state rendered by the popup menu.
#[derive(Debug, Clone)]
pub struct PopupSnapshot {
    pub connected: bool,
    pub volume_pct: u32,
    pub muted: bool,
    pub cap_percent: u32,
    pub cap_presets: Vec<u32>,
    pub softvol: bool,
    pub night: bool,
    pub autostart: bool,
    pub all_devices: bool,
    pub devices: Vec<(String, bool)>,
    pub lang: i18n::Lang,
}

#[derive(Clone, Copy)]
struct Palette {
    dark: bool,
    bg: u32,
    card: u32,
    hover: u32,
    border: u32,
    divider: u32,
    text: u32,
    text_dim: u32,
    accent: u32,
    accent_text: u32,
    danger: u32,
    danger_hover: u32,
    track: u32,
    toggle_off: u32,
    thumb: u32,
}

impl Palette {
    fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                bg: rgb(32, 32, 32),
                card: rgb(43, 43, 43),
                hover: rgb(56, 56, 56),
                border: rgb(62, 62, 62),
                divider: rgb(54, 54, 54),
                text: rgb(245, 245, 245),
                text_dim: rgb(168, 168, 168),
                accent: rgb(96, 205, 255),
                accent_text: rgb(16, 24, 32),
                danger: rgb(240, 100, 100),
                danger_hover: rgb(72, 36, 36),
                track: rgb(72, 72, 72),
                toggle_off: rgb(88, 88, 88),
                thumb: rgb(255, 255, 255),
            }
        } else {
            Self {
                dark: false,
                bg: rgb(243, 243, 243),
                card: rgb(255, 255, 255),
                hover: rgb(232, 232, 232),
                border: rgb(214, 214, 214),
                divider: rgb(224, 224, 224),
                text: rgb(26, 26, 26),
                text_dim: rgb(96, 96, 96),
                accent: rgb(0, 95, 184),
                accent_text: rgb(255, 255, 255),
                danger: rgb(196, 43, 28),
                danger_hover: rgb(250, 225, 225),
                track: rgb(212, 212, 212),
                toggle_off: rgb(180, 180, 180),
                thumb: rgb(255, 255, 255),
            }
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn system_prefers_dark() -> bool {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) = hkcu.open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Themes\Personalize")
    {
        if let Ok(val) = key.get_value::<u32, _>("AppsUseLightTheme") {
            return val == 0;
        }
    }
    true
}

fn dpi_scale(hwnd: HWND) -> f32 {
    extern "system" {
        fn GetDpiForWindow(hwnd: HWND) -> u32;
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HitId {
    MuteBtn,
    Slider,
    Softvol,
    Night,
    Autostart,
    Cap(u32),
    AllDevices,
    Device(String),
    Lang(i18n::Lang),
    OpenConfig,
    About,
    Quit,
}

#[derive(Clone)]
struct HitZone {
    rect: RECT,
    id: HitId,
}

struct Layout {
    width: i32,
    height: i32,
    header_card: RECT,
    slider_track: RECT,
    zones: Vec<HitZone>,
}

fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
    RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

fn pt_in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn s(v: i32, scale: f32) -> i32 {
    (v as f32 * scale).round() as i32
}

fn build_layout(snap: &PopupSnapshot, scale: f32) -> Layout {
    let w = s(BASE_WIDTH, scale);
    let px = s(PAD_X, scale);
    let mut y = s(PAD_TOP, scale);
    let inner_w = w - px * 2;
    let mut zones = Vec::new();

    // Header card: title + volume readout + mute button + slider
    let card_h = s(78, scale);
    let header_card = rect(px, y, px + inner_w, y + card_h);
    let mute_size = s(30, scale);
    let mute_rect = rect(
        header_card.left + s(10, scale),
        header_card.top + s(38, scale),
        header_card.left + s(10, scale) + mute_size,
        header_card.top + s(38, scale) + mute_size,
    );
    let slider_track = rect(
        mute_rect.right + s(10, scale),
        mute_rect.top,
        header_card.right - s(12, scale),
        mute_rect.bottom,
    );
    zones.push(HitZone {
        rect: mute_rect,
        id: HitId::MuteBtn,
    });
    zones.push(HitZone {
        rect: slider_track,
        id: HitId::Slider,
    });
    y += card_h + s(SECTION_GAP, scale);

    // Toggle rows
    let row_h = s(34, scale);
    for id in [HitId::Softvol, HitId::Night, HitId::Autostart] {
        zones.push(HitZone {
            rect: rect(px, y, px + inner_w, y + row_h),
            id,
        });
        y += row_h + s(2, scale);
    }
    y += s(SECTION_GAP, scale);

    // Cap presets section label + pill buttons
    y += s(20, scale); // label height
    let pill_h = s(28, scale);
    let preset_count = snap.cap_presets.len().max(1) as i32;
    let gap = s(6, scale);
    let pill_w = (inner_w - gap * (preset_count - 1)) / preset_count;
    for (i, &pct) in snap.cap_presets.iter().enumerate() {
        let l = px + i as i32 * (pill_w + gap);
        let r = if i + 1 == snap.cap_presets.len() {
            px + inner_w
        } else {
            l + pill_w
        };
        zones.push(HitZone {
            rect: rect(l, y, r, y + pill_h),
            id: HitId::Cap(pct),
        });
    }
    y += pill_h + s(SECTION_GAP + 4, scale);

    // Devices section
    y += s(20, scale); // label height
    let dev_row_h = s(30, scale);
    zones.push(HitZone {
        rect: rect(px, y, px + inner_w, y + dev_row_h),
        id: HitId::AllDevices,
    });
    y += dev_row_h + s(2, scale);
    for (name, _) in &snap.devices {
        zones.push(HitZone {
            rect: rect(px, y, px + inner_w, y + dev_row_h),
            id: HitId::Device(name.clone()),
        });
        y += dev_row_h + s(2, scale);
    }
    y += s(SECTION_GAP, scale);

    // Language segmented selector
    let lang_h = s(28, scale);
    let lang_gap = s(6, scale);
    let lang_w = (inner_w - lang_gap * 2) / 3;
    for (i, lang) in i18n::Lang::ALL.iter().enumerate() {
        let l = px + i as i32 * (lang_w + lang_gap);
        let r = if i == 2 { px + inner_w } else { l + lang_w };
        zones.push(HitZone {
            rect: rect(l, y, r, y + lang_h),
            id: HitId::Lang(*lang),
        });
    }
    y += lang_h + s(SECTION_GAP + 4, scale);

    // Footer actions (Config | About | Quit)
    let foot_h = s(30, scale);
    let foot_gap = s(6, scale);
    let foot_w = (inner_w - foot_gap * 2) / 3;
    for (i, id) in [HitId::OpenConfig, HitId::About, HitId::Quit]
        .into_iter()
        .enumerate()
    {
        let l = px + i as i32 * (foot_w + foot_gap);
        let r = if i == 2 { px + inner_w } else { l + foot_w };
        zones.push(HitZone {
            rect: rect(l, y, r, y + foot_h),
            id,
        });
    }
    y += foot_h + s(PAD_BOTTOM, scale);

    Layout {
        width: w,
        height: y,
        header_card,
        slider_track,
        zones,
    }
}

struct PopupState {
    snapshot: PopupSnapshot,
    hovered: Option<HitId>,
    dragging_slider: bool,
    dark: bool,
}

static ACTION_QUEUE: OnceLock<Mutex<VecDeque<PopupAction>>> = OnceLock::new();

fn global_queue() -> &'static Mutex<VecDeque<PopupAction>> {
    ACTION_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn push_action(action: PopupAction) {
    if let Ok(mut q) = global_queue().lock() {
        q.push_back(action);
    }
}

/// Drain pending user actions emitted by the popup menu.
pub fn drain_actions() -> Vec<PopupAction> {
    if let Ok(mut q) = global_queue().lock() {
        q.drain(..).collect()
    } else {
        Vec::new()
    }
}

pub struct PopupMenu {
    hwnd: HWND,
    state: Box<RefCell<PopupState>>,
}

impl PopupMenu {
    pub fn new(initial: PopupSnapshot) -> anyhow::Result<Self> {
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }

        let dark = system_prefers_dark();
        let state = Box::new(RefCell::new(PopupState {
            snapshot: initial,
            hovered: None,
            dragging_slider: false,
            dark,
        }));
        let state_ptr: *mut RefCell<PopupState> = &*state as *const _ as *mut _;

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                CLASS_NAME,
                w!("WinSoftVol"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                BASE_WIDTH,
                400,
                None,
                None,
                hinstance,
                Some(state_ptr as *const _),
            )
        };
        if hwnd.0 == 0 {
            anyhow::bail!("failed to create popup menu window");
        }

        apply_dwm_style(hwnd, dark);

        Ok(Self { hwnd, state })
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    /// Update state and repaint if visible.
    pub fn update(&self, snapshot: PopupSnapshot) {
        let mut st = self.state.borrow_mut();
        st.snapshot = snapshot;
        st.dark = system_prefers_dark();
        drop(st);
        if self.is_visible() {
            apply_dwm_style(self.hwnd, self.state.borrow().dark);
            self.reposition_and_resize(None);
            unsafe {
                let _ = PostMessageW(self.hwnd, WM_REFRESH_SIGNAL, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Show the popup near the current cursor position (or toggle closed if visible).
    pub fn toggle_at_cursor(&self, snapshot: PopupSnapshot) {
        if self.is_visible() {
            self.hide();
            return;
        }
        let dark = system_prefers_dark();
        {
            let mut st = self.state.borrow_mut();
            st.snapshot = snapshot;
            st.dark = dark;
            st.hovered = None;
            st.dragging_slider = false;
        }
        apply_dwm_style(self.hwnd, dark);

        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.reposition_and_resize(Some(pt));
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            let _ = PostMessageW(self.hwnd, WM_REFRESH_SIGNAL, WPARAM(0), LPARAM(0));
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn reposition_and_resize(&self, anchor: Option<POINT>) {
        let scale = dpi_scale(self.hwnd);
        let layout = build_layout(&self.state.borrow().snapshot, scale);
        let w = layout.width;
        let h = layout.height;

        if let Some(pt) = anchor {
            let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (x, y) = if unsafe { GetMonitorInfoW(monitor, &mut mi).as_bool() } {
                let work = mi.rcWork;
                let mut x = pt.x - w / 2;
                let mut y = pt.y - h - s(10, scale);
                if x + w > work.right - s(6, scale) {
                    x = work.right - w - s(6, scale);
                }
                if x < work.left + s(6, scale) {
                    x = work.left + s(6, scale);
                }
                if y < work.top + s(6, scale) {
                    y = pt.y + s(10, scale);
                }
                if y + h > work.bottom - s(6, scale) {
                    y = work.bottom - h - s(6, scale);
                }
                (x, y)
            } else {
                (pt.x - w / 2, pt.y - h - 10)
            };
            unsafe {
                let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
            }
        } else {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    w,
                    h,
                    windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
                );
            }
        }
    }
}

impl Drop for PopupMenu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn apply_dwm_style(hwnd: HWND, dark: bool) {
    let dark_val: i32 = if dark { 1 } else { 0 };
    let corner_val: u32 = DWMWCP_ROUND.0 as u32;
    let border_val: u32 = if dark {
        rgb(68, 68, 68)
    } else {
        rgb(208, 208, 208)
    };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const _ as *const _,
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_val as *const _ as *const _,
            size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_val as *const _ as *const _,
            size_of::<u32>() as u32,
        );
    }
}

fn make_font(height_px: i32, bold: bool) -> HFONT {
    let weight = if bold { FW_SEMIBOLD.0 } else { FW_NORMAL.0 } as i32;
    unsafe {
        CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Microsoft YaHei UI"),
        )
    }
}

unsafe fn draw_round_rect(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    r: RECT,
    radius: i32,
    fill_color: u32,
    border_color: Option<u32>,
) {
    let brush = CreateSolidBrush(COLORREF(fill_color));
    let pen = match border_color {
        Some(c) => CreatePen(PS_SOLID, 1, COLORREF(c)),
        None => CreatePen(PS_SOLID, 1, COLORREF(fill_color)),
    };
    let old_brush = SelectObject(hdc, brush);
    let old_pen = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(brush);
    let _ = DeleteObject(pen);
}

unsafe fn draw_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    mut r: RECT,
    color: u32,
    flags: u32,
) {
    if text.is_empty() {
        return;
    }
    SetTextColor(hdc, COLORREF(color));
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }
    let _ = DrawTextW(
        hdc,
        &mut wide,
        &mut r,
        windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(flags | DT_SINGLELINE.0 | DT_VCENTER.0),
    );
}

unsafe fn draw_toggle(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    right: i32,
    center_y: i32,
    on: bool,
    pal: Palette,
    scale: f32,
) {
    let tw = s(36, scale);
    let th = s(18, scale);
    let r = rect(right - tw, center_y - th / 2, right, center_y + th / 2);
    let track_c = if on { pal.accent } else { pal.toggle_off };
    draw_round_rect(hdc, r, th, track_c, None);

    let knob = s(12, scale);
    let pad = (th - knob) / 2;
    let kl = if on { r.right - pad - knob } else { r.left + pad };
    let kr = rect(kl, r.top + pad, kl + knob, r.top + pad + knob);
    let knob_c = if on && pal.dark {
        pal.accent_text
    } else {
        pal.thumb
    };
    draw_round_rect(hdc, kr, knob, knob_c, None);
}

unsafe fn paint_popup(
    hwnd: HWND,
    snap: &PopupSnapshot,
    hovered: &Option<HitId>,
    dragging_slider: bool,
    dark: bool,
) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);

    let mem_dc = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, bmp);

    let scale = dpi_scale(hwnd).clamp(0.75, 4.0);
    let pal = Palette::for_theme(dark);
    let layout = build_layout(snap, scale);
    let str_tbl = i18n::strings();

    // Background fill
    let bg_brush = CreateSolidBrush(COLORREF(pal.bg));
    FillRect(mem_dc, &rc, bg_brush);
    let _ = DeleteObject(bg_brush);
    SetBkMode(mem_dc, TRANSPARENT);

    let font_sm = make_font(s(12, scale), false);
    let font_md = make_font(s(13, scale), false);
    let font_md_b = make_font(s(13, scale), true);
    let font_lg_b = make_font(s(18, scale), true);
    let old_font = SelectObject(mem_dc, font_md);

    // Header Card
    let card = layout.header_card;
    draw_round_rect(mem_dc, card, s(10, scale), pal.card, Some(pal.border));

    // App title + live status dot
    let dot_r = s(4, scale);
    let dot_x = card.left + s(12, scale);
    let dot_y = card.top + s(19, scale);
    let dot_c = if !snap.connected {
        pal.text_dim
    } else if snap.muted {
        pal.danger
    } else {
        pal.accent
    };
    draw_round_rect(
        mem_dc,
        rect(dot_x, dot_y - dot_r, dot_x + dot_r * 2, dot_y + dot_r),
        dot_r * 2,
        dot_c,
        None,
    );

    SelectObject(mem_dc, font_md_b);
    let title = if snap.lang == i18n::Lang::En {
        "WinSoftVol"
    } else {
        "软音桥 · WinSoftVol"
    };
    draw_text(
        mem_dc,
        title,
        rect(
            dot_x + dot_r * 2 + s(7, scale),
            card.top + s(6, scale),
            card.right - s(80, scale),
            card.top + s(32, scale),
        ),
        pal.text,
        DT_LEFT.0,
    );

    // Live percentage readout
    SelectObject(mem_dc, font_lg_b);
    let pct_str = if !snap.connected {
        "—".to_string()
    } else if snap.muted {
        match snap.lang {
            i18n::Lang::En => "Muted".to_string(),
            i18n::Lang::ZhCn => "静音".to_string(),
            i18n::Lang::ZhTw => "靜音".to_string(),
        }
    } else {
        format!("{}%", snap.volume_pct)
    };
    let pct_color = if snap.muted { pal.danger } else { pal.text };
    draw_text(
        mem_dc,
        &pct_str,
        rect(
            card.right - s(84, scale),
            card.top + s(5, scale),
            card.right - s(12, scale),
            card.top + s(33, scale),
        ),
        pct_color,
        DT_RIGHT.0,
    );

    // Mute button
    let mute_zone = layout.zones.iter().find(|z| z.id == HitId::MuteBtn).unwrap();
    let mute_bg = if hovered.as_ref() == Some(&HitId::MuteBtn) {
        if snap.muted {
            pal.danger_hover
        } else {
            pal.hover
        }
    } else if snap.muted {
        pal.danger_hover
    } else {
        pal.card
    };
    draw_round_rect(mem_dc, mute_zone.rect, s(6, scale), mute_bg, None);
    SelectObject(mem_dc, font_md);
    let mute_glyph = if snap.muted { "🔇" } else { "🔊" };
    draw_text(
        mem_dc,
        mute_glyph,
        mute_zone.rect,
        if snap.muted { pal.danger } else { pal.text },
        DT_CENTER.0,
    );

    // Volume slider
    let track = layout.slider_track;
    let cy = (track.top + track.bottom) / 2;
    let bar_h = s(5, scale);
    let full_bar = rect(track.left, cy - bar_h / 2, track.right, cy + bar_h - bar_h / 2);
    draw_round_rect(mem_dc, full_bar, bar_h, pal.track, None);

    let frac = if snap.connected {
        (snap.volume_pct as f32 / 100.0).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let bar_w = (full_bar.right - full_bar.left).max(1);
    let fill_x = full_bar.left + (bar_w as f32 * frac).round() as i32;
    let slider_color = if snap.muted { pal.danger } else { pal.accent };
    if fill_x > full_bar.left {
        let filled_bar = rect(full_bar.left, full_bar.top, fill_x, full_bar.bottom);
        draw_round_rect(mem_dc, filled_bar, bar_h, slider_color, None);
    }
    let thumb_r = if dragging_slider || hovered.as_ref() == Some(&HitId::Slider) {
        s(8, scale)
    } else {
        s(7, scale)
    };
    let thumb_rect = rect(
        fill_x - thumb_r,
        cy - thumb_r,
        fill_x + thumb_r,
        cy + thumb_r,
    );
    draw_round_rect(mem_dc, thumb_rect, thumb_r * 2, slider_color, Some(pal.card));

    // Toggle rows
    SelectObject(mem_dc, font_md);
    for (id, label, on) in [
        (HitId::Softvol, str_tbl.menu_softvol, snap.softvol),
        (HitId::Night, str_tbl.menu_night, snap.night),
        (HitId::Autostart, str_tbl.menu_autostart, snap.autostart),
    ] {
        let z = layout.zones.iter().find(|z| z.id == id).unwrap();
        if hovered.as_ref() == Some(&id) {
            draw_round_rect(mem_dc, z.rect, s(7, scale), pal.hover, None);
        }
        draw_text(
            mem_dc,
            label,
            rect(
                z.rect.left + s(10, scale),
                z.rect.top,
                z.rect.right - s(52, scale),
                z.rect.bottom,
            ),
            pal.text,
            DT_LEFT.0 | DT_END_ELLIPSIS.0,
        );
        draw_toggle(
            mem_dc,
            z.rect.right - s(10, scale),
            (z.rect.top + z.rect.bottom) / 2,
            on,
            pal,
            scale,
        );
    }

    // Section: Max volume
    let first_cap = layout
        .zones
        .iter()
        .find(|z| matches!(z.id, HitId::Cap(_)));
    if let Some(fc) = first_cap {
        SelectObject(mem_dc, font_sm);
        draw_text(
            mem_dc,
            str_tbl.menu_volcap,
            rect(
                s(PAD_X, scale) + s(4, scale),
                fc.rect.top - s(20, scale),
                rc.right - s(PAD_X, scale),
                fc.rect.top - s(2, scale),
            ),
            pal.text_dim,
            DT_LEFT.0,
        );
    }
    SelectObject(mem_dc, font_sm);
    for z in &layout.zones {
        if let HitId::Cap(pct) = z.id {
            let active = pct == snap.cap_percent;
            let bg = if active {
                pal.accent
            } else if hovered.as_ref() == Some(&z.id) {
                pal.hover
            } else {
                pal.card
            };
            let fg = if active { pal.accent_text } else { pal.text };
            draw_round_rect(
                mem_dc,
                z.rect,
                s(7, scale),
                bg,
                if active { None } else { Some(pal.border) },
            );
            draw_text(mem_dc, &format!("{pct}%"), z.rect, fg, DT_CENTER.0);
        }
    }

    // Section: Devices
    if let Some(all_z) = layout.zones.iter().find(|z| z.id == HitId::AllDevices) {
        SelectObject(mem_dc, font_sm);
        draw_text(
            mem_dc,
            str_tbl.menu_devices,
            rect(
                s(PAD_X, scale) + s(4, scale),
                all_z.rect.top - s(20, scale),
                rc.right - s(PAD_X, scale),
                all_z.rect.top - s(2, scale),
            ),
            pal.text_dim,
            DT_LEFT.0,
        );
    }
    SelectObject(mem_dc, font_sm);
    for z in &layout.zones {
        match &z.id {
            HitId::AllDevices => {
                if hovered.as_ref() == Some(&z.id) {
                    draw_round_rect(mem_dc, z.rect, s(7, scale), pal.hover, None);
                }
                let mark = if snap.all_devices { "✓" } else { "" };
                draw_text(
                    mem_dc,
                    mark,
                    rect(
                        z.rect.left + s(8, scale),
                        z.rect.top,
                        z.rect.left + s(24, scale),
                        z.rect.bottom,
                    ),
                    pal.accent,
                    DT_CENTER.0,
                );
                draw_text(
                    mem_dc,
                    str_tbl.menu_all_devices,
                    rect(
                        z.rect.left + s(28, scale),
                        z.rect.top,
                        z.rect.right - s(8, scale),
                        z.rect.bottom,
                    ),
                    pal.text,
                    DT_LEFT.0 | DT_END_ELLIPSIS.0,
                );
            }
            HitId::Device(name) => {
                let checked = snap
                    .devices
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, c)| *c)
                    .unwrap_or(false);
                if hovered.as_ref() == Some(&z.id) {
                    draw_round_rect(mem_dc, z.rect, s(7, scale), pal.hover, None);
                }
                let mark = if checked { "✓" } else { "" };
                draw_text(
                    mem_dc,
                    mark,
                    rect(
                        z.rect.left + s(8, scale),
                        z.rect.top,
                        z.rect.left + s(24, scale),
                        z.rect.bottom,
                    ),
                    pal.accent,
                    DT_CENTER.0,
                );
                draw_text(
                    mem_dc,
                    name,
                    rect(
                        z.rect.left + s(28, scale),
                        z.rect.top,
                        z.rect.right - s(8, scale),
                        z.rect.bottom,
                    ),
                    if checked { pal.text } else { pal.text_dim },
                    DT_LEFT.0 | DT_END_ELLIPSIS.0,
                );
            }
            _ => {}
        }
    }

    // Language pills
    for z in &layout.zones {
        if let HitId::Lang(lang) = z.id {
            let active = lang == snap.lang;
            let bg = if active {
                pal.accent
            } else if hovered.as_ref() == Some(&z.id) {
                pal.hover
            } else {
                pal.card
            };
            let fg = if active { pal.accent_text } else { pal.text };
            let short = match lang {
                i18n::Lang::En => "EN",
                i18n::Lang::ZhCn => "简中",
                i18n::Lang::ZhTw => "繁中",
            };
            draw_round_rect(
                mem_dc,
                z.rect,
                s(7, scale),
                bg,
                if active { None } else { Some(pal.border) },
            );
            draw_text(mem_dc, short, z.rect, fg, DT_CENTER.0);
        }
    }

    // Subtle divider above footer
    if let Some(cfg_z) = layout.zones.iter().find(|z| z.id == HitId::OpenConfig) {
        let div_y = cfg_z.rect.top - s(6, scale);
        let div_brush = CreateSolidBrush(COLORREF(pal.divider));
        FillRect(
            mem_dc,
            &rect(
                s(PAD_X, scale),
                div_y,
                rc.right - s(PAD_X, scale),
                div_y + 1,
            ),
            div_brush,
        );
        let _ = DeleteObject(div_brush);
    }

    // Footer buttons
    for z in &layout.zones {
        let (label, is_quit) = match z.id {
            HitId::OpenConfig => (
                match snap.lang {
                    i18n::Lang::En => "Settings",
                    i18n::Lang::ZhCn => "设置",
                    i18n::Lang::ZhTw => "設定",
                },
                false,
            ),
            HitId::About => (
                match snap.lang {
                    i18n::Lang::En => "About",
                    i18n::Lang::ZhCn => "关于",
                    i18n::Lang::ZhTw => "關於",
                },
                false,
            ),
            HitId::Quit => (
                match snap.lang {
                    i18n::Lang::En => "Quit",
                    i18n::Lang::ZhCn => "退出",
                    i18n::Lang::ZhTw => "結束",
                },
                true,
            ),
            _ => continue,
        };
        let is_hovered = hovered.as_ref() == Some(&z.id);
        if is_hovered {
            draw_round_rect(
                mem_dc,
                z.rect,
                s(7, scale),
                if is_quit { pal.danger_hover } else { pal.hover },
                None,
            );
        }
        draw_text(
            mem_dc,
            label,
            z.rect,
            if is_quit && is_hovered {
                pal.danger
            } else {
                pal.text_dim
            },
            DT_CENTER.0,
        );
    }

    let _ = BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);

    SelectObject(mem_dc, old_font);
    let _ = DeleteObject(font_sm);
    let _ = DeleteObject(font_md);
    let _ = DeleteObject(font_md_b);
    let _ = DeleteObject(font_lg_b);
    SelectObject(mem_dc, old_bmp);
    let _ = DeleteObject(bmp);
    let _ = DeleteDC(mem_dc);
    let _ = EndPaint(hwnd, &ps);
}

fn slider_value_at(track: &RECT, x: i32) -> f32 {
    let w = (track.right - track.left).max(1) as f32;
    ((x - track.left) as f32 / w).clamp(0.0, 1.0)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(0);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<PopupState>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state_ref = &*ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let paint_data = state_ref.try_borrow().ok().map(|st| {
                (
                    st.snapshot.clone(),
                    st.hovered.clone(),
                    st.dragging_slider,
                    st.dark,
                )
            });
            if let Some((snap, hovered, dragging, dark)) = paint_data {
                paint_popup(hwnd, &snap, &hovered, dragging, dark);
            } else {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_REFRESH_SIGNAL => {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == WA_INACTIVE {
                let was_dragging = if let Ok(mut st) = state_ref.try_borrow_mut() {
                    let d = st.dragging_slider;
                    st.dragging_slider = false;
                    st.hovered = None;
                    d
                } else {
                    false
                };
                if was_dragging {
                    let _ = ReleaseCapture();
                }
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE {
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let scale = dpi_scale(hwnd);
            let mut need_repaint = false;
            let mut vol_action: Option<f32> = None;

            {
                let mut st = state_ref.borrow_mut();
                let layout = build_layout(&st.snapshot, scale);
                if st.dragging_slider {
                    let v = slider_value_at(&layout.slider_track, x);
                    st.snapshot.volume_pct = (v * 100.0).round() as u32;
                    vol_action = Some(v);
                    need_repaint = true;
                } else {
                    let hit = layout
                        .zones
                        .iter()
                        .find(|z| pt_in_rect(&z.rect, x, y))
                        .map(|z| z.id.clone());
                    if hit != st.hovered {
                        st.hovered = hit;
                        need_repaint = true;
                    }
                }
            }

            if let Some(v) = vol_action {
                push_action(PopupAction::SetVolume(v));
            }
            if need_repaint {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let scale = dpi_scale(hwnd);
            let mut start_drag = false;
            let mut action: Option<PopupAction> = None;
            let mut close_after = false;

            {
                let mut st = state_ref.borrow_mut();
                let layout = build_layout(&st.snapshot, scale);
                if let Some(zone) = layout.zones.iter().find(|z| pt_in_rect(&z.rect, x, y)) {
                    match &zone.id {
                        HitId::Slider => {
                            let v = slider_value_at(&layout.slider_track, x);
                            st.dragging_slider = true;
                            st.snapshot.volume_pct = (v * 100.0).round() as u32;
                            start_drag = true;
                            action = Some(PopupAction::SetVolume(v));
                        }
                        HitId::MuteBtn => {
                            st.snapshot.muted = !st.snapshot.muted;
                            action = Some(PopupAction::ToggleMute);
                        }
                        HitId::Softvol => {
                            st.snapshot.softvol = !st.snapshot.softvol;
                            action = Some(PopupAction::ToggleSoftvol);
                        }
                        HitId::Night => {
                            st.snapshot.night = !st.snapshot.night;
                            action = Some(PopupAction::ToggleNight);
                        }
                        HitId::Autostart => {
                            st.snapshot.autostart = !st.snapshot.autostart;
                            action = Some(PopupAction::ToggleAutostart);
                        }
                        HitId::Cap(pct) => {
                            st.snapshot.cap_percent = *pct;
                            action = Some(PopupAction::SetCap(*pct));
                        }
                        HitId::AllDevices => {
                            st.snapshot.all_devices = true;
                            for (_, c) in &mut st.snapshot.devices {
                                *c = true;
                            }
                            action = Some(PopupAction::SelectAllDevices);
                        }
                        HitId::Device(name) => {
                            action = Some(PopupAction::ToggleDevice(name.clone()));
                        }
                        HitId::Lang(lang) => {
                            st.snapshot.lang = *lang;
                            action = Some(PopupAction::SetLanguage(*lang));
                        }
                        HitId::OpenConfig => {
                            action = Some(PopupAction::OpenConfig);
                            close_after = true;
                        }
                        HitId::About => {
                            action = Some(PopupAction::ShowAbout);
                            close_after = true;
                        }
                        HitId::Quit => {
                            action = Some(PopupAction::Quit);
                            close_after = true;
                        }
                    }
                }
            }

            if start_drag {
                let _ = SetCapture(hwnd);
            }
            if let Some(a) = action {
                push_action(a);
            }
            if close_after {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let was_dragging = if let Ok(mut st) = state_ref.try_borrow_mut() {
                let d = st.dragging_slider;
                st.dragging_slider = false;
                d
            } else {
                false
            };
            if was_dragging {
                let _ = ReleaseCapture();
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let step = if delta > 0 { 0.02 } else { -0.02 };
            push_action(PopupAction::AdjustVolume(step));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
