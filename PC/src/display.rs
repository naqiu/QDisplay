use anyhow::{bail, Context, Result};
use std::mem::size_of;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_UPDATEREGISTRY,
    DEVMODEW, DISPLAY_DEVICEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY,
    DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION,
    ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
};

const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 0x0000_0001;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug)]
pub struct DisplayInfo {
    /// Global DXGI output index. This is the value passed to ddagrab's
    /// output_idx.
    pub index: usize,
    pub adapter: String,
    pub device_name: String,
    /// PnP device id, for example `ROOT\MTTVDD\0000`.
    pub device_id: String,
    /// Adapter description reported by `EnumDisplayDevicesW`.
    pub device_string: String,
    pub rect: ScreenRect,
    pub primary: bool,
    pub attached: bool,
}

impl DisplayInfo {
    pub fn size_label(&self) -> String {
        format!("{}x{}", self.rect.width, self.rect.height)
    }

    pub fn position_label(&self) -> String {
        format!("{},{}", self.rect.left, self.rect.top)
    }

    /// True for the open-source Virtual Display Driver from
    /// https://github.com/VirtualDrivers/Virtual-Display-Driver.
    pub fn is_mtt_vdd(&self) -> bool {
        let haystack = format!(
            "{} {} {}",
            self.adapter, self.device_id, self.device_string
        )
        .to_lowercase();
        haystack.contains("mttvdd")
            || haystack.contains("virtual display driver")
            || (haystack.contains("virtual")
                && haystack.contains("display")
                && !haystack.contains("parsec"))
    }

