//! Native Windows Fluent-style in-app Settings window.
//!
//! Styled consistently with `popup.rs`: auto dark/light theme, DWM rounded
//! corners, double-buffered GDI, DPI-aware Microsoft YaHei UI typography, and
//! zero external dependencies. Every change applies immediately and persists
//! to `config.toml`.

use std::{
    cell::RefCell,
    collections::VecDeque,
    mem::size_of,
    sync::{Mutex, OnceLock},
};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
            },
            Gdi::{
                BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
                CreatePen, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint,
                FillRect, InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor,
                CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
                DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER,
                FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HFONT, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
                PS_SOLID, SRCCOPY, TRANSPARENT,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics,
            GetWindowLongPtrW, IsWindowVisible, PostMessageW, RegisterClassW, SetForegroundWindow,
            SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW, GWLP_USERDATA,
            HWND_TOP, SM_CXSCREEN, SM_CYSCREEN, SWP_SHOWWINDOW, SW_HIDE, WM_CLOSE, WM_CREATE,
            WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WNDCLASSW,
            WS_CAPTION, WS_CLIPCHILDREN, WS_OVERLAPPED, WS_SYSMENU,
        },
    },
};

use crate::i18n;

const CLASS_NAME: PCWSTR = w!("WinSoftVolSettingsWnd");
const VK_ESCAPE: usize = 0x1B;
const WM_REFRESH_SIGNAL: u32 = 0x8002;

const BASE_W: i32 = 430;
const PAD: i32 = 16;

const STARTUP_PRESETS: [Option<u32>; 5] = [None, Some(100), Some(80), Some(50), Some(20)];
const NIGHT_WINDOWS: [(&str, &str, &str); 4] = [
    ("22:00", "07:00", "22:00–07:00"),
    ("23:00", "08:00", "23:00–08:00"),
    ("00:00", "07:00", "00:00–07:00"),
    ("", "", "不限"),
];

#[derive(Debug, Clone)]
pub enum SettingsAction {
    ToggleAutostart,
    ToggleSoftvol,
    SetScrollStep(u32),
    SetStartupVolume(Option<u32>),
    SetLanguage(i18n::Lang),
    SetCap(u32),
    ToggleNight,
    SetNightCap(u32),
    SetNightWindow(Option<String>, Option<String>),
    SelectAllDevices,
    ToggleDevice(String),
    OpenConfigFile,
}

#[derive(Debug, Clone)]
pub struct SettingsSnapshot {
    pub autostart: bool,
    pub softvol: bool,
    pub scroll_step: u32,
    pub startup_volume: Option<u32>,
    pub lang: i18n::Lang,
    pub cap_percent: u32,
    pub night_enabled: bool,
    pub night_cap: u32,
    pub night_start: Option<String>,
    pub night_end: Option<String>,
    pub all_devices: bool,
    pub devices: Vec<(String, bool)>,
}

#[derive(Clone, Copy)]
struct Palette {
    dark: bool,
    bg: u32,
    card: u32,
    hover: u32,
    border: u32,
    text: u32,
    text_dim: u32,
    accent: u32,
    accent_text: u32,
    toggle_off: u32,
    thumb: u32,
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

impl Palette {
    fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                bg: rgb(28, 28, 28),
                card: rgb(40, 40, 40),
                hover: rgb(56, 56, 56),
                border: rgb(62, 62, 62),
                text: rgb(245, 245, 245),
                text_dim: rgb(168, 168, 168),
                accent: rgb(96, 205, 255),
                accent_text: rgb(16, 24, 32),
                toggle_off: rgb(88, 88, 88),
                thumb: rgb(255, 255, 255),
            }
        } else {
            Self {
                dark: false,
                bg: rgb(243, 243, 243),
                card: rgb(255, 255, 255),
                hover: rgb(232, 232, 232),
                border: rgb(216, 216, 216),
                text: rgb(26, 26, 26),
                text_dim: rgb(96, 96, 96),
                accent: rgb(0, 95, 184),
                accent_text: rgb(255, 255, 255),
                toggle_off: rgb(180, 180, 180),
                thumb: rgb(255, 255, 255),
            }
        }
    }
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
        (dpi as f32 / 96.0).clamp(0.75, 4.0)
    }
}

