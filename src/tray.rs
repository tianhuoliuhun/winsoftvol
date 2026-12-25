use std::sync::OnceLock;

use muda::{CheckMenuItem, IsMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{TrayIcon, TrayIconBuilder};

use crate::i18n;

const ICON: &[u8] = include_bytes!("../assets/icon.png");

/// Choices offered by the "startup volume" submenu.
///
/// Deliberately independent of `cap_presets`: the cap presets are ceilings the
/// user picks from, whereas the startup level also needs low steps (down to
/// silence) to be usable as a gentle fade-in target.
const STARTUP_VOLUME_PRESETS: [u32; 7] = [100, 80, 60, 40, 20, 10, 0];

/// Longest device name kept verbatim in the menu before it gets elided.
const DEVICE_LABEL_MAX_CHARS: usize = 42;

/// The output-device list as the tray should present it, plus whether the allow
/// list currently restricts anything at all (i.e. `devices = None`).
pub struct DeviceMenuState {
    pub items: Vec<(String, bool)>,
    pub all_allowed: bool,
}

pub struct Tray {
    _icon: TrayIcon,
    pub about_id: MenuId,
    pub autostart_id: MenuId,
    pub softvol_id: MenuId,
    pub night_id: MenuId,
    pub open_config_id: MenuId,
    pub devices_all_id: MenuId,
    pub volcap_ids: Vec<(MenuId, u32)>,
    pub startup_vol_ids: Vec<(MenuId, Option<u32>)>,
    pub lang_ids: Vec<(MenuId, i18n::Lang)>,
    pub device_ids: Vec<(MenuId, String)>,
    status_item: MenuItem,
    about_item: MenuItem,
    open_config_item: MenuItem,
    autostart_item: CheckMenuItem,
    softvol_item: CheckMenuItem,
    night_item: CheckMenuItem,
    devices_all_item: CheckMenuItem,
    devices_sep: PredefinedMenuItem,
    devices_empty_item: MenuItem,
    volcap_submenu: Submenu,
    sv_submenu: Submenu,
    lang_submenu: Submenu,
    devices_submenu: Submenu,
    volcap_items: Vec<CheckMenuItem>,
    startup_vol_items: Vec<CheckMenuItem>,
    lang_items: Vec<CheckMenuItem>,
    device_items: Vec<CheckMenuItem>,
    quit_item: MenuItem,
    pub quit_id: MenuId,
}

#[allow(clippy::too_many_arguments)]
pub fn build_tray(
    autostart_enabled: bool,
    softvol_enabled: bool,
    night_enabled: bool,
    volcap_percent: u32,
    cap_presets: &[u32],
    startup_volume: Option<u32>,
    devices: &DeviceMenuState,
    status: &str,
) -> anyhow::Result<Tray> {
    let s = i18n::strings();

    // A permanently disabled first row that reads the live level, so the menu
    // answers "what is it at right now?" without hovering for a tooltip.
    let status_item = MenuItem::new(status, false, None);

    let about_item = MenuItem::new(s.menu_about, true, None);
    let open_config_item = MenuItem::new(s.menu_open_config, true, None);
    let autostart_item = CheckMenuItem::new(s.menu_autostart, true, autostart_enabled, None);
    let softvol_item = CheckMenuItem::new(s.menu_softvol, true, softvol_enabled, None);
    let night_item = CheckMenuItem::new(s.menu_night, true, night_enabled, None);
    let quit_item = MenuItem::new(s.menu_quit, true, None);

    let about_id = about_item.id().clone();
    let open_config_id = open_config_item.id().clone();
    let autostart_id = autostart_item.id().clone();
    let softvol_id = softvol_item.id().clone();
    let night_id = night_item.id().clone();
    let quit_id = quit_item.id().clone();

    // Max volume submenu — built from config presets
    let mut volcap_items: Vec<CheckMenuItem> = Vec::new();
    let mut volcap_ids: Vec<(MenuId, u32)> = Vec::new();
    for &pct in cap_presets {
        let label = format!("{pct}%");
        let item = CheckMenuItem::new(&label, true, pct == volcap_percent, None);
        volcap_ids.push((item.id().clone(), pct));
        volcap_items.push(item);
    }
    let volcap_dyn: Vec<&dyn IsMenuItem> =
        volcap_items.iter().map(|i| i as &dyn IsMenuItem).collect();
    let volcap_submenu = Submenu::with_items(s.menu_volcap, true, &volcap_dyn)?;

    // Startup volume submenu — "Off" + its own preset ladder
    let off_item = CheckMenuItem::new(s.menu_off, true, startup_volume.is_none(), None);
    let mut startup_vol_ids: Vec<(MenuId, Option<u32>)> = vec![(off_item.id().clone(), None)];
    let mut startup_vol_items: Vec<CheckMenuItem> = vec![off_item];
    for &pct in STARTUP_VOLUME_PRESETS.iter() {
        let label = format!("{pct}%");
        let item = CheckMenuItem::new(&label, true, startup_volume == Some(pct), None);
        startup_vol_ids.push((item.id().clone(), Some(pct)));
        startup_vol_items.push(item);
    }
    let sv_dyn: Vec<&dyn IsMenuItem> = startup_vol_items
        .iter()
        .map(|i| i as &dyn IsMenuItem)
        .collect();
    let sv_submenu = Submenu::with_items(s.menu_startup_vol, true, &sv_dyn)?;

    // Language submenu — one check item per language, labelled in its own language
    let mut lang_items: Vec<CheckMenuItem> = Vec::new();
    let mut lang_ids: Vec<(MenuId, i18n::Lang)> = Vec::new();
    let active_lang = i18n::lang();
    for lang in i18n::Lang::ALL {
        let item = CheckMenuItem::new(lang.native_name(), true, lang == active_lang, None);
        lang_ids.push((item.id().clone(), lang));
        lang_items.push(item);
    }
    let lang_dyn: Vec<&dyn IsMenuItem> = lang_items.iter().map(|i| i as &dyn IsMenuItem).collect();
    let lang_submenu = Submenu::with_items(s.menu_language, true, &lang_dyn)?;

    // Devices submenu — an "all devices" shortcut above the multi-select list.
    // `all_allowed` mirrors `devices = None`, which no individual check item can
    // express: when the list is unrestricted every device is checked, which is
    // indistinguishable from the user having ticked them all by hand.
    let devices_all_item =
        CheckMenuItem::new(s.menu_all_devices, true, devices.all_allowed, None);
    let devices_all_id = devices_all_item.id().clone();
    let devices_sep = PredefinedMenuItem::separator();
    let devices_empty_item = MenuItem::new(s.menu_no_devices, false, None);

    let mut device_items: Vec<CheckMenuItem> = Vec::new();
    let mut device_ids: Vec<(MenuId, String)> = Vec::new();
    for (name, checked) in &devices.items {
        let item = CheckMenuItem::new(elide_device_label(name), true, *checked, None);
        device_ids.push((item.id().clone(), name.clone()));
        device_items.push(item);
    }

    let mut dev_dyn: Vec<&dyn IsMenuItem> = vec![
        &devices_all_item as &dyn IsMenuItem,
        &devices_sep as &dyn IsMenuItem,
    ];
    for item in &device_items {
        dev_dyn.push(item as &dyn IsMenuItem);
    }
    if devices.items.is_empty() {
        dev_dyn.push(&devices_empty_item as &dyn IsMenuItem);
    }
    let devices_submenu = Submenu::with_items(s.menu_devices, true, &dev_dyn)?;

    let menu = Menu::new();
    menu.append(&status_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&softvol_item)?;
    menu.append(&night_item)?;
    menu.append(&autostart_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&volcap_submenu)?;
    menu.append(&sv_submenu)?;
    menu.append(&devices_submenu)?;
    menu.append(&lang_submenu)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&open_config_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&about_item)?;
    menu.append(&quit_item)?;

    let icon = base_icon_rgba()
        .map(|base| {
            let (w, h) = base.dimensions();
            tray_icon::Icon::from_rgba(base.as_raw().clone(), w, h)
        })
        .transpose()?
        .ok_or_else(|| anyhow::anyhow!("embedded tray icon could not be decoded"))?;

    let tray = TrayIconBuilder::new()
        .with_menu_on_left_click(false)
        .with_tooltip(s.tooltip_active)
        .with_icon(icon)
        .build()?;

    Ok(Tray {
        _icon: tray,
        about_id,
        autostart_id,
        softvol_id,
        night_id,
        open_config_id,
        devices_all_id,
        volcap_ids,
        startup_vol_ids,
        lang_ids,
        device_ids,
        status_item,
        about_item,
        open_config_item,
        autostart_item,
        softvol_item,
        night_item,
        devices_all_item,
        devices_sep,
        devices_empty_item,
        volcap_submenu,
        sv_submenu,
        lang_submenu,
        devices_submenu,
        volcap_items,
        startup_vol_items,
        lang_items,
        device_items,
        quit_item,
        quit_id,
    })
}

