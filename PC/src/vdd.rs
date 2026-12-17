//! Integration with the open-source Virtual Display Driver (MIT):
//! https://github.com/VirtualDrivers/Virtual-Display-Driver
//!
//! The driver exposes a named pipe (`\\.\pipe\MTTVirtualDisplayPipe`) that
//! accepts UTF-16 commands such as `SETDISPLAYCOUNT 1`. Unlike the Parsec VDD,
//! its monitors are persistent: they are created from `vdd_settings.xml` and
//! stay attached across application restarts and reconnects. There is no
//! keep-alive ping that can expire under load, and QDisplay never removes the
//! monitor at the end of a streaming session.

use crate::display::{self, DisplayInfo};
use anyhow::{bail, Context, Result};
use std::thread;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Pipes::{SetNamedPipeHandleState, PIPE_READMODE_MESSAGE};

pub const PIPE_PATH: &str = r"\\.\pipe\MTTVirtualDisplayPipe";
pub const SETTINGS_PATH: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";
pub const DOWNLOAD_URL: &str = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest";
pub const SETUP_SCRIPT: &str = r"Driver\install-driver.ps1";

struct Pipe {
    handle: HANDLE,
}

impl Pipe {
    fn open() -> Result<Self> {
        let path: Vec<u16> = PIPE_PATH
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut last_error = None;
        for _ in 0..10 {
            match unsafe {
                CreateFileW(
                    PCWSTR(path.as_ptr()),
                    0xC000_0000, // GENERIC_READ | GENERIC_WRITE
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    HANDLE::default(),
                )
            } {
                Ok(handle) => {
                    let mode = PIPE_READMODE_MESSAGE;
                    unsafe {
                        SetNamedPipeHandleState(handle, Some(&mode), None, None)
                            .context("could not switch the VDD pipe to message mode")?;
                    }
                    return Ok(Self { handle });
                }
                Err(error) => {
                    last_error = Some(error);
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
        Err(last_error
            .map(|error| anyhow::anyhow!("could not open {PIPE_PATH}: {error}"))
            .unwrap_or_else(|| anyhow::anyhow!("could not open {PIPE_PATH}")))
    }

    fn write_command(&self, command: &str) -> Result<()> {
        let mut units: Vec<u16> = command.encode_utf16().collect();
        units.push(0);
        let bytes = unsafe {
            std::slice::from_raw_parts(units.as_ptr() as *const u8, units.len() * 2)
        };
        let mut written = 0u32;
        unsafe {
            WriteFile(self.handle, Some(bytes), Some(&mut written), None)
                .with_context(|| format!("VDD pipe rejected command '{command}'"))?;
        }
        Ok(())
    }

    fn read_response(&self) -> Result<String> {
        let mut buffer = vec![0u8; 4096];
        let mut read = 0u32;
        unsafe {
            ReadFile(self.handle, Some(&mut buffer), Some(&mut read), None)
                .context("could not read the VDD pipe response")?;
        }
        buffer.truncate(read as usize);
        // The driver answers with narrow ASCII/UTF-8 text (for example "PONG").
        Ok(String::from_utf8_lossy(&buffer)
            .trim_matches(|c: char| c == '\0' || c.is_whitespace())
            .to_string())
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// True when the Virtual Display Driver control pipe exists.
pub fn driver_available() -> bool {
    Pipe::open().is_ok()
}

/// Send a fire-and-forget UTF-16 command to the driver.
pub fn send_command(command: &str) -> Result<()> {
    let pipe = Pipe::open().with_context(|| install_hint())?;
    pipe.write_command(command)
}

/// Round-trip heartbeat. Useful for diagnostics; QDisplay does not need it to
/// keep the monitor alive.
pub fn ping() -> Result<String> {
    let pipe = Pipe::open().with_context(|| install_hint())?;
    pipe.write_command("PING")?;
    pipe.read_response()
}

fn install_hint() -> String {
    format!(
        "Virtual Display Driver is not installed or not responding.\n\
         Click \"Install driver\" in the QDisplay window (one UAC prompt) or run:\n  \
         {SETUP_SCRIPT}\n\
         The signed open-source driver is bundled with QDisplay:\n  {DOWNLOAD_URL}"
    )
}

/// True when the driver is either running (control pipe reachable) or has an
/// active monitor in the desktop topology.
pub fn driver_installed() -> bool {
    if driver_available() {
        return true;
    }
    display::list_displays()
        .map(|(displays, _)| display::find_mtt_display(&displays).is_some())
        .unwrap_or(false)
}

fn extend_desktop() {
    let _ = std::process::Command::new("DisplaySwitch.exe")
        .arg("/extend")
        .status();
}

fn wait_for_mtt_display(attempts: usize) -> Option<DisplayInfo> {
    for _ in 0..attempts {
        thread::sleep(Duration::from_millis(250));
        if let Ok((displays, _)) = display::list_displays() {
            if let Some(found) = display::find_mtt_display(&displays) {
                return Some(found);
            }
        }
    }
    None
}

/// Find the persistent VDD monitor, creating it through the driver pipe when
/// `vdd_settings.xml` is currently set to zero monitors. A newly attached
/// virtual monitor is often detached from the desktop until Windows is told
/// to extend to it, so retry with `DisplaySwitch /extend` when needed.
pub fn ensure_display() -> Result<DisplayInfo> {
    let (displays, _) = display::list_displays()?;
    if let Some(found) = display::find_mtt_display(&displays) {
        return Ok(found);
    }

    if !driver_installed() {
        bail!("{}", install_hint());
    }

    // The monitor may already exist but Windows exposes no DXGI output for it
    // until the desktop is extended to it.
    extend_desktop();
    if let Some(found) = wait_for_mtt_display(12) {
        return Ok(found);
    }

    if !driver_available() {
        bail!("{}", install_hint());
    }

    println!("[vdd] No virtual monitor is active; asking Virtual Display Driver for one...");
    send_command("SETDISPLAYCOUNT 1").with_context(|| install_hint())?;

    // Give the driver a moment to reload, then make sure the monitor is part of
    // the desktop.
    thread::sleep(Duration::from_millis(1200));
    extend_desktop();
    if let Some(found) = wait_for_mtt_display(24) {
        println!(
            "[vdd] Virtual monitor ready: {} ({}x{} at {})",
            found.device_name,
            found.rect.width,
            found.rect.height,
            found.position_label()
        );
        return Ok(found);
    }

    // Another virtual driver (usually the proprietary Parsec adapter) may be
    // present. Make that explicit instead of silently using it.
    let (displays, _) = display::list_displays()?;
    if display::find_parsec_display(&displays).is_some() {
        bail!(
            "Virtual Display Driver is installed, but only the old Parsec adapter appeared. \
             QDisplay no longer uses Parsec. Run {SETUP_SCRIPT} as administrator to remove \
             it and give Virtual Display Driver one persistent monitor, then reboot or \
             disable the Parsec adapter."
        );
    }

    bail!(
        "Virtual Display Driver did not create a monitor. Run {SETUP_SCRIPT} as administrator \
         (or click \"Install driver\" in QDisplay) so the driver can load {SETTINGS_PATH} \
         with monitor count 1 and tablet resolutions."
    )
}

/// Ensure the persistent virtual monitor exists, is attached, and uses the
/// closest available mode for the tablet. The monitor is intentionally left in
/// place when the client disconnects, so reconnects are instant and Windows
/// does not reshuffle the desktop topology.
pub fn prepare(width: u32, height: u32, refresh: u32) -> Result<DisplayInfo> {
    let mut info = ensure_display()?;
    let requested_width = (width & !1).clamp(640, 7680);
    let requested_height = (height & !1).clamp(480, 7680);

    // Cap the virtual desktop to a pixel budget similar to a 1200x1920 tablet
    // (~2.4 MP). Very large tablets report sizes such as 2800x1840, 3200x2136
    // or 2560x1600 which multiply the pixels ddagrab captures and the stream
    // decodes for no visible gain once Quality scales the picture down.
    // Keep the tablet's aspect ratio when scaling the target down, then let
    // pick_mode choose the closest mode from the XML list.
    const MAX_VIRTUAL_PIXELS: u64 = 2_400_000;
    let requested_pixels = requested_width as u64 * requested_height as u64;
    let mut target_width = requested_width;
    let mut target_height = requested_height;
    if requested_pixels > MAX_VIRTUAL_PIXELS {
        let factor = (MAX_VIRTUAL_PIXELS as f64 / requested_pixels as f64).sqrt();
        target_width = ((requested_width as f64 * factor).round() as u32).max(640) & !1;
        target_height = ((requested_height as f64 * factor).round() as u32).max(480) & !1;
        println!(
            "[vdd] Capping large display {}x{} to {}x{} for smooth capture/encode",
            requested_width, requested_height, target_width, target_height
        );
    }

    // An unattached IddCx monitor cannot be captured. Extend the desktop only
    // in this case; a healthy persistent monitor never triggers DisplaySwitch.
    if !info.attached || info.rect.width <= 0 || info.rect.height <= 0 {
        println!("[vdd] Virtual monitor is not attached; extending the desktop...");
        extend_desktop();
        thread::sleep(Duration::from_millis(1500));
        if let Ok((displays, _)) = display::list_displays() {
            if let Some(updated) = displays
                .iter()
                .find(|candidate| candidate.device_name == info.device_name)
                .cloned()
            {
                info = updated;
            }
        }
    }

    let modes = display::list_modes(&info.device_name);
    if modes.is_empty() {
        eprintln!(
            "[vdd] Windows exposed no modes for {}; using its current mode.",
            info.device_name
        );
    } else {
        let chosen = display::pick_mode(&modes, target_width, target_height, refresh)
            .context("Virtual Display Driver exposed an empty mode list")?;
        // Compare against the real current mode, including refresh rate. The
        // previous check compared the chosen refresh with the requested target
        // (which may not be a supported rate), so it re-applied the mode and
        // reshuffled the desktop on every reconnect.
        let current = display::current_mode(&info.device_name);
        let needs_change = match current {
            Some(current) => {
                current.width != chosen.width
                    || current.height != chosen.height
                    || (chosen.refresh != 0 && current.refresh != chosen.refresh)
            }
            None => {
                chosen.width != info.rect.width as u32
                    || chosen.height != info.rect.height as u32
            }
        };
        if needs_change {
            println!(
                "[vdd] Applying {}x{}@{} (tablet requested {}x{}@{})",
                chosen.width, chosen.height, chosen.refresh, target_width, target_height, refresh
            );
            let primary = display::primary_display(
                &display::list_displays().map(|(displays, _)| displays).unwrap_or_default(),
            );
            let (x, y) = primary
                .as_ref()
                .map(|primary| {
                    (
                        primary.rect.left + primary.rect.width,
                        primary.rect.top + (primary.rect.height - chosen.height as i32) / 2,
                    )
                })
                .unwrap_or((0, 0));
            match display::apply_mode(&info.device_name, chosen, x, y, 0) {
                Ok(()) => {
                    // Wait for Windows and DXGI to publish the new geometry.
                    for _ in 0..40 {
                        thread::sleep(Duration::from_millis(100));
                        if let Ok((displays, _)) = display::list_displays() {
                            if let Some(updated) = displays
                                .iter()
                                .find(|candidate| candidate.device_name == info.device_name)
                            {
                                info = updated.clone();
                                if info.rect.width == chosen.width as i32
                                    && info.rect.height == chosen.height as i32
                                {
                                    break;
                                }
                            }
                        }
                    }
                }
                Err(error) => {
                    eprintln!("[vdd] Could not apply the preferred mode: {error:#}");
                    eprintln!(
                        "[vdd] Using the current {}x{} mode. Run {SETUP_SCRIPT} as administrator \
                         to add tablet-friendly resolutions.",
                        info.rect.width, info.rect.height
                    );
                }
            }
        }
    }

    if !info.attached || info.rect.width <= 0 || info.rect.height <= 0 {
        bail!(
            "The virtual display did not attach to the desktop. Run {SETUP_SCRIPT} as \
             administrator, reboot, then try again."
        );
    }

    // Refresh the DXGI index after any mode change so ddagrab targets the
    // right output.
    if let Ok((displays, _)) = display::list_displays() {
        if let Some(updated) = displays
            .iter()
            .find(|candidate| candidate.device_name == info.device_name && candidate.attached)
        {
            info = updated.clone();
        }
    }

    thread::sleep(Duration::from_millis(300));
    Ok(info)
}

/// Diagnostic: list the modes the driver currently advertises.
pub fn describe() -> Result<()> {
    let info = ensure_display()?;
    println!(
        "[vdd] {} ({}) adapter={} id={} attached={} {}x{} at {}",
        info.device_name,
        info.device_string,
        info.adapter,
        info.device_id,
        info.attached,
        info.rect.width,
        info.rect.height,
        info.position_label()
    );
    if driver_available() {
        match ping() {
            Ok(response) => println!("[vdd] pipe PING -> {response}"),
            Err(error) => println!("[vdd] pipe PING failed: {error:#}"),
        }
    }
    let modes = display::list_modes(&info.device_name);
    println!("[vdd] {} modes:", modes.len());
    for mode in modes.iter().take(40) {
        println!(
            "  {}x{}@{}",
            mode.width, mode.height, mode.refresh
        );
    }
    if modes.len() > 40 {
        println!("  ... and {} more", modes.len() - 40);
    }
    Ok(())
}