fn sc(v: i32, scale: f32) -> i32 {
    (v as f32 * scale).round() as i32
}

fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
    RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

fn pt_in(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HitId {
    Autostart,
    Softvol,
    ScrollMinus,
    ScrollPlus,
    StartupVol(Option<u32>),
    Lang(i18n::Lang),
    CapMinus,
    CapPlus,
    Night,
    NightCapMinus,
    NightCapPlus,
    NightWindow(usize),
    AllDevices,
    Device(String),
    OpenConfig,
    Close,
}

struct Zone {
    rect: RECT,
    id: HitId,
}

struct Layout {
    client_w: i32,
    client_h: i32,
    cards: [RECT; 3],
    zones: Vec<Zone>,
}

fn build_layout(snap: &SettingsSnapshot, scale: f32) -> Layout {
    let w = sc(BASE_W, scale);
    let pad = sc(PAD, scale);
    let inner_w = w - pad * 2;
    let card_pad = sc(12, scale);
    let row_h = sc(32, scale);
    let mut y = pad;
    let mut zones = Vec::new();

    // Card 1: General
    let c1_top = y;
    y += sc(26, scale); // section title inside card
    for id in [HitId::Autostart, HitId::Softvol] {
        zones.push(Zone {
            rect: rect(pad + sc(4, scale), y, pad + inner_w - sc(4, scale), y + row_h),
            id,
        });
        y += row_h + sc(2, scale);
    }
    // Scroll step row with - / +
    let step_y = y;
    let btn_w = sc(28, scale);
    let btn_h = sc(24, scale);
    let right_x = pad + inner_w - card_pad;
    zones.push(Zone {
        rect: rect(right_x - btn_w, step_y + sc(4, scale), right_x, step_y + sc(4, scale) + btn_h),
        id: HitId::ScrollPlus,
    });
    zones.push(Zone {
        rect: rect(
            right_x - btn_w - sc(50, scale) - btn_w,
            step_y + sc(4, scale),
            right_x - btn_w - sc(50, scale),
            step_y + sc(4, scale) + btn_h,
        ),
        id: HitId::ScrollMinus,
    });
    y += row_h + sc(6, scale);

    // Startup volume pills
    y += sc(18, scale);
    let p_h = sc(26, scale);
    let gap = sc(6, scale);
    let count = STARTUP_PRESETS.len() as i32;
    let p_w = (inner_w - card_pad * 2 - gap * (count - 1)) / count;
    for (i, &val) in STARTUP_PRESETS.iter().enumerate() {
        let l = pad + card_pad + i as i32 * (p_w + gap);
        let r = if i + 1 == STARTUP_PRESETS.len() {
            right_x
        } else {
            l + p_w
        };
        zones.push(Zone {
            rect: rect(l, y, r, y + p_h),
            id: HitId::StartupVol(val),
        });
    }
    y += p_h + sc(10, scale);

    // Language pills
    y += sc(18, scale);
    let l_w = (inner_w - card_pad * 2 - gap * 2) / 3;
    for (i, &lang) in i18n::Lang::ALL.iter().enumerate() {
        let l = pad + card_pad + i as i32 * (l_w + gap);
        let r = if i == 2 { right_x } else { l + l_w };
        zones.push(Zone {
            rect: rect(l, y, r, y + p_h),
            id: HitId::Lang(lang),
        });
    }
    y += p_h + sc(12, scale);
    let card1 = rect(pad, c1_top, pad + inner_w, y);

    y += sc(10, scale);

    // Card 2: Volume cap & Night mode
    let c2_top = y;
    y += sc(26, scale);
    // Max volume row
    let cap_y = y;
    zones.push(Zone {
        rect: rect(right_x - btn_w, cap_y + sc(4, scale), right_x, cap_y + sc(4, scale) + btn_h),
        id: HitId::CapPlus,
    });
    zones.push(Zone {
        rect: rect(
            right_x - btn_w - sc(50, scale) - btn_w,
            cap_y + sc(4, scale),
            right_x - btn_w - sc(50, scale),
            cap_y + sc(4, scale) + btn_h,
        ),
        id: HitId::CapMinus,
    });
    y += row_h + sc(2, scale);
    // Night mode toggle + one-line description
    zones.push(Zone {
        rect: rect(pad + sc(4, scale), y, pad + inner_w - sc(4, scale), y + row_h),
        id: HitId::Night,
    });
    y += row_h + sc(18, scale);
    // Night cap row
    let ncap_y = y;
    zones.push(Zone {
        rect: rect(right_x - btn_w, ncap_y + sc(4, scale), right_x, ncap_y + sc(4, scale) + btn_h),
        id: HitId::NightCapPlus,
    });
    zones.push(Zone {
        rect: rect(
            right_x - btn_w - sc(50, scale) - btn_w,
            ncap_y + sc(4, scale),
            right_x - btn_w - sc(50, scale),
            ncap_y + sc(4, scale) + btn_h,
        ),
        id: HitId::NightCapMinus,
    });
    y += row_h + sc(6, scale);
    // Night window pills
    y += sc(18, scale);
    let nw_count = NIGHT_WINDOWS.len() as i32;
    let nw_w = (inner_w - card_pad * 2 - gap * (nw_count - 1)) / nw_count;
    for i in 0..NIGHT_WINDOWS.len() {
        let l = pad + card_pad + i as i32 * (nw_w + gap);
        let r = if i + 1 == NIGHT_WINDOWS.len() {
            right_x
        } else {
            l + nw_w
        };
        zones.push(Zone {
            rect: rect(l, y, r, y + p_h),
            id: HitId::NightWindow(i),
        });
    }
    y += p_h + sc(12, scale);
    let card2 = rect(pad, c2_top, pad + inner_w, y);

    y += sc(10, scale);

    // Card 3: Devices
    let c3_top = y;
    y += sc(26, scale);
    let dev_h = sc(28, scale);
    zones.push(Zone {
        rect: rect(pad + sc(4, scale), y, pad + inner_w - sc(4, scale), y + dev_h),
        id: HitId::AllDevices,
    });
    y += dev_h + sc(2, scale);
    for (name, _) in &snap.devices {
        zones.push(Zone {
            rect: rect(pad + sc(4, scale), y, pad + inner_w - sc(4, scale), y + dev_h),
            id: HitId::Device(name.clone()),
        });
        y += dev_h + sc(2, scale);
    }
    y += sc(8, scale);
    let card3 = rect(pad, c3_top, pad + inner_w, y);

    y += sc(12, scale);

    // Footer buttons
    let foot_h = sc(30, scale);
    zones.push(Zone {
        rect: rect(pad, y, pad + sc(116, scale), y + foot_h),
        id: HitId::OpenConfig,
    });
    zones.push(Zone {
        rect: rect(pad + inner_w - sc(88, scale), y, pad + inner_w, y + foot_h),
        id: HitId::Close,
    });
    y += foot_h + pad;

    Layout {
        client_w: w,
        client_h: y,
        cards: [card1, card2, card3],
        zones,
    }
}

struct WindowState {
    snap: SettingsSnapshot,
    hovered: Option<HitId>,
    dark: bool,
}

static ACTION_QUEUE: OnceLock<Mutex<VecDeque<SettingsAction>>> = OnceLock::new();

fn queue() -> &'static Mutex<VecDeque<SettingsAction>> {
    ACTION_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn push(action: SettingsAction) {
    if let Ok(mut q) = queue().lock() {
        q.push_back(action);
    }
}

pub fn drain_actions() -> Vec<SettingsAction> {
    if let Ok(mut q) = queue().lock() {
        q.drain(..).collect()
    } else {
        Vec::new()
    }
}

pub struct SettingsWindow {
    hwnd: HWND,
    state: Box<RefCell<WindowState>>,
}

impl SettingsWindow {
    pub fn new(initial: SettingsSnapshot) -> anyhow::Result<Self> {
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
        let state = Box::new(RefCell::new(WindowState {
            snap: initial,
            hovered: None,
            dark,
        }));
        let ptr: *mut RefCell<WindowState> = &*state as *const _ as *mut _;

        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                CLASS_NAME,
                w!("软音桥 · 设置"),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
                0,
                0,
                BASE_W + 16,
                560,
                None,
                None,
                hinstance,
                Some(ptr as *const _),
            )
        };
        if hwnd.0 == 0 {
            anyhow::bail!("failed to create settings window");
        }
        apply_dwm_style(hwnd, dark);

        Ok(Self { hwnd, state })
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    pub fn show(&self, snap: SettingsSnapshot) {
        let dark = system_prefers_dark();
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.snap = snap;
            st.dark = dark;
            st.hovered = None;
        }
        apply_dwm_style(self.hwnd, dark);
        let scale = dpi_scale(self.hwnd);
        let layout = build_layout(&self.state.borrow().snap, scale);
        let win_w = layout.client_w + sc(16, scale);
        let win_h = layout.client_h + sc(39, scale);
        let scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let scr_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let x = ((scr_w - win_w) / 2).max(20);
        let y = ((scr_h - win_h) / 2).max(20);
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOP, x, y, win_w, win_h, SWP_SHOWWINDOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = PostMessageW(self.hwnd, WM_REFRESH_SIGNAL, WPARAM(0), LPARAM(0));
        }
    }

    pub fn update(&self, snap: SettingsSnapshot) {
        let dark = system_prefers_dark();
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.snap = snap;
            st.dark = dark;
        }
        if self.is_visible() {
            apply_dwm_style(self.hwnd, dark);
            unsafe {
                let _ = PostMessageW(self.hwnd, WM_REFRESH_SIGNAL, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for SettingsWindow {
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
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(hdc, old_b);
    SelectObject(hdc, old_p);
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
    cy: i32,
    on: bool,
    pal: Palette,
    scale: f32,
) {
    let tw = sc(36, scale);
    let th = sc(18, scale);
    let r = rect(right - tw, cy - th / 2, right, cy + th / 2);
    draw_round_rect(hdc, r, th, if on { pal.accent } else { pal.toggle_off }, None);
    let knob = sc(12, scale);
    let p = (th - knob) / 2;
    let kl = if on { r.right - p - knob } else { r.left + p };
    let kr = rect(kl, r.top + p, kl + knob, r.top + p + knob);
    let kc = if on && pal.dark {
        pal.accent_text
    } else {
        pal.thumb
    };
    draw_round_rect(hdc, kr, knob, kc, None);
}

unsafe fn draw_stepper(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    minus_r: RECT,
    plus_r: RECT,
    value_text: &str,
    hovered: &Option<HitId>,
    minus_id: HitId,
    plus_id: HitId,
    pal: Palette,
    scale: f32,
) {
    let mb = if hovered.as_ref() == Some(&minus_id) {
        pal.hover
    } else {
        pal.bg
    };
    let pb = if hovered.as_ref() == Some(&plus_id) {
        pal.hover
    } else {
        pal.bg
    };
    draw_round_rect(hdc, minus_r, sc(6, scale), mb, Some(pal.border));
    draw_round_rect(hdc, plus_r, sc(6, scale), pb, Some(pal.border));
    draw_text(hdc, "−", minus_r, pal.text, DT_CENTER.0);
    draw_text(hdc, "+", plus_r, pal.text, DT_CENTER.0);
    draw_text(
        hdc,
        value_text,
        rect(minus_r.right, minus_r.top, plus_r.left, minus_r.bottom),
        pal.text,
        DT_CENTER.0,
    );
}

unsafe fn paint(hwnd: HWND, snap: &SettingsSnapshot, hovered: &Option<HitId>, dark: bool) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);

    let mem = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem, bmp);

    let scale = dpi_scale(hwnd);
    let pal = Palette::for_theme(dark);
    let layout = build_layout(snap, scale);
    let s_tbl = i18n::strings();
    let en = snap.lang == i18n::Lang::En;

    let bg_brush = CreateSolidBrush(COLORREF(pal.bg));
    FillRect(mem, &rc, bg_brush);
    let _ = DeleteObject(bg_brush);
    SetBkMode(mem, TRANSPARENT);

    let font_sm = make_font(sc(12, scale), false);
    let font_md = make_font(sc(13, scale), false);
    let font_title = make_font(sc(12, scale), true);
    let old_font = SelectObject(mem, font_md);

    // Draw cards
    for c in layout.cards {
        draw_round_rect(mem, c, sc(10, scale), pal.card, Some(pal.border));
    }

    // Section titles
    SelectObject(mem, font_title);
    let titles = if en {
        ["General", "Volume & Quiet Hours", "Output Devices"]
    } else {
        ["常规", "音量与夜间限音", "输出设备"]
    };
    for (i, c) in layout.cards.iter().enumerate() {
        draw_text(
            mem,
            titles[i],
            rect(c.left + sc(12, scale), c.top + sc(6, scale), c.right - sc(12, scale), c.top + sc(26, scale)),
            pal.text_dim,
            DT_LEFT.0,
        );
    }

    let zone = |id: &HitId| layout.zones.iter().find(|z| &z.id == id);

    // Toggles
    SelectObject(mem, font_md);
    for (id, label, on) in [
        (HitId::Autostart, s_tbl.menu_autostart, snap.autostart),
        (HitId::Softvol, s_tbl.menu_softvol, snap.softvol),
        (HitId::Night, s_tbl.menu_night, snap.night_enabled),
    ] {
        if let Some(z) = zone(&id) {
            if hovered.as_ref() == Some(&id) {
                draw_round_rect(mem, z.rect, sc(6, scale), pal.hover, None);
            }
            draw_text(
                mem,
                label,
                rect(z.rect.left + sc(8, scale), z.rect.top, z.rect.right - sc(50, scale), z.rect.bottom),
                pal.text,
                DT_LEFT.0 | DT_END_ELLIPSIS.0,
            );
            draw_toggle(mem, z.rect.right - sc(8, scale), (z.rect.top + z.rect.bottom) / 2, on, pal, scale);
            if id == HitId::Night {
                SelectObject(mem, font_sm);
                let desc = match snap.lang {
                    i18n::Lang::En => "Auto-lowers the volume cap during the schedule below",
                    i18n::Lang::ZhCn => "在下方时段内自动降低音量上限，避免深夜爆音",
                    i18n::Lang::ZhTw => "在下方時段內自動降低音量上限，避免深夜爆音",
                };
                draw_text(
                    mem,
                    desc,
                    rect(
                        z.rect.left + sc(8, scale),
                        z.rect.bottom - sc(1, scale),
                        z.rect.right - sc(8, scale),
                        z.rect.bottom + sc(16, scale),
                    ),
                    pal.text_dim,
                    DT_LEFT.0 | DT_END_ELLIPSIS.0,
                );
                SelectObject(mem, font_md);
            }
        }
    }

    // Steppers
    let step_rows = [
        (
            HitId::ScrollMinus,
            HitId::ScrollPlus,
            if en { "Scroll step" } else { "滚轮步进" },
            format!("{}%", snap.scroll_step),
        ),
        (
            HitId::CapMinus,
            HitId::CapPlus,
            s_tbl.menu_volcap,
            format!("{}%", snap.cap_percent),
        ),
        (
            HitId::NightCapMinus,
            HitId::NightCapPlus,
            if en { "Night cap" } else { "夜间音量上限" },
            format!("{}%", snap.night_cap),
        ),
    ];
    for (m_id, p_id, label, val) in step_rows {
        if let (Some(mz), Some(pz)) = (zone(&m_id), zone(&p_id)) {
            draw_text(
                mem,
                label,
                rect(layout.cards[0].left + sc(12, scale), mz.rect.top - sc(4, scale), mz.rect.left - sc(8, scale), mz.rect.bottom + sc(4, scale)),
                pal.text,
                DT_LEFT.0,
            );
            draw_stepper(mem, mz.rect, pz.rect, &val, hovered, m_id, p_id, pal, scale);
        }
    }

    // Sub-labels
    SelectObject(mem, font_sm);
    if let Some(z) = zone(&HitId::StartupVol(None)) {
        draw_text(
            mem,
            s_tbl.menu_startup_vol,
            rect(z.rect.left, z.rect.top - sc(18, scale), layout.cards[0].right - sc(12, scale), z.rect.top - sc(2, scale)),
            pal.text_dim,
            DT_LEFT.0,
        );
    }
    if let Some(z) = zone(&HitId::Lang(i18n::Lang::En)) {
        draw_text(
            mem,
            s_tbl.menu_language,
            rect(z.rect.left, z.rect.top - sc(18, scale), layout.cards[0].right - sc(12, scale), z.rect.top - sc(2, scale)),
            pal.text_dim,
            DT_LEFT.0,
        );
    }
    if let Some(z) = zone(&HitId::NightWindow(0)) {
        draw_text(
            mem,
            if en {
                "Quiet schedule (appearance follows system)"
            } else {
                "限音时段（深浅色外观跟随系统）"
            },
            rect(z.rect.left, z.rect.top - sc(18, scale), layout.cards[1].right - sc(12, scale), z.rect.top - sc(2, scale)),
            pal.text_dim,
            DT_LEFT.0,
        );
    }

    // Startup volume pills
    for &val in &STARTUP_PRESETS {
        if let Some(z) = zone(&HitId::StartupVol(val)) {
            let active = snap.startup_volume == val;
            let bg = if active {
                pal.accent
            } else if hovered.as_ref() == Some(&z.id) {
                pal.hover
            } else {
                pal.bg
            };
            let fg = if active { pal.accent_text } else { pal.text };
            let label = match val {
                None => s_tbl.menu_off.to_string(),
                Some(p) => format!("{p}%"),
            };
            draw_round_rect(mem, z.rect, sc(6, scale), bg, if active { None } else { Some(pal.border) });
            draw_text(mem, &label, z.rect, fg, DT_CENTER.0);
        }
    }

    // Language pills
    for &lang in &i18n::Lang::ALL {
        if let Some(z) = zone(&HitId::Lang(lang)) {
            let active = snap.lang == lang;
            let bg = if active {
                pal.accent
            } else if hovered.as_ref() == Some(&z.id) {
                pal.hover
            } else {
                pal.bg
            };
            let fg = if active { pal.accent_text } else { pal.text };
            draw_round_rect(mem, z.rect, sc(6, scale), bg, if active { None } else { Some(pal.border) });
            draw_text(mem, lang.native_name(), z.rect, fg, DT_CENTER.0);
        }
    }

    // Night window pills
    for (i, &(ns, ne, lbl)) in NIGHT_WINDOWS.iter().enumerate() {
        if let Some(z) = zone(&HitId::NightWindow(i)) {
            let active = if ns.is_empty() {
                snap.night_start.is_none() || snap.night_end.is_none()
            } else {
                snap.night_start.as_deref() == Some(ns) && snap.night_end.as_deref() == Some(ne)
            };
            let bg = if active {
                pal.accent
            } else if hovered.as_ref() == Some(&z.id) {
                pal.hover
            } else {
                pal.bg
            };
            let fg = if active { pal.accent_text } else { pal.text };
            let display = if ns.is_empty() && en { "None" } else { lbl };
            draw_round_rect(mem, z.rect, sc(6, scale), bg, if active { None } else { Some(pal.border) });
            draw_text(mem, display, z.rect, fg, DT_CENTER.0);
        }
    }

    // Devices rows
    for z in &layout.zones {
        match &z.id {
            HitId::AllDevices => {
                if hovered.as_ref() == Some(&z.id) {
                    draw_round_rect(mem, z.rect, sc(6, scale), pal.hover, None);
                }
                let mark = if snap.all_devices { "✓" } else { "" };
                draw_text(mem, mark, rect(z.rect.left + sc(6, scale), z.rect.top, z.rect.left + sc(24, scale), z.rect.bottom), pal.accent, DT_CENTER.0);
                draw_text(mem, s_tbl.menu_all_devices, rect(z.rect.left + sc(26, scale), z.rect.top, z.rect.right - sc(8, scale), z.rect.bottom), pal.text, DT_LEFT.0 | DT_END_ELLIPSIS.0);
            }
            HitId::Device(name) => {
                let checked = snap.devices.iter().find(|(n, _)| n == name).map(|(_, c)| *c).unwrap_or(false);
                if hovered.as_ref() == Some(&z.id) {
                    draw_round_rect(mem, z.rect, sc(6, scale), pal.hover, None);
                }
                let mark = if checked { "✓" } else { "" };
                draw_text(mem, mark, rect(z.rect.left + sc(6, scale), z.rect.top, z.rect.left + sc(24, scale), z.rect.bottom), pal.accent, DT_CENTER.0);
                draw_text(mem, name, rect(z.rect.left + sc(26, scale), z.rect.top, z.rect.right - sc(8, scale), z.rect.bottom), if checked { pal.text } else { pal.text_dim }, DT_LEFT.0 | DT_END_ELLIPSIS.0);
            }
            _ => {}
        }
    }

    // Footer buttons
    if let Some(z) = zone(&HitId::OpenConfig) {
        let bg = if hovered.as_ref() == Some(&z.id) { pal.hover } else { pal.card };
        draw_round_rect(mem, z.rect, sc(6, scale), bg, Some(pal.border));
        draw_text(mem, s_tbl.menu_open_config, z.rect, pal.text_dim, DT_CENTER.0);
    }
    if let Some(z) = zone(&HitId::Close) {
        let bg = if hovered.as_ref() == Some(&z.id) { pal.hover } else { pal.accent };
        let fg = if hovered.as_ref() == Some(&z.id) { pal.text } else { pal.accent_text };
        draw_round_rect(mem, z.rect, sc(6, scale), bg, None);
        draw_text(mem, if en { "Done" } else { "完成" }, z.rect, fg, DT_CENTER.0);
    }

    let _ = BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old_font);
    let _ = DeleteObject(font_sm);
    let _ = DeleteObject(font_md);
    let _ = DeleteObject(font_title);
    SelectObject(mem, old_bmp);
    let _ = DeleteObject(bmp);
    let _ = DeleteDC(mem);
    let _ = EndPaint(hwnd, &ps);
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
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<WindowState>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state_ref = &*ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_CLOSE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE {
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_REFRESH_SIGNAL => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_PAINT => {
            let data = state_ref
                .try_borrow()
                .ok()
                .map(|st| (st.snap.clone(), st.hovered.clone(), st.dark));
            if let Some((snap, hovered, dark)) = data {
                paint(hwnd, &snap, &hovered, dark);
            } else {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let scale = dpi_scale(hwnd);
            let mut changed = false;
            if let Ok(mut st) = state_ref.try_borrow_mut() {
                let layout = build_layout(&st.snap, scale);
                let hit = layout.zones.iter().find(|z| pt_in(&z.rect, x, y)).map(|z| z.id.clone());
                if hit != st.hovered {
                    st.hovered = hit;
                    changed = true;
                }
            }
            if changed {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let scale = dpi_scale(hwnd);
            let mut action = None;
            let mut hide = false;
            if let Ok(mut st) = state_ref.try_borrow_mut() {
                let layout = build_layout(&st.snap, scale);
                if let Some(z) = layout.zones.iter().find(|z| pt_in(&z.rect, x, y)) {
                    match &z.id {
                        HitId::Autostart => {
                            st.snap.autostart = !st.snap.autostart;
                            action = Some(SettingsAction::ToggleAutostart);
                        }
                        HitId::Softvol => {
                            st.snap.softvol = !st.snap.softvol;
                            action = Some(SettingsAction::ToggleSoftvol);
                        }
                        HitId::ScrollMinus => {
                            st.snap.scroll_step = st.snap.scroll_step.saturating_sub(1).max(1);
                            action = Some(SettingsAction::SetScrollStep(st.snap.scroll_step));
                        }
                        HitId::ScrollPlus => {
                            st.snap.scroll_step = (st.snap.scroll_step + 1).min(20);
                            action = Some(SettingsAction::SetScrollStep(st.snap.scroll_step));
                        }
                        HitId::StartupVol(v) => {
                            st.snap.startup_volume = *v;
                            action = Some(SettingsAction::SetStartupVolume(*v));
                        }
                        HitId::Lang(lang) => {
                            st.snap.lang = *lang;
                            action = Some(SettingsAction::SetLanguage(*lang));
                        }
                        HitId::CapMinus => {
                            st.snap.cap_percent = st.snap.cap_percent.saturating_sub(5).max(10);
                            action = Some(SettingsAction::SetCap(st.snap.cap_percent));
                        }
                        HitId::CapPlus => {
                            st.snap.cap_percent = (st.snap.cap_percent + 5).min(100);
                            action = Some(SettingsAction::SetCap(st.snap.cap_percent));
                        }
                        HitId::Night => {
                            st.snap.night_enabled = !st.snap.night_enabled;
                            action = Some(SettingsAction::ToggleNight);
                        }
                        HitId::NightCapMinus => {
                            st.snap.night_cap = st.snap.night_cap.saturating_sub(5).max(10);
                            action = Some(SettingsAction::SetNightCap(st.snap.night_cap));
                        }
                        HitId::NightCapPlus => {
                            st.snap.night_cap = (st.snap.night_cap + 5).min(100);
                            action = Some(SettingsAction::SetNightCap(st.snap.night_cap));
                        }
                        HitId::NightWindow(i) => {
                            let (ns, ne, _) = NIGHT_WINDOWS[*i];
                            let s = if ns.is_empty() { None } else { Some(ns.to_string()) };
                            let e = if ne.is_empty() { None } else { Some(ne.to_string()) };
                            st.snap.night_start = s.clone();
                            st.snap.night_end = e.clone();
                            action = Some(SettingsAction::SetNightWindow(s, e));
                        }
                        HitId::AllDevices => {
                            st.snap.all_devices = true;
                            for (_, c) in &mut st.snap.devices {
                                *c = true;
                            }
                            action = Some(SettingsAction::SelectAllDevices);
                        }
                        HitId::Device(name) => {
                            action = Some(SettingsAction::ToggleDevice(name.clone()));
                        }
                        HitId::OpenConfig => {
                            action = Some(SettingsAction::OpenConfigFile);
                        }
                        HitId::Close => {
                            hide = true;
                        }
                    }
                }
            }
            if let Some(a) = action {
                push(a);
            }
            if hide {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