/// Menu labels have no tooltips, and some drivers append port / index suffixes
/// that make endpoint names very wide. Truncate for display only — the config
/// keeps storing the full name, which is what matching actually uses.
fn elide_device_label(name: &str) -> String {
    if name.chars().count() <= DEVICE_LABEL_MAX_CHARS {
        return name.to_string();
    }
    let mut out: String = name.chars().take(DEVICE_LABEL_MAX_CHARS - 1).collect();
    out.push('…');
    out
}

/// The embedded icon decoded once and kept for the process lifetime.
///
/// Rendering a level icon happens on every volume step (once per wheel notch),
/// so decoding the PNG and resizing it each time would be pure waste.
fn base_icon_rgba() -> Option<&'static image::RgbaImage> {
    static BASE: OnceLock<Option<image::RgbaImage>> = OnceLock::new();
    BASE.get_or_init(|| image::load_from_memory(ICON).ok().map(|i| i.into_rgba8()))
        .as_ref()
}

fn bar_filled_px(volume: f32, size: u32) -> u32 {
    ((volume.clamp(0.0, 1.0) * size as f32).round() as u32).min(size)
}

const ICON_SIZE: u32 = 32;
const BAR_HEIGHT: u32 = 6;
const BAR_MARGIN_X: u32 = 2;
const BAR_MARGIN_BOTTOM: u32 = 1;

