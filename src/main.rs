#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod about;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod autostart;
mod config;
mod i18n;
#[cfg(windows)]
mod notification;
#[cfg(windows)]
mod popup;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod single_instance;
mod tray;
#[cfg(windows)]
mod updater;

#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

#[cfg(windows)]
static CURSOR_OVER_TRAY: AtomicBool = AtomicBool::new(false);

// Center of our tray icon; stored on Enter, used by the hook for tight hit-testing.
#[cfg(windows)]
static TRAY_CX: AtomicI32 = AtomicI32::new(0);
#[cfg(windows)]
static TRAY_CY: AtomicI32 = AtomicI32::new(0);
#[cfg(windows)]
const TRAY_HIT_RADIUS: i32 = 40;

// Accumulates scroll notches from the mouse hook; drained each message loop iteration.
#[cfg(windows)]
static PENDING_SCROLL: AtomicI32 = AtomicI32::new(0);

#[cfg(windows)]
unsafe extern "system" fn mouse_hook_proc(
    code: i32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, HHOOK, MSLLHOOKSTRUCT, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    };
    if code >= 0 {
        let data = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        let x = data.pt.x;
        let y = data.pt.y;
        let msg = wparam.0 as u32;
        if msg == WM_MOUSEMOVE && CURSOR_OVER_TRAY.load(Ordering::Relaxed) {
            let cx = TRAY_CX.load(Ordering::Relaxed);
            let cy = TRAY_CY.load(Ordering::Relaxed);
            if (x - cx).abs() > TRAY_HIT_RADIUS || (y - cy).abs() > TRAY_HIT_RADIUS {
                CURSOR_OVER_TRAY.store(false, Ordering::Relaxed);
            }
        } else if msg == WM_MOUSEWHEEL && CURSOR_OVER_TRAY.load(Ordering::Relaxed) {
            let cx = TRAY_CX.load(Ordering::Relaxed);
            let cy = TRAY_CY.load(Ordering::Relaxed);
            if (x - cx).abs() <= TRAY_HIT_RADIUS && (y - cy).abs() <= TRAY_HIT_RADIUS {
                let delta = (data.mouseData >> 16) as i16;
                if delta > 0 {
                    PENDING_SCROLL.fetch_add(1, Ordering::Relaxed);
                } else {
                    PENDING_SCROLL.fetch_sub(1, Ordering::Relaxed);
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)?;
    }
    let result = run();
    unsafe { CoUninitialize() };
    result
}

#[cfg(windows)]
fn active_device_config(cfg: &config::Config) -> &config::DeviceConfig {
    cfg.general
        .pin_device
        .as_deref()
        .and_then(|id| cfg.device.get(id))
        .unwrap_or(&cfg.default)
}

/// Mutable counterpart of [`active_device_config`]. Tray toggles must be saved
/// into the same section the running configuration is read from; writing them
/// to `[default]` while a pinned device carries its own entry would look like
/// it worked, then silently revert on the next start.
///
/// A missing entry for the pinned device is created, seeded from `[default]`
/// so its other fields keep the values that are currently in effect.
#[cfg(windows)]
fn active_device_config_mut(cfg: &mut config::Config) -> &mut config::DeviceConfig {
    let seed = cfg.default.clone();
    match cfg.general.pin_device.clone() {
        Some(pin) => cfg.device.entry(pin).or_insert(seed),
        None => &mut cfg.default,
    }
}

/// Open `config.toml` in the user's default editor.
///
/// When the file does not exist yet it is written from the effective defaults
/// first, so the menu entry always leads somewhere and the user starts from a
/// file that already lists every available key.
#[cfg(windows)]
fn open_config_file() {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let path = config::Config::path();
    if !path.exists() {
        if let Err(e) = config::Config::default().save() {
            eprintln!("failed to create {}: {e}", path.display());
            return;
        }
    }

    let file = HSTRING::from(path.to_string_lossy().as_ref());
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &file,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW signals failure with a return value <= 32.
    if result.0 <= 32 {
        eprintln!("failed to open {}", path.display());
    }
}

#[cfg(windows)]
fn local_time_minutes() -> u32 {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st = unsafe { GetLocalTime() };
    st.wHour as u32 * 60 + st.wMinute as u32
}

#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    use std::sync::{atomic::AtomicU32, Arc, Mutex, RwLock};
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, KillTimer, SetTimer, SetWindowsHookExW,
            TranslateMessage, UnhookWindowsHookEx, MSG, WH_MOUSE_LL,
        },
    };

    /// Output devices with their allow-list check state, for the tray menu.
    fn device_menu_state(cfg: &config::Config) -> tray::DeviceMenuState {
        tray::DeviceMenuState {
            items: audio::list_output_device_names()
                .into_iter()
                .map(|name| {
                    let checked = cfg.device_allowed(&name);
                    (name, checked)
                })
                .collect(),
            all_allowed: cfg.general.devices.is_none(),
        }
    }

    /// Create the audio bridge when the target device is allowed by the
    /// config. Returns `(bridge, target_missing)`.
    fn create_bridge(
        cfg: &config::Config,
        softvol: Arc<AtomicBool>,
        cap: Arc<AtomicU32>,
    ) -> (Option<audio::AudioBridge>, bool) {
        let pin = cfg.general.pin_device.as_deref();
        match audio::target_device_name(pin) {
            Some(target) => {
                let bridge = if cfg.device_allowed(&target) {
                    audio::AudioBridge::new(softvol, cap, pin).ok()
                } else {
                    None
                };
                (bridge, false)
            }
            None => (None, true),
        }
    }

    /// Toggle a device in the allow list. `None` means "all devices allowed";
    /// toggling expands it to an explicit list first.
    fn toggle_device(cfg: &mut config::Config, name: &str) {
        let all = audio::list_output_device_names();
        let mut list = match cfg.general.devices.take() {
            None => all.clone(),
            Some(list) => list,
        };
        if list.iter().any(|d| d == name) {
            list.retain(|d| d != name);
        } else {
            list.push(name.to_string());
        }
        // Collapse back to `None` when every device is allowed again.
        cfg.general.devices = if list.len() == all.len() && all.iter().all(|d| list.contains(d)) {
            None
        } else {
            Some(list)
        };
    }

    notification::register_aumid();

    // Load the config first so the active language is available for early
    // notifications (such as the single-instance warning below).
    let initial_cfg = config::Config::load();
    i18n::set(i18n::resolve(initial_cfg.general.language.as_deref()));

    // Only one instance may run at a time: two instances would both apply
    // endpoint volume changes to the session volumes, doubling the scaling.
    if !single_instance::acquire() {
        notification::show_already_running();
        return Ok(());
    }

    let update_state: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    updater::spawn_update_checker(Arc::clone(&update_state));

    let init_dev_cfg = active_device_config(&initial_cfg);
    let softvol_flag = Arc::new(AtomicBool::new(init_dev_cfg.force_sw_volume));
    let cap_flag = Arc::new(AtomicU32::new(init_dev_cfg.cap_percent));
    let scroll_step = Arc::new(AtomicU32::new(initial_cfg.general.scroll_step_percent));
    let mut tray_state = tray::build_tray(
        initial_cfg.general.autostart,
        init_dev_cfg.force_sw_volume,
        initial_cfg.general.night_enabled,
        init_dev_cfg.cap_percent,
        &initial_cfg.general.cap_presets,
        initial_cfg.general.startup_volume,
        &device_menu_state(&initial_cfg),
        i18n::strings().status_inactive,
    )?;
    let cfg_state = Arc::new(RwLock::new(initial_cfg));

    fn make_popup_snapshot(
        cfg: &config::Config,
        bridge: &Option<audio::AudioBridge>,
        softvol: bool,
        cap: u32,
    ) -> popup::PopupSnapshot {
        let (connected, volume_pct, muted) = match bridge {
            Some(b) => {
                let (v, m) = b.current_volume();
                (true, (v * 100.0).round() as u32, m)
            }
            None => (false, 0, false),
        };
        let dev_state = device_menu_state(cfg);
        popup::PopupSnapshot {
            connected,
            volume_pct,
            muted,
            cap_percent: cap,
            cap_presets: cfg.general.cap_presets.clone(),
            softvol,
            night: cfg.general.night_enabled,
            autostart: cfg.general.autostart,
            all_devices: dev_state.all_allowed,
            devices: dev_state.items,
            lang: i18n::lang(),
        }
    }

    // Track config file mtime to detect external edits for hot-reload
    let mut last_config_mtime: Option<std::time::SystemTime> =
        std::fs::metadata(config::Config::path())
            .ok()
            .and_then(|m| m.modified().ok());

    let watcher = audio::DeviceWatcher::new()?;
    let mut bridge: Option<audio::AudioBridge> = {
        let cfg = cfg_state.read().unwrap();
        let (b, target_missing) = create_bridge(&cfg, softvol_flag.clone(), cap_flag.clone());
        if b.is_none() && target_missing {
            if let Some(ref name) = cfg.general.pin_device {
                notification::show_device_not_found(name);
            }
        }
        b
    };

    if let Some(ref b) = bridge {
        if let Some(vol) = cfg_state.read().unwrap().general.startup_volume {
            let _ = b.set_volume(vol as f32 / 100.0);
        }
    }

    let popup_menu = popup::PopupMenu::new(make_popup_snapshot(
        &cfg_state.read().unwrap(),
        &bridge,
        softvol_flag.load(Ordering::Relaxed),
        cap_flag.load(Ordering::Relaxed),
    ))?;

    fn make_settings_snapshot(
        cfg: &config::Config,
        softvol: bool,
        cap: u32,
    ) -> settings::SettingsSnapshot {
        let dev_state = device_menu_state(cfg);
        settings::SettingsSnapshot {
            autostart: cfg.general.autostart,
            softvol,
            scroll_step: cfg.general.scroll_step_percent,
            startup_volume: cfg.general.startup_volume,
            lang: i18n::lang(),
            cap_percent: cap,
            night_enabled: cfg.general.night_enabled,
            night_cap: cfg.general.night_cap,
            night_start: cfg.general.night_start.clone(),
            night_end: cfg.general.night_end.clone(),
            all_devices: dev_state.all_allowed,
            devices: dev_state.items,
        }
    }

    let settings_win = settings::SettingsWindow::new(make_settings_snapshot(
        &cfg_state.read().unwrap(),
        softvol_flag.load(Ordering::Relaxed),
        cap_flag.load(Ordering::Relaxed),
    ))?;

    let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0)? };

    unsafe { SetTimer(HWND(0), 1, 1000, None) };

    let mut last_display: Option<(u32, bool, u32)> = None;
    let mut exclusive_mode_active = false;
    let mut in_night_mode = false;
    let mut update_notified = false;
    let mut msg = MSG::default();
    loop {
        unsafe {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Drain scroll notches accumulated by the mouse hook
        let scroll = PENDING_SCROLL.swap(0, Ordering::Relaxed);
        if scroll != 0 {
            if let Some(ref b) = bridge {
                let step = scroll_step.load(Ordering::Relaxed) as f32 / 100.0;
                let _ = b.adjust_volume(scroll as f32 * step);
            }
        }

        // Update tray icon, tooltip and status row when volume, mute, or cap changes
        if let Some(ref b) = bridge {
            let (vol, muted) = b.current_volume();
            let pct = (vol * 100.0).round() as u32;
            let cap = cap_flag.load(Ordering::Relaxed);
            let display = (pct, muted, cap);
            if Some(display) != last_display {
                last_display = Some(display);
                if let Ok(icon) = tray::render_volume_icon(vol, muted) {
                    let _ = tray_state.update_icon(icon);
                }
                let tooltip = i18n::strings().tooltip(pct, cap, muted);
                let status_text = if muted {
                    format!("🔇 {tooltip}")
                } else {
                    format!("● {tooltip}")
                };
                tray_state.set_tooltip(&tooltip);
                tray_state.set_status(&status_text);
                if popup_menu.is_visible() {
                    popup_menu.update(make_popup_snapshot(
                        &cfg_state.read().unwrap(),
                        &bridge,
                        softvol_flag.load(Ordering::Relaxed),
                        cap,
                    ));
                }
            }
        } else if last_display.take().is_some() {
            // The bridge went away (pinned device unplugged, disallowed, or the
            // pin changed). Drop the stale level from both icon and menu.
            tray_state.set_status(i18n::strings().status_inactive);
            if let Ok(icon) = tray::render_base_icon() {
                let _ = tray_state.update_icon(icon);
            }
            if popup_menu.is_visible() {
                popup_menu.update(make_popup_snapshot(
                    &cfg_state.read().unwrap(),
                    &bridge,
                    softvol_flag.load(Ordering::Relaxed),
                    cap_flag.load(Ordering::Relaxed),
                ));
            }
        }

        // Timer tick: exclusive mode check + config hot-reload
        if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_TIMER {
            if let Some(ref b) = bridge {
                let exclusive = b.check_exclusive_mode();
                if exclusive && !exclusive_mode_active {
                    exclusive_mode_active = true;
                    notification::show_exclusive_mode_active();
                } else if !exclusive && exclusive_mode_active {
                    exclusive_mode_active = false;
                    notification::show_exclusive_mode_ended();
                }
            }

            // Night mode: auto-lower cap on schedule
            {
                let cfg = cfg_state.read().unwrap();
                if let Some((start_min, end_min)) = cfg.general.night_window_minutes() {
                    let now_min = local_time_minutes();
                    let night = if start_min <= end_min {
                        now_min >= start_min && now_min < end_min
                    } else {
                        now_min >= start_min || now_min < end_min
                    };
                    if night && !in_night_mode {
                        in_night_mode = true;
                        cap_flag.store(cfg.general.night_cap, Ordering::Relaxed);
                        if let Some(ref b) = bridge {
                            let _ = b.apply_cap();
                        }
                    } else if !night && in_night_mode {
                        in_night_mode = false;
                        // Restore the cap that is actually in effect for the
                        // current device, not `[default]` — a pinned device may
                        // carry its own override.
                        cap_flag.store(active_device_config(&cfg).cap_percent, Ordering::Relaxed);
                        if let Some(ref b) = bridge {
                            let _ = b.apply_cap();
                        }
                    }
                } else if in_night_mode {
                    in_night_mode = false;
                    cap_flag.store(active_device_config(&cfg).cap_percent, Ordering::Relaxed);
                    if let Some(ref b) = bridge {
                        let _ = b.apply_cap();
                    }
                }
            }

            // Notify once when a new version is detected
            if !update_notified {
                if let Some(tag) = update_state.lock().unwrap().clone() {
                    update_notified = true;
                    let url =
                        format!("https://github.com/jeffreytse/winsoftvol/releases/tag/{tag}");
                    notification::show_update_available(&tag, &url);
                }
            }

            // Hot-reload config when file changes externally
            let cfg_path = config::Config::path();
            if let Ok(meta) = std::fs::metadata(&cfg_path) {
                if let Ok(mtime) = meta.modified() {
                    let now = std::time::SystemTime::now();
                    let age = now.duration_since(mtime).unwrap_or_default();
                    // Only reload if file changed since last load and has settled (>500ms)
                    if Some(mtime) != last_config_mtime
                        && age >= std::time::Duration::from_millis(500)
                    {
                        last_config_mtime = Some(mtime);
                        match config::Config::try_load() {
                            Ok(new_cfg) => {
                                let (devices_changed, pin_changed) = {
                                    let old = cfg_state.read().unwrap();
                                    (
                                        new_cfg.general.devices != old.general.devices,
                                        new_cfg.general.pin_device != old.general.pin_device,
                                    )
                                };
                                let dev_cfg = active_device_config(&new_cfg);
                                softvol_flag.store(dev_cfg.force_sw_volume, Ordering::Relaxed);
                                cap_flag.store(dev_cfg.cap_percent, Ordering::Relaxed);
                                scroll_step
                                    .store(new_cfg.general.scroll_step_percent, Ordering::Relaxed);
                                if let Some(ref b) = bridge {
                                    let _ = b.apply_cap();
                                }
                                tray_state.set_softvol(dev_cfg.force_sw_volume);
                                tray_state.set_volcap(dev_cfg.cap_percent);
                                tray_state.set_night(new_cfg.general.night_enabled);
                                tray_state.set_startup_vol(new_cfg.general.startup_volume);
                                // Apply a language change coming from the config file.
                                let new_lang =
                                    i18n::resolve(new_cfg.general.language.as_deref());
                                if new_lang != i18n::lang() {
                                    i18n::set(new_lang);
                                    tray_state.apply_language();
                                    last_display = None;
                                }
                                in_night_mode = false;
                                let old_autostart = cfg_state.read().unwrap().general.autostart;
                                if new_cfg.general.autostart != old_autostart {
                                    let _ = autostart::set(new_cfg.general.autostart);
                                    tray_state.set_autostart(new_cfg.general.autostart);
                                }
                                *cfg_state.write().unwrap() = new_cfg;
                                if devices_changed || pin_changed {
                                    // The allow list or the pinned target changed,
                                    // so the bridge must be re-created — a pin
                                    // change would otherwise only take effect
                                    // after a restart.
                                    drop(bridge.take());
                                    {
                                        let cfg = cfg_state.read().unwrap();
                                        let (b, _) = create_bridge(
                                            &cfg,
                                            softvol_flag.clone(),
                                            cap_flag.clone(),
                                        );
                                        bridge = b;
                                    }
                                    if devices_changed {
                                        tray_state.set_devices(&device_menu_state(
                                            &cfg_state.read().unwrap(),
                                        ));
                                    }
                                }
                            }
                            Err(e) => {
                                notification::show_config_error(&e.to_string());
                            }
                        }
                    }
                }
            }
        }

        if watcher.check() {
            drop(bridge.take());
            {
                let cfg = cfg_state.read().unwrap();
                let (b, target_missing) =
                    create_bridge(&cfg, softvol_flag.clone(), cap_flag.clone());
                bridge = b;
                if bridge.is_some() {
                    notification::show_device_reconnected();
                } else if target_missing {
                    if let Some(ref name) = cfg.general.pin_device {
                        notification::show_device_not_found(name);
                    }
                }
            }
            // The set of output devices may have changed; refresh the menu.
            tray_state.set_devices(&device_menu_state(&cfg_state.read().unwrap()));
        }

        while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
            match event {
                tray_icon::TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } => {
                    if let Some(ref b) = bridge {
                        let _ = b.toggle_mute();
                    }
                }
                tray_icon::TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Right,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } => {
                    popup_menu.toggle_at_cursor(make_popup_snapshot(
                        &cfg_state.read().unwrap(),
                        &bridge,
                        softvol_flag.load(Ordering::Relaxed),
                        cap_flag.load(Ordering::Relaxed),
                    ));
                }
                tray_icon::TrayIconEvent::Enter { .. } => {
                    CURSOR_OVER_TRAY.store(true, Ordering::Relaxed);
                    let mut pt = windows::Win32::Foundation::POINT::default();
                    if unsafe {
                        windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok()
                    } {
                        TRAY_CX.store(pt.x, Ordering::Relaxed);
                        TRAY_CY.store(pt.y, Ordering::Relaxed);
                    }
                }
                tray_icon::TrayIconEvent::Leave { .. } => {
                    CURSOR_OVER_TRAY.store(false, Ordering::Relaxed);
                }
                _ => {}
            }
        }

        for action in popup::drain_actions() {
            match action {
                popup::PopupAction::SetVolume(vol) => {
                    if let Some(ref b) = bridge {
                        let _ = b.set_volume(vol);
                    }
                }
                popup::PopupAction::AdjustVolume(delta) => {
                    if let Some(ref b) = bridge {
                        let _ = b.adjust_volume(delta);
                    }
                }
                popup::PopupAction::ToggleMute => {
                    if let Some(ref b) = bridge {
                        let _ = b.toggle_mute();
                    }
                }
                popup::PopupAction::ToggleSoftvol => {
                    let new_state = !softvol_flag.load(Ordering::Relaxed);
                    softvol_flag.store(new_state, Ordering::Relaxed);
                    tray_state.set_softvol(new_state);
                    let mut cfg = cfg_state.write().unwrap();
                    active_device_config_mut(&mut cfg).force_sw_volume = new_state;
                    let _ = cfg.save();
                }
                popup::PopupAction::ToggleNight => {
                    let new_state = {
                        let mut cfg = cfg_state.write().unwrap();
                        cfg.general.night_enabled = !cfg.general.night_enabled;
                        let _ = cfg.save();
                        cfg.general.night_enabled
                    };
                    tray_state.set_night(new_state);
                    if !new_state && in_night_mode {
                        in_night_mode = false;
                        let cfg = cfg_state.read().unwrap();
                        cap_flag.store(active_device_config(&cfg).cap_percent, Ordering::Relaxed);
                        if let Some(ref b) = bridge {
                            let _ = b.apply_cap();
                        }
                    }
                }
                popup::PopupAction::ToggleAutostart => {
                    let new_state = !cfg_state.read().unwrap().general.autostart;
                    if let Err(e) = autostart::set(new_state) {
                        eprintln!("autostart error: {e}");
                    }
                    tray_state.set_autostart(new_state);
                    let mut cfg = cfg_state.write().unwrap();
                    cfg.general.autostart = new_state;
                    let _ = cfg.save();
                }
                popup::PopupAction::SetCap(pct) => {
                    cap_flag.store(pct, Ordering::Relaxed);
                    if let Some(ref b) = bridge {
                        let _ = b.apply_cap();
                    }
                    {
                        let mut cfg = cfg_state.write().unwrap();
                        active_device_config_mut(&mut cfg).cap_percent = pct;
                        let _ = cfg.save();
                    }
                    tray_state.set_volcap(pct);
                }
                popup::PopupAction::SelectAllDevices => {
                    {
                        let mut cfg = cfg_state.write().unwrap();
                        cfg.general.devices = None;
                        let _ = cfg.save();
                    }
                    tray_state.set_devices(&device_menu_state(&cfg_state.read().unwrap()));
                    drop(bridge.take());
                    {
                        let cfg = cfg_state.read().unwrap();
                        let (b, _) = create_bridge(&cfg, softvol_flag.clone(), cap_flag.clone());
                        bridge = b;
                    }
                    popup_menu.update(make_popup_snapshot(
                        &cfg_state.read().unwrap(),
                        &bridge,
                        softvol_flag.load(Ordering::Relaxed),
                        cap_flag.load(Ordering::Relaxed),
                    ));
                }
                popup::PopupAction::ToggleDevice(name) => {
                    {
                        let mut cfg = cfg_state.write().unwrap();
                        toggle_device(&mut cfg, &name);
                        let _ = cfg.save();
                    }
                    tray_state.set_devices(&device_menu_state(&cfg_state.read().unwrap()));
                    drop(bridge.take());
                    {
                        let cfg = cfg_state.read().unwrap();
                        let (b, _) = create_bridge(&cfg, softvol_flag.clone(), cap_flag.clone());
                        bridge = b;
                    }
                    popup_menu.update(make_popup_snapshot(
                        &cfg_state.read().unwrap(),
                        &bridge,
                        softvol_flag.load(Ordering::Relaxed),
                        cap_flag.load(Ordering::Relaxed),
                    ));
                }
                popup::PopupAction::SetLanguage(lang) => {
                    if lang != i18n::lang() {
                        i18n::set(lang);
                        {
                            let mut cfg = cfg_state.write().unwrap();
                            cfg.general.language = Some(lang.code().to_string());
                            let _ = cfg.save();
                        }
                        tray_state.apply_language();
                        last_display = None;
                    }
                }
                popup::PopupAction::OpenConfig => {
                    settings_win.show(make_settings_snapshot(
                        &cfg_state.read().unwrap(),
                        softvol_flag.load(Ordering::Relaxed),
                        cap_flag.load(Ordering::Relaxed),
                    ));
                }
                popup::PopupAction::ShowAbout => {
                    let latest = update_state.lock().unwrap().clone();
                    about::show_about(latest.as_deref());
                }
                popup::PopupAction::Quit => {
                    unsafe {
                        let _ = KillTimer(HWND(0), 1);
                    }
                    drop(bridge.take());
                    unsafe {
                        let _ = UnhookWindowsHookEx(hook);
                    }
                    return Ok(());
                }
            }
        }

        for action in settings::drain_actions() {
            match action {
                settings::SettingsAction::ToggleAutostart => {
                    let new_state = !cfg_state.read().unwrap().general.autostart;
                    if let Err(e) = autostart::set(new_state) {
                        eprintln!("autostart error: {e}");
                    }
                    tray_state.set_autostart(new_state);
                    let mut cfg = cfg_state.write().unwrap();
                    cfg.general.autostart = new_state;
                    let _ = cfg.save();
                }
                settings::SettingsAction::ToggleSoftvol => {
                    let new_state = !softvol_flag.load(Ordering::Relaxed);
                    softvol_flag.store(new_state, Ordering::Relaxed);
                    tray_state.set_softvol(new_state);
                    let mut cfg = cfg_state.write().unwrap();
                    active_device_config_mut(&mut cfg).force_sw_volume = new_state;
                    let _ = cfg.save();
                }
                settings::SettingsAction::SetScrollStep(step) => {
                    scroll_step.store(step, Ordering::Relaxed);
                    let mut cfg = cfg_state.write().unwrap();
                    cfg.general.scroll_step_percent = step;
                    let _ = cfg.save();
                }
                settings::SettingsAction::SetStartupVolume(vol) => {
                    {
                        let mut cfg = cfg_state.write().unwrap();
                        cfg.general.startup_volume = vol;
                        let _ = cfg.save();
                    }
                    tray_state.set_startup_vol(vol);
                }
                settings::SettingsAction::SetLanguage(lang) => {
                    if lang != i18n::lang() {
                        i18n::set(lang);
                        {
                            let mut cfg = cfg_state.write().unwrap();
                            cfg.general.language = Some(lang.code().to_string());
                            let _ = cfg.save();
                        }
                        tray_state.apply_language();
                        last_display = None;
                    }
                }
                settings::SettingsAction::SetCap(pct) => {
                    cap_flag.store(pct, Ordering::Relaxed);
                    if let Some(ref b) = bridge {
                        let _ = b.apply_cap();
                    }
                    {
                        let mut cfg = cfg_state.write().unwrap();
                        active_device_config_mut(&mut cfg).cap_percent = pct;
                        let _ = cfg.save();
                    }
                    tray_state.set_volcap(pct);
                }
                settings::SettingsAction::ToggleNight => {
                    let new_state = {
                        let mut cfg = cfg_state.write().unwrap();
                        cfg.general.night_enabled = !cfg.general.night_enabled;
                        let _ = cfg.save();
                        cfg.general.night_enabled
                    };
                    tray_state.set_night(new_state);
                    if !new_state && in_night_mode {
                        in_night_mode = false;
                        let cfg = cfg_state.read().unwrap();
                        cap_flag.store(active_device_config(&cfg).cap_percent, Ordering::Relaxed);
                        if let Some(ref b) = bridge {
                            let _ = b.apply_cap();
                        }
                    }
                }
                settings::SettingsAction::SetNightCap(nc) => {
                    let mut cfg = cfg_state.write().unwrap();
                    cfg.general.night_cap = nc;
                    let _ = cfg.save();
                    if in_night_mode {
                        cap_flag.store(nc, Ordering::Relaxed);
                        if let Some(ref b) = bridge {
                            let _ = b.apply_cap();
                        }
                    }
                }
                settings::SettingsAction::SetNightWindow(start, end) => {
                    let mut cfg = cfg_state.write().unwrap();
                    cfg.general.night_start = start;
                    cfg.general.night_end = end;
                    let _ = cfg.save();
                }
                settings::SettingsAction::SelectAllDevices => {
                    {
                        let mut cfg = cfg_state.write().unwrap();
                        cfg.general.devices = None;
                        let _ = cfg.save();
                    }
                    tray_state.set_devices(&device_menu_state(&cfg_state.read().unwrap()));
                    drop(bridge.take());
                    {
                        let cfg = cfg_state.read().unwrap();
                        let (b, _) = create_bridge(&cfg, softvol_flag.clone(), cap_flag.clone());
                        bridge = b;
                    }
                    settings_win.update(make_settings_snapshot(
                        &cfg_state.read().unwrap(),
                        softvol_flag.load(Ordering::Relaxed),
                        cap_flag.load(Ordering::Relaxed),
                    ));
                }
                settings::SettingsAction::ToggleDevice(name) => {
                    {
                        let mut cfg = cfg_state.write().unwrap();
                        toggle_device(&mut cfg, &name);
                        let _ = cfg.save();
                    }
                    tray_state.set_devices(&device_menu_state(&cfg_state.read().unwrap()));
                    drop(bridge.take());
                    {
                        let cfg = cfg_state.read().unwrap();
                        let (b, _) = create_bridge(&cfg, softvol_flag.clone(), cap_flag.clone());
                        bridge = b;
                    }
                    settings_win.update(make_settings_snapshot(
                        &cfg_state.read().unwrap(),
                        softvol_flag.load(Ordering::Relaxed),
                        cap_flag.load(Ordering::Relaxed),
                    ));
                }
                settings::SettingsAction::OpenConfigFile => {
                    open_config_file();
                }
            }
        }

        while let Ok(event) = muda::MenuEvent::receiver().try_recv() {
            if event.id() == &tray_state.about_id {
                let latest = update_state.lock().unwrap().clone();
                about::show_about(latest.as_deref());
            } else if event.id() == &tray_state.open_config_id {
                open_config_file();
            } else if event.id() == &tray_state.quit_id {
                unsafe {
                    let _ = KillTimer(HWND(0), 1);
                }
                drop(bridge.take());
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
                return Ok(());
            } else if event.id() == &tray_state.autostart_id {
                let new_state = !cfg_state.read().unwrap().general.autostart;
                if let Err(e) = autostart::set(new_state) {
                    eprintln!("autostart error: {e}");
                }
                {
                    let mut cfg = cfg_state.write().unwrap();
                    cfg.general.autostart = new_state;
                    let _ = cfg.save();
                }
            } else if event.id() == &tray_state.softvol_id {
                let new_state = !softvol_flag.load(Ordering::Relaxed);
                softvol_flag.store(new_state, Ordering::Relaxed);
                {
                    let mut cfg = cfg_state.write().unwrap();
                    active_device_config_mut(&mut cfg).force_sw_volume = new_state;
                    let _ = cfg.save();
                }
            } else if event.id() == &tray_state.night_id {
                let new_state = {
                    let mut cfg = cfg_state.write().unwrap();
                    cfg.general.night_enabled = !cfg.general.night_enabled;
                    let _ = cfg.save();
                    cfg.general.night_enabled
                };
                tray_state.set_night(new_state);
                if !new_state && in_night_mode {
                    in_night_mode = false;
                    let cfg = cfg_state.read().unwrap();
                    cap_flag.store(cfg.default.cap_percent, Ordering::Relaxed);
                    if let Some(ref b) = bridge {
                        let _ = b.apply_cap();
                    }
                }
            } else {
                let mut handled = false;
                // Language selection: switch immediately and persist the choice.
                for (id, lang) in &tray_state.lang_ids {
                    if event.id() == id {
                        if *lang != i18n::lang() {
                            i18n::set(*lang);
                            {
                                let mut cfg = cfg_state.write().unwrap();
                                cfg.general.language = Some(lang.code().to_string());
                                let _ = cfg.save();
                            }
                            tray_state.apply_language();
                            // Force the tooltip to be regenerated in the new language.
                            last_display = None;
                        }
                        handled = true;
                        break;
                    }
                }
                if !handled && event.id() == &tray_state.devices_all_id {
                    // "All devices" collapses the allow list back to its
                    // unrestricted form (`devices = None`) in one click, rather
                    // than making the user tick every entry by hand.
                    {
                        let mut cfg = cfg_state.write().unwrap();
                        cfg.general.devices = None;
                        let _ = cfg.save();
                    }
                    tray_state.set_devices(&device_menu_state(&cfg_state.read().unwrap()));
                    drop(bridge.take());
                    {
                        let cfg = cfg_state.read().unwrap();
                        let (b, _) = create_bridge(&cfg, softvol_flag.clone(), cap_flag.clone());
                        bridge = b;
                    }
                    handled = true;
                }
                if !handled {
                    let toggled = tray_state
                        .device_ids
                        .iter()
                        .find(|(id, _)| event.id() == id)
                        .map(|(_, name)| name.clone());
                    if let Some(name) = toggled {
                        {
                            let mut cfg = cfg_state.write().unwrap();
                            toggle_device(&mut cfg, &name);
                            let _ = cfg.save();
                        }
                        tray_state
                            .set_devices(&device_menu_state(&cfg_state.read().unwrap()));
                        drop(bridge.take());
                        {
                            let cfg = cfg_state.read().unwrap();
                            let (b, _) =
                                create_bridge(&cfg, softvol_flag.clone(), cap_flag.clone());
                            bridge = b;
                        }
                        handled = true;
                    }
                }
                if !handled {
                    for (id, pct) in &tray_state.volcap_ids {
                        if event.id() == id {
                            cap_flag.store(*pct, Ordering::Relaxed);
                            if let Some(ref b) = bridge {
                                let _ = b.apply_cap();
                            }
                            {
                                let mut cfg = cfg_state.write().unwrap();
                                active_device_config_mut(&mut cfg).cap_percent = *pct;
                                let _ = cfg.save();
                            }
                            tray_state.set_volcap(*pct);
                            handled = true;
                            break;
                        }
                    }
                }
                if !handled {
                    for (id, vol) in &tray_state.startup_vol_ids {
                        if event.id() == id {
                            {
                                let mut cfg = cfg_state.write().unwrap();
                                cfg.general.startup_volume = *vol;
                                let _ = cfg.save();
                            }
                            tray_state.set_startup_vol(*vol);
                            break;
                        }
                    }
                }
            }
        }
    }

    unsafe {
        let _ = KillTimer(HWND(0), 1);
        let _ = UnhookWindowsHookEx(hook);
    }
    drop(bridge.take());
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("winsoftvol only runs on Windows");
    std::process::exit(1);
}