    /// True for the proprietary Parsec virtual display adapter. QDisplay no
    /// longer uses it, but users may still have it installed.
    pub fn is_parsec_vdd(&self) -> bool {
        let haystack = format!(
            "{} {} {}",
            self.adapter, self.device_id, self.device_string
        )
        .to_lowercase();
        haystack.contains("parsec")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn query_display_device(device_name: &str) -> (String, String) {
    let mut ids: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();

    // Adapter entry: its DeviceID is the PnP instance id (for example
    // `ROOT\MTTVDD\0000`) and its DeviceString is the adapter description.
    for adapter_index in 0..64u32 {
        let mut adapter = unsafe { std::mem::zeroed::<DISPLAY_DEVICEW>() };
        adapter.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        let ok = unsafe {
            EnumDisplayDevicesW(
                PCWSTR::null(),
                adapter_index,
                &mut adapter,
                0,
            )
        };
        if !ok.as_bool() {
            break;
        }
        let adapter_name = wide_to_string(&adapter.DeviceName);
        if adapter_name.eq_ignore_ascii_case(device_name) {
            ids.push(wide_to_string(&adapter.DeviceID));
            names.push(wide_to_string(&adapter.DeviceString));
            break;
        }
    }

    // Child monitor entry (what Windows shows as the monitor on that output).
    let name: Vec<u16> = device_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    for monitor_index in 0..8u32 {
        let mut device = unsafe { std::mem::zeroed::<DISPLAY_DEVICEW>() };
        device.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        let ok = unsafe {
            EnumDisplayDevicesW(
                PCWSTR(name.as_ptr()),
                monitor_index,
                &mut device,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        };
        if !ok.as_bool() {
            break;
        }
        ids.push(wide_to_string(&device.DeviceID));
        names.push(wide_to_string(&device.DeviceString));
    }

    (ids.join(" "), names.join(" "))
}

/// Enumerate every DXGI output on every adapter. Unattached outputs are kept
/// in the list because ddagrab still numbers them; they are simply not eligible
/// for automatic selection.
pub fn list_displays() -> Result<(Vec<DisplayInfo>, Vec<String>)> {
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.context("CreateDXGIFactory1 failed")?;

    let mut displays = Vec::new();
    let mut adapters = Vec::new();
    let mut index = 0usize;

    for adapter_index in 0..16u32 {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            Err(_) => break,
        };
        let adapter_name = unsafe { adapter.GetDesc1() }
            .map(|desc| wide_to_string(&desc.Description))
            .unwrap_or_else(|_| format!("Adapter {adapter_index}"));
        adapters.push(adapter_name.clone());

        for output_index in 0..16u32 {
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(_) => break,
            };
            let desc = match unsafe { output.GetDesc() } {
                Ok(desc) => desc,
                Err(_) => continue,
            };
            let rect = desc.DesktopCoordinates;
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            let device_name = wide_to_string(&desc.DeviceName);
            let (device_id, device_string) = query_display_device(&device_name);
            let attached = desc.AttachedToDesktop.as_bool();
            displays.push(DisplayInfo {
                index,
                adapter: adapter_name.clone(),
                device_name,
                device_id,
                device_string,
                rect: ScreenRect {
                    left: rect.left,
                    top: rect.top,
                    width,
                    height,
                },
                primary: rect.left == 0 && rect.top == 0,
                attached,
            });
            index += 1;
        }
    }

    Ok((displays, adapters))
}

pub fn select_display(displays: &[DisplayInfo], requested: Option<usize>) -> Result<DisplayInfo> {
    if displays.is_empty() {
        anyhow::bail!("No DXGI displays were found.");
    }

    if let Some(index) = requested {
        if let Some(display) = displays.iter().find(|d| d.index == index) {
            if !display.attached {
                anyhow::bail!(
                    "Display {} is not attached to the desktop. Choose an active output.",
                    index
                );
            }
            return Ok(display.clone());
        }
        anyhow::bail!("Display index {index} does not exist. Use --list to see available outputs.");
    }

    if let Some(display) = displays
        .iter()
        .filter(|d| d.attached && !d.primary && d.rect.width > 0 && d.rect.height > 0)
        .max_by_key(|d| (d.rect.width as i64) * (d.rect.height as i64))
    {
        return Ok(display.clone());
    }

    displays
        .iter()
        .find(|d| d.attached && d.primary && d.rect.width > 0 && d.rect.height > 0)
        .cloned()
        .context("No active display to capture.")
}

/// Find the persistent Virtual Display Driver monitor, attached or not.
/// When several VDD monitors exist, prefer the attached one with the largest
/// area so a stale detached output cannot win.
pub fn find_mtt_display(displays: &[DisplayInfo]) -> Option<DisplayInfo> {
    displays
        .iter()
        .filter(|display| display.is_mtt_vdd())
        .max_by_key(|display| {
            (
                display.attached,
                (display.rect.width as i64).max(0) * (display.rect.height as i64).max(0),
            )
        })
        .cloned()
}

pub fn find_parsec_display(displays: &[DisplayInfo]) -> Option<DisplayInfo> {
    displays
        .iter()
        .filter(|display| display.is_parsec_vdd())
        .max_by_key(|display| {
            (
                display.attached,
                (display.rect.width as i64).max(0) * (display.rect.height as i64).max(0),
            )
        })
        .cloned()
}

pub fn primary_display(displays: &[DisplayInfo]) -> Option<DisplayInfo> {
    displays
        .iter()
        .find(|display| display.primary && display.attached)
        .cloned()
}

/// The mode Windows is currently using for one output.
pub fn current_mode(device_name: &str) -> Option<DisplayMode> {
    let name: Vec<u16> = device_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut mode = DEVMODEW::default();
    mode.dmSize = size_of::<DEVMODEW>() as u16;
    let ok = unsafe {
        EnumDisplaySettingsW(
            PCWSTR(name.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
    };
    if !ok.as_bool() || mode.dmPelsWidth == 0 || mode.dmPelsHeight == 0 {
        return None;
    }
    Some(DisplayMode {
        width: mode.dmPelsWidth,
        height: mode.dmPelsHeight,
        refresh: mode.dmDisplayFrequency,
    })
}

/// Enumerate every mode Windows exposes for one output.
pub fn list_modes(device_name: &str) -> Vec<DisplayMode> {
    let name: Vec<u16> = device_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut modes = Vec::new();
    for index in 0..4096u32 {
        let mut mode = DEVMODEW::default();
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        let ok = unsafe {
            EnumDisplaySettingsW(
                PCWSTR(name.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(index),
                &mut mode,
            )
        };
        if !ok.as_bool() {
            break;
        }
        if mode.dmPelsWidth < 320
            || mode.dmPelsHeight < 240
            || mode.dmBitsPerPel < 24
            || mode.dmDisplayFrequency < 20
        {
            continue;
        }
        let candidate = DisplayMode {
            width: mode.dmPelsWidth,
            height: mode.dmPelsHeight,
            refresh: mode.dmDisplayFrequency,
        };
        if !modes.contains(&candidate) {
            modes.push(candidate);
        }
    }
    modes
}

/// Pick the mode closest to the tablet's panel. Exact size wins; otherwise the
/// same aspect ratio with the nearest area, then the nearest area overall.
pub fn pick_mode(modes: &[DisplayMode], width: u32, height: u32, refresh: u32) -> Option<DisplayMode> {
    if modes.is_empty() {
        return None;
    }
    let target_area = width as i64 * height as i64;
    let target_aspect = width as f64 / height.max(1) as f64;

    let mut exact: Vec<DisplayMode> = modes
        .iter()
        .copied()
        .filter(|mode| mode.width == width && mode.height == height)
        .collect();
    exact.sort_by_key(|mode| (mode.refresh as i64 - refresh as i64).abs());
    if let Some(mode) = exact.first() {
        return Some(*mode);
    }

    let mut same_aspect: Vec<DisplayMode> = modes
        .iter()
        .copied()
        .filter(|mode| {
            let aspect = mode.width as f64 / mode.height.max(1) as f64;
            (aspect - target_aspect).abs() <= target_aspect * 0.02
        })
        .collect();
    same_aspect.sort_by_key(|mode| {
        (
            ((mode.width as i64 * mode.height as i64) - target_area).abs(),
            (mode.refresh as i64 - refresh as i64).abs(),
        )
    });
    if let Some(mode) = same_aspect.first() {
        return Some(*mode);
    }

    modes.iter().copied().min_by_key(|mode| {
        (
            ((mode.width as i64 * mode.height as i64) - target_area).abs(),
            (mode.refresh as i64 - refresh as i64).abs(),
        )
    })
}

/// Apply a mode and place the output immediately to the right of the primary
/// display. `CDS_UPDATEREGISTRY` makes the choice survive a reboot.
/// Move visible top-level windows that sit on the virtual display back onto
/// the primary display. Used when the server stops/exits so windows do not
/// remain stranded on a virtual screen nobody is viewing any more.
pub fn rescue_windows_from_vdd() -> usize {
    use windows::Win32::Foundation::{BOOL, LPARAM, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, IsZoomed, SetWindowPos, ShowWindow, HWND_TOP, SWP_NOACTIVATE,
        SWP_NOZORDER, SW_MAXIMIZE, SW_RESTORE,
    };

    struct Context {
        vdd: ScreenRect,
        primary: ScreenRect,
        current_pid: u32,
        moved: usize,
    }

    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Context);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        // Skip untitled helper/tool windows.
        if GetWindowTextLengthW(hwnd) == 0 {
            return BOOL(1);
        }
        // Only visible windows of other apps, but also our own hidden main
        // window (QDisplay Host): if it was left on the virtual display it
        // would otherwise be unreachable until QDisplay is stopped again.
        if !IsWindowVisible(hwnd).as_bool() && pid != ctx.current_pid {
            return BOOL(1);
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return BOOL(1);
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 40 || height <= 40 {
            return BOOL(1);
        }
        let cx = rect.left + width / 2;
        let cy = rect.top + height / 2;
        let on_vdd = cx >= ctx.vdd.left
            && cx < ctx.vdd.left + ctx.vdd.width
            && cy >= ctx.vdd.top
            && cy < ctx.vdd.top + ctx.vdd.height;
        if !on_vdd {
            return BOOL(1);
        }
        let was_maximized = IsZoomed(hwnd).as_bool();
        if was_maximized {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let offset = (ctx.moved as i32 % 8) * 32;
        let x = ctx.primary.left + 32 + offset;
        let y = ctx.primary.top + 32 + offset;
        let new_w = width.min((ctx.primary.width - offset - 16).max(240));
        let new_h = height.min((ctx.primary.height - offset - 16).max(160));
        let _ = SetWindowPos(
            hwnd,
            HWND_TOP,
            x,
            y,
            new_w,
            new_h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if was_maximized {
            let _ = ShowWindow(hwnd, SW_MAXIMIZE);
        }
        ctx.moved += 1;
        BOOL(1)
    }

    let Ok((displays, _)) = list_displays() else {
        return 0;
    };
    let Some(vdd) = find_mtt_display(&displays) else {
        return 0;
    };
    if !vdd.attached || vdd.rect.width <= 0 || vdd.rect.height <= 0 {
        return 0;
    }
    let Some(primary) = primary_display(&displays) else {
        return 0;
    };
    if vdd.device_name == primary.device_name {
        return 0;
    }
    let mut ctx = Context {
        vdd: vdd.rect,
        primary: primary.rect,
        current_pid: std::process::id(),
        moved: 0,
    };
    unsafe {
        let _ = EnumWindows(
            Some(callback),
            LPARAM(&mut ctx as *mut Context as isize),
        );
    }
    ctx.moved
}

pub fn apply_mode(
    device_name: &str,
    mode: DisplayMode,
    x: i32,
    y: i32,
    orientation: u32,
) -> Result<()> {
    let name: Vec<u16> = device_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut devmode = DEVMODEW::default();
    devmode.dmSize = size_of::<DEVMODEW>() as u16;

    unsafe {
        let _ = EnumDisplaySettingsW(
            PCWSTR(name.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut devmode,
        );
        devmode.dmFields =
            DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_POSITION;
        if orientation != 0 {
            devmode.dmFields |= DM_DISPLAYORIENTATION;
        }
        devmode.dmPelsWidth = mode.width;
        devmode.dmPelsHeight = mode.height;
        devmode.dmDisplayFrequency = mode.refresh;
        devmode.dmBitsPerPel = 32;
        devmode.Anonymous1.Anonymous2.dmPosition = POINTL { x, y };
        devmode.Anonymous1.Anonymous2.dmDisplayOrientation =
            windows::Win32::Graphics::Gdi::DEVMODE_DISPLAY_ORIENTATION(orientation);
    }

    let result = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(name.as_ptr()),
            Some(&devmode),
            HWND::default(),
            CDS_UPDATEREGISTRY,
            None,
        )
    };
    if result != DISP_CHANGE_SUCCESSFUL {
        bail!(
            "ChangeDisplaySettingsExW({device_name}, {}x{}@{}) returned {}",
            mode.width,
            mode.height,
            mode.refresh,
            result.0
        );
    }
    Ok(())
}