/// The plain application icon, used when no bridge is attached.
pub fn render_base_icon() -> anyhow::Result<tray_icon::Icon> {
    let base = base_icon_rgba()
        .ok_or_else(|| anyhow::anyhow!("embedded tray icon could not be decoded"))?;
    let (w, h) = base.dimensions();
    Ok(tray_icon::Icon::from_rgba(base.as_raw().clone(), w, h)?)
}

/// Renders a 32×32 icon with a pill-style volume bar overlaid near the bottom.
///
/// Uses Lanczos3 resampling for crisp edges, a subtle dark translucent track
/// with rounded end-caps, and a slightly brighter top row on the fill so it
/// stays readable on both light and dark taskbars.
pub fn render_volume_icon(volume: f32, muted: bool) -> anyhow::Result<tray_icon::Icon> {
    let base = base_icon_rgba()
        .ok_or_else(|| anyhow::anyhow!("embedded tray icon could not be decoded"))?;
    let mut img =
        image::imageops::resize(base, ICON_SIZE, ICON_SIZE, image::imageops::FilterType::Lanczos3);

    let bar_w = ICON_SIZE - BAR_MARGIN_X * 2;
    let bar_x0 = BAR_MARGIN_X;
    let bar_y1 = ICON_SIZE - BAR_MARGIN_BOTTOM;
    let bar_y0 = bar_y1 - BAR_HEIGHT;

    let filled = bar_filled_px(volume, bar_w);

    let fill_top = if muted {
        image::Rgba([248u8, 108, 108, 255])
    } else {
        image::Rgba([255u8, 255, 255, 255])
    };
    let fill_body = if muted {
        image::Rgba([226u8, 72, 72, 255])
    } else {
        image::Rgba([230u8, 240, 255, 255])
    };
    let track_color = image::Rgba([18u8, 22, 28, 185]);
    let border_color = image::Rgba([0u8, 0, 0, 120]);

    // Soft 1px top halo above the bar for separation against light backgrounds
    if bar_y0 > 0 {
        for lx in 1..(bar_w.saturating_sub(1)) {
            let px = bar_x0 + lx;
            img.put_pixel(px, bar_y0 - 1, border_color);
        }
    }

    for ly in 0..BAR_HEIGHT {
        for lx in 0..bar_w {
            // Round all 4 outer corners by skipping the 4 corner pixels
            let is_corner = (ly == 0 || ly == BAR_HEIGHT - 1) && (lx == 0 || lx == bar_w - 1);
            if is_corner {
                continue;
            }
            let px = bar_x0 + lx;
            let py = bar_y0 + ly;
            let is_border = ly == 0 || ly == BAR_HEIGHT - 1 || lx == 0 || lx == bar_w - 1;
            let color = if lx < filled {
                if ly == 1 {
                    fill_top
                } else {
                    fill_body
                }
            } else if is_border {
                border_color
            } else {
                track_color
            };
            img.put_pixel(px, py, color);
        }
    }

    let (w, h) = img.dimensions();
    Ok(tray_icon::Icon::from_rgba(img.into_raw(), w, h)?)
}

impl Tray {
    /// Refresh every menu label and the language check marks for the active language.
    pub fn apply_language(&self) {
        let s = i18n::strings();
        self.about_item.set_text(s.menu_about);
        self.open_config_item.set_text(s.menu_open_config);
        self.autostart_item.set_text(s.menu_autostart);
        self.softvol_item.set_text(s.menu_softvol);
        self.night_item.set_text(s.menu_night);
        self.volcap_submenu.set_text(s.menu_volcap);
        self.sv_submenu.set_text(s.menu_startup_vol);
        self.lang_submenu.set_text(s.menu_language);
        self.devices_submenu.set_text(s.menu_devices);
        self.devices_all_item.set_text(s.menu_all_devices);
        self.devices_empty_item.set_text(s.menu_no_devices);
        self.quit_item.set_text(s.menu_quit);
        let active = i18n::lang();
        for (item, (_, lang)) in self.lang_items.iter().zip(self.lang_ids.iter()) {
            item.set_checked(*lang == active);
        }
    }

    /// Update the disabled status row (level, cap, mute) at the top of the menu.
    pub fn set_status(&self, text: &str) {
        self.status_item.set_text(text);
    }

    /// Rebuild the device submenu from the current output device list.
    pub fn set_devices(&mut self, devices: &DeviceMenuState) {
        for item in self.device_items.drain(..) {
            let _ = self.devices_submenu.remove(&item);
        }
        self.device_ids.clear();
        self.devices_all_item.set_checked(devices.all_allowed);

        // Keep the separator between "All devices" and the device list.
        let _ = self.devices_submenu.remove(&self.devices_sep);
        let _ = self.devices_submenu.remove(&self.devices_empty_item);
        let _ = self.devices_submenu.append(&self.devices_sep);

        for (name, checked) in &devices.items {
            let item = CheckMenuItem::new(elide_device_label(name), true, *checked, None);
            if self.devices_submenu.append(&item).is_ok() {
                self.device_ids.push((item.id().clone(), name.clone()));
                self.device_items.push(item);
            }
        }

        if devices.items.is_empty() {
            let _ = self.devices_submenu.append(&self.devices_empty_item);
        }
    }

    pub fn update_icon(&self, icon: tray_icon::Icon) -> anyhow::Result<()> {
        self._icon.set_icon(Some(icon))?;
        Ok(())
    }

    pub fn set_tooltip(&self, text: &str) {
        let _ = self._icon.set_tooltip(Some(text));
    }

    pub fn set_volcap(&self, pct: u32) {
        for (item, &(_, item_pct)) in self.volcap_items.iter().zip(self.volcap_ids.iter()) {
            item.set_checked(item_pct == pct);
        }
    }

    pub fn set_softvol(&self, enabled: bool) {
        self.softvol_item.set_checked(enabled);
    }

    pub fn set_night(&self, enabled: bool) {
        self.night_item.set_checked(enabled);
    }

    pub fn set_startup_vol(&self, vol: Option<u32>) {
        for (item, (_, item_vol)) in self
            .startup_vol_items
            .iter()
            .zip(self.startup_vol_ids.iter())
        {
            item.set_checked(*item_vol == vol);
        }
    }

    pub fn set_autostart(&self, enabled: bool) {
        self.autostart_item.set_checked(enabled);
    }
}

#[cfg(test)]
mod tests {
    use super::{bar_filled_px, elide_device_label, DEVICE_LABEL_MAX_CHARS, STARTUP_VOLUME_PRESETS};

    #[test]
    fn bar_zero_volume() {
        assert_eq!(bar_filled_px(0.0, 32), 0);
    }

    #[test]
    fn bar_full_volume() {
        assert_eq!(bar_filled_px(1.0, 32), 32);
    }

    #[test]
    fn bar_half_volume() {
        assert_eq!(bar_filled_px(0.5, 32), 16);
    }

    #[test]
    fn bar_over_one_clamped() {
        assert_eq!(bar_filled_px(2.0, 32), 32);
    }

    #[test]
    fn bar_negative_clamped() {
        assert_eq!(bar_filled_px(-0.5, 32), 0);
    }

    #[test]
    fn render_volume_icon_smoke() {
        assert!(super::render_volume_icon(0.0, false).is_ok());
        assert!(super::render_volume_icon(0.75, true).is_ok());
        assert!(super::render_volume_icon(1.0, false).is_ok());
    }

    #[test]
    fn render_base_icon_smoke() {
        assert!(super::render_base_icon().is_ok());
    }

    #[test]
    fn icon_size_is_32() {
        assert_eq!(super::ICON_SIZE, 32);
    }

    #[test]
    fn bar_height_fits_inside_icon_with_room_for_separator() {
        assert_eq!(super::BAR_HEIGHT, 6);
        assert!(super::BAR_HEIGHT + 1 < super::ICON_SIZE);
    }

    #[test]
    fn elide_keeps_short_names_verbatim() {
        assert_eq!(elide_device_label("Speakers"), "Speakers");
    }

    #[test]
    fn elide_keeps_names_at_the_limit_verbatim() {
        let name = "a".repeat(DEVICE_LABEL_MAX_CHARS);
        assert_eq!(elide_device_label(&name), name);
    }

    #[test]
    fn elide_truncates_long_names_to_the_limit() {
        let name = "a".repeat(DEVICE_LABEL_MAX_CHARS + 20);
        let out = elide_device_label(&name);
        assert_eq!(out.chars().count(), DEVICE_LABEL_MAX_CHARS);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn elide_counts_characters_not_bytes() {
        // A CJK name of exactly the limit must not be truncated.
        let name = "扬".repeat(DEVICE_LABEL_MAX_CHARS);
        assert_eq!(elide_device_label(&name), name);
    }

    #[test]
    fn startup_presets_are_descending_and_include_silence() {
        for w in STARTUP_VOLUME_PRESETS.windows(2) {
            assert!(w[0] > w[1]);
        }
        assert_eq!(STARTUP_VOLUME_PRESETS.last(), Some(&0));
    }

    #[test]
    fn startup_presets_stay_in_valid_range() {
        for p in STARTUP_VOLUME_PRESETS {
            assert!(p <= 100);
        }
    }
}
