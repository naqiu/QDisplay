#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use native_windows_derive as nwd;
use native_windows_gui as nwg;
use nwd::NwgUi;
use nwg::NativeUi;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DEFAULT_PORT: u16 = 52380;

/// Register or remove the tray app in the current user's Run key so the
/// server comes up with Windows (and therefore also after a reboot) without
/// needing administrator rights. Uses the registry API directly instead of
/// spawning reg.exe, which can be slow on some machines and used to block the
/// UI thread during startup.
fn sync_windows_startup(enabled: bool) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let value_name: Vec<u16> = "QDisplayTray"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        ) != ERROR_SUCCESS
        {
            return;
        }
        if enabled {
            if let Ok(exe) = std::env::current_exe() {
                // --startup: launched by Windows at logon, stay hidden in the tray.
                let text = format!("\"{}\" --startup", exe.display());
                let data: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
                let _ = RegSetValueExW(
                    key,
                    PCWSTR(value_name.as_ptr()),
                    0,
                    REG_SZ,
                    Some(bytes),
                );
            }
        } else {
            let _ = RegDeleteValueW(key, PCWSTR(value_name.as_ptr()));
        }
        let _ = RegCloseKey(key);
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct Config {
    mode: u8,
    fps: u32,
    quality: u8,
    bitrate: u32,
    usb: bool,
    auto_start: bool,
    port: u16,
    pin: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: 0,
            fps: 60,
            quality: 1,
            bitrate: 8,
            usb: true,
            port: DEFAULT_PORT,
            pin: String::new(),
            // Start with Windows is opt-in; unchecked by default.
            auto_start: false,
        }
    }
}

impl Config {
    fn load() -> Self {
        let path = config_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(config) = serde_json::from_str::<Config>(&text) {
                return config;
            }
        }
        Self::default()
    }

    fn save(&self) {
        let path = config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, text);
        }
    }
}

fn app_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("QDisplay");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn config_path() -> PathBuf {
    app_dir().join("config.json")
}

fn log_path() -> PathBuf {
    app_dir().join("host.log")
}

fn host_path() -> PathBuf {
    // The server runs from this same QDisplay.exe with `--host`.
    std::env::current_exe().unwrap_or_default()
}

#[derive(Default, NwgUi)]
pub struct QDisplayTray {
    // Created hidden (no VISIBLE flag): the window icon must be applied before
    // the window is first shown, otherwise Windows creates the taskbar button
    // with the default generic icon until the window is opened a second time.
    // Fixed-size window: caption + minimize + close only (no resize frame and
    // no maximize button), so the layout cannot be stretched or squashed.
    #[nwg_control(size: (580, 600), position: (380, 120), title: "QDisplay Host", icon: Some(&data.icon), flags: "WINDOW|MINIMIZE_BOX")]
    #[nwg_events(
        OnWindowClose: [QDisplayTray::hide_window(SELF, EVT_DATA)],
        OnInit: [QDisplayTray::init]
    )]
    window: nwg::Window,

    #[nwg_resource(source_bin: Some(&include_bytes!("../assets/qdisplay.ico")[..]))]
    icon: nwg::Icon,

    #[nwg_control(parent: window, icon: Some(&data.icon), tip: Some("QDisplay Host"))]
    #[nwg_events(
        OnContextMenu: [QDisplayTray::show_tray_menu],
        MousePressLeftUp: [QDisplayTray::show_window]
    )]
    tray: nwg::TrayNotification,

    #[nwg_control(parent: window, popup: true)]
    tray_menu: nwg::Menu,

    #[nwg_control(parent: tray_menu, text: "Open settings")]
    #[nwg_events(OnMenuItemSelected: [QDisplayTray::show_window])]
    tray_open: nwg::MenuItem,

    #[nwg_control(parent: tray_menu, text: "Start server")]
    #[nwg_events(OnMenuItemSelected: [QDisplayTray::start_server])]
    tray_start: nwg::MenuItem,

    #[nwg_control(parent: tray_menu, text: "Stop server")]
    #[nwg_events(OnMenuItemSelected: [QDisplayTray::stop_server])]
    tray_stop: nwg::MenuItem,

    #[nwg_control(parent: tray_menu)]
    tray_separator: nwg::MenuSeparator,

    #[nwg_control(parent: tray_menu, text: "Exit")]
    #[nwg_events(OnMenuItemSelected: [QDisplayTray::exit])]
    tray_exit: nwg::MenuItem,

    #[nwg_layout(parent: window, spacing: 6, min_size: [560, 560])]
    grid: nwg::GridLayout,

    #[nwg_control(text: "Screen mode")]
    #[nwg_layout_item(layout: grid, row: 0, col: 0)]
    mode_label: nwg::Label,

    #[nwg_control]
    #[nwg_layout_item(layout: grid, row: 0, col: 1, col_span: 3)]
    mode_combo: nwg::ComboBox<String>,

    #[nwg_control(text: "FPS")]
    #[nwg_layout_item(layout: grid, row: 1, col: 0)]
    fps_label: nwg::Label,

    #[nwg_control]
    #[nwg_layout_item(layout: grid, row: 1, col: 1)]
    fps_combo: nwg::ComboBox<String>,

    #[nwg_control(text: "Quality")]
    #[nwg_layout_item(layout: grid, row: 1, col: 2)]
    quality_label: nwg::Label,

    #[nwg_control]
    #[nwg_layout_item(layout: grid, row: 1, col: 3)]
    quality_combo: nwg::ComboBox<String>,

    #[nwg_control(text: "Bitrate (Mb/s)")]
    #[nwg_layout_item(layout: grid, row: 2, col: 0)]
    bitrate_label: nwg::Label,
    #[nwg_control]
    #[nwg_layout_item(layout: grid, row: 2, col: 1)]
    bitrate_combo: nwg::ComboBox<String>,

    #[nwg_control(text: "Port")]
    #[nwg_layout_item(layout: grid, row: 2, col: 2)]
    port_label: nwg::Label,

    #[nwg_control(text: "52380")]
    #[nwg_layout_item(layout: grid, row: 2, col: 3)]
    port_input: nwg::TextInput,

    #[nwg_control(text: "USB (adb reverse)")]
    #[nwg_layout_item(layout: grid, row: 3, col: 0, col_span: 2)]
    usb_check: nwg::CheckBox,

    #[nwg_control(text: "Start with Windows")]
    #[nwg_layout_item(layout: grid, row: 3, col: 2, col_span: 2)]
    autostart_check: nwg::CheckBox,

    #[nwg_control(text: "PIN (optional)")]
    #[nwg_layout_item(layout: grid, row: 4, col: 0)]
    pin_label: nwg::Label,

    #[nwg_control]
    #[nwg_layout_item(layout: grid, row: 4, col: 1, col_span: 3)]
    pin_input: nwg::TextInput,

    #[nwg_control(text: "Start")]
    #[nwg_layout_item(layout: grid, row: 5, col: 0)]
    #[nwg_events(OnButtonClick: [QDisplayTray::start_server])]
    start_button: nwg::Button,

    #[nwg_control(text: "Stop")]
    #[nwg_layout_item(layout: grid, row: 5, col: 1)]
    #[nwg_events(OnButtonClick: [QDisplayTray::stop_server])]
    stop_button: nwg::Button,

    #[nwg_control(text: "Log")]
    #[nwg_layout_item(layout: grid, row: 5, col: 2)]
    #[nwg_events(OnButtonClick: [QDisplayTray::open_log])]
    log_button: nwg::Button,

    #[nwg_control(text: "Exit")]
    #[nwg_layout_item(layout: grid, row: 5, col: 3)]
    #[nwg_events(OnButtonClick: [QDisplayTray::exit])]
    exit_button: nwg::Button,

    #[nwg_control(text: "Install virtual display driver")]
    #[nwg_layout_item(layout: grid, row: 6, col: 0, col_span: 4)]
    #[nwg_events(OnButtonClick: [QDisplayTray::install_driver])]
    install_button: nwg::Button,

    #[nwg_control(readonly: true)]
    #[nwg_layout_item(layout: grid, row: 7, col: 0, col_span: 4, row_span: 3)]
    status: nwg::TextBox,

    #[nwg_control(text: "Close = hide to tray. Right-click tray icon for menu.")]
    #[nwg_layout_item(layout: grid, row: 10, col: 0, col_span: 4)]
    hint: nwg::Label,

    #[nwg_control]
    #[nwg_events(OnNotice: [QDisplayTray::on_install_notice])]
    install_notice: nwg::Notice,

    #[nwg_control]
    #[nwg_events(OnNotice: [QDisplayTray::on_watch_notice])]
    watch_notice: nwg::Notice,

    start_hidden: bool,
    child: RefCell<Option<Child>>,
    install_receiver: RefCell<Option<Receiver<Result<String, String>>>>,
    installing: Cell<bool>,
    user_stopped: Cell<bool>,
    host_started_at: RefCell<Option<std::time::Instant>>,
    host_fail_streak: Cell<u32>,
}

impl QDisplayTray {
    fn init(&self) {
        use nwg::CheckBoxState;

        self.apply_window_icon();
        self.mode_combo.set_collection(vec![
            "Extended virtual display (Virtual Display Driver)".to_string(),
            "Mirror primary display".to_string(),
        ]);
        self.fps_combo.set_collection(vec![
            "15".to_string(),
            "24".to_string(),
            "30".to_string(),
            "60".to_string(),
        ]);
        self.quality_combo.set_collection(vec![
            "Low".to_string(),
            "Medium".to_string(),
            "High".to_string(),
        ]);
        self.bitrate_combo.set_collection(vec![
            "4".to_string(),
            "6".to_string(),
            "8".to_string(),
            "12".to_string(),
            "20".to_string(),
        ]);

        let config = Config::load();
        self.mode_combo.set_selection(Some(config.mode.min(1) as usize));
        self.fps_combo
            .set_selection(Some(fps_index(config.fps)));
        self.quality_combo
            .set_selection(Some(config.quality.min(2) as usize));
        self.bitrate_combo
            .set_selection(Some(bitrate_index(config.bitrate)));
        self.port_input.set_text(&config.port.to_string());
        self.pin_input.set_text(&config.pin);
        self.usb_check.set_check_state(if config.usb {
            CheckBoxState::Checked
        } else {
            CheckBoxState::Unchecked
        });
        self.autostart_check.set_check_state(if config.auto_start {
            CheckBoxState::Checked
        } else {
            CheckBoxState::Unchecked
        });

        sync_windows_startup(config.auto_start);
        self.user_stopped.set(true);
        self.installing.set(false);
        let driver_ok = self.refresh_driver_state();
        let ready = if driver_ok {
            "Ready. Start the server, then connect from the tablet."
        } else {
            "Virtual Display Driver is not installed yet.\nClick \"Install virtual display driver\" (one administrator prompt) and QDisplay will do the rest."
        };
        self.set_status(ready);
        let _ = self.tray.show(
            "QDisplay is running in the system tray.",
            Some("QDisplay"),
            Some(nwg::TrayNotificationFlags::INFO_ICON),
            None,
        );
        // Show the window only now that every control and value is populated
        // and the QDisplay icon is already applied: no partial UI flash and the
        // very first taskbar button gets the right icon. When launched by
        // Windows at logon (--startup), stay hidden in the tray.
        if !self.start_hidden {
            self.window.set_visible(true);
        }
        // Opening QDisplay always starts the server when the display mode is
        // usable; "Start with Windows" only controls launching in the tray at
        // Windows logon.
        if config.mode != 0 || driver_ok {
            self.start_server();
        }
    }

    /// Update the installer button for the current driver state and report
    /// whether the virtual display driver is available.
    fn refresh_driver_state(&self) -> bool {
        let installed = qdisplay_host::vdd::driver_installed();
        if !self.installing.get() {
            self.install_button.set_enabled(true);
            self.install_button.set_text(if installed {
                "Reinstall / repair virtual display driver"
            } else {
                "Install virtual display driver (one click)"
            });
        }
        installed
    }

    fn installer_path() -> Option<PathBuf> {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(PathBuf::from))?;
        let candidates = [
            exe_dir.join("Driver").join("install-driver.ps1"),
            exe_dir.join("..").join("Driver").join("install-driver.ps1"),
            exe_dir.join("scripts").join("install-driver.ps1"),
            exe_dir.join("..").join("PC").join("scripts").join("install-driver.ps1"),
            exe_dir.join("..").join("assets").join("driver").join("install-driver.ps1"),
        ];
        candidates
            .into_iter()
            .find(|path| path.is_file())
            .map(|path| path.canonicalize().unwrap_or(path))
    }

    fn on_watch_notice(&self) {
        // Event-driven: posted by the waiter thread when the host's process
        // handle is signalled (no periodic polling timer).
        let mut exit_code = None;
        {
            let mut guard = self.child.borrow_mut();
            if let Some(child) = guard.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    exit_code = Some(status.code().unwrap_or(-1));
                }
            }
            if exit_code.is_some() {
                *guard = None;
            }
        }
        // Only probe the driver pipe when there is something to handle; an
        // idle tray app should not open the driver pipe every wake-up.
        let driver_ok = if exit_code.is_some() {
            self.refresh_driver_state()
        } else {
            true
        };
        if let Some(code) = exit_code {
            if !self.user_stopped.get() && !self.installing.get() {
                let virtual_mode = self.mode_combo.selection() == Some(0);
                if !virtual_mode || driver_ok {
                    // Never loop-restart a server that keeps dying right
                    // after launch (port conflict, missing files, etc.).
                    let uptime = self
                        .host_started_at
                        .borrow()
                        .map(|started| started.elapsed())
                        .unwrap_or_default();
                    if uptime < std::time::Duration::from_secs(10) {
                        let streak = self.host_fail_streak.get().saturating_add(1);
                        self.host_fail_streak.set(streak);
                        if streak >= 3 {
                            self.user_stopped.set(true);
                            self.set_status(&format!(
                                "Server exited right after starting 3 times (code {code}). Automatic restart paused; check Log, fix the issue, then press Start."
                            ));
                        } else {
                            self.set_status(&format!(
                                "Server exited unexpectedly (code {code}). Restarting ({streak}/3)..."
                            ));
                            self.start_server();
                        }
                    } else {
                        self.host_fail_streak.set(0);
                        self.set_status(&format!(
                            "Server stopped unexpectedly (code {code}). Restarting automatically..."
                        ));
                        self.start_server();
                    }
                }
            }
        }
    }

    fn install_driver(&self) {
        if self.installing.get() {
            return;
        }
        let Some(script) = Self::installer_path() else {
            self.set_status(
                "The driver installer (Driver\\install-driver.ps1) was not found next to QDisplay.",
            );
            nwg::modal_error_message(
                &self.window,
                "QDisplay",
                "The driver installer files were not found. Keep the Driver folder next to QDisplay.",
            );
            return;
        };

        // Stop the host while the display driver is being replaced.
        if let Some(mut child) = self.child.borrow_mut().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.installing.set(true);
        self.install_button.set_enabled(false);
        self.set_status(
            "Installing Virtual Display Driver...\nApprove the Windows administrator prompt (UAC). This takes about 10-20 seconds.",
        );
        let (sender, receiver) = mpsc::channel::<Result<String, String>>();
        *self.install_receiver.borrow_mut() = Some(receiver);
        let notice = self.install_notice.sender();
        std::thread::spawn(move || {
            let result = run_driver_installer(&script);
            let _ = sender.send(result);
            notice.notice();
        });
    }

    fn on_install_notice(&self) {
        let result = self
            .install_receiver
            .borrow_mut()
            .take()
            .and_then(|receiver| receiver.try_recv().ok());
        let Some(result) = result else {
            return;
        };
        self.installing.set(false);
        self.refresh_driver_state();
        match result {
            Ok(message) => {
                if qdisplay_host::vdd::driver_installed() {
                    self.set_status(&format!(
                        "Virtual Display Driver is installed.\n{message}\nStarting the server..."
                    ));
                    self.start_server();
                } else {
                    let text = format!(
                        "The installer finished, but the driver is not responding yet.\n{message}\nA Windows restart may be needed. Details: %LOCALAPPDATA%\\QDisplay\\install-driver.log"
                    );
                    self.set_status(&text);
                    nwg::modal_error_message(&self.window, "QDisplay", &text);
                }
            }
            Err(message) => {
                let text = format!("Driver installation did not complete.\n{message}");
                self.set_status(&text);
                nwg::modal_error_message(&self.window, "QDisplay", &text);
            }
        }
    }

    fn hide_window(&self, event: &nwg::EventData) {
        if let nwg::EventData::OnWindowClose(close) = event {
            close.close(false);
        }
        self.window.set_visible(false);
        self.save_config();
    }

    fn show_window(&self) {
        self.apply_window_icon();
        self.window.set_visible(true);
        self.window.set_focus();
        self.window.restore();
    }

    /// native-windows-gui registers its window class with the stock
    /// IDI_APPLICATION icon and only assigns the *small* window icon. Windows
    /// draws the taskbar button from the big icon and falls back to the class
    /// icon, which is why the button used to show a generic window glyph.
    fn apply_window_icon(&self) {
        #[link(name = "user32")]
        extern "system" {
            fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
            fn SetClassLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
        }

        const WM_SETICON: u32 = 0x0080;
        const ICON_BIG: usize = 1;
        const ICON_SMALL2: usize = 2;
        const GCLP_HICON: i32 = -14;
        const GCLP_HICONSM: i32 = -34;

        if self.icon.handle.is_null() {
            return;
        }
        if let Some(hwnd) = self.window.handle.hwnd() {
            let hwnd = hwnd as isize;
            let icon = self.icon.handle as isize;
            unsafe {
                SendMessageW(hwnd, WM_SETICON, ICON_BIG, icon);
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL2, icon);
                SetClassLongPtrW(hwnd, GCLP_HICON, icon);
                SetClassLongPtrW(hwnd, GCLP_HICONSM, icon);
            }
        }
    }

    fn show_tray_menu(&self) {
        let (x, y) = nwg::GlobalCursor::position();
        self.tray_menu.popup(x, y);
    }

    fn start_server(&self) {
        use nwg::CheckBoxState;

        if self.child.borrow().is_some() {
            self.set_status("Server is already running.");
            return;
        }

        if self.mode_combo.selection() == Some(0) && !qdisplay_host::vdd::driver_installed() {
            self.refresh_driver_state();
            self.set_status(
                "Virtual Display Driver is not installed yet.\nClick \"Install virtual display driver\" above. Windows asks for administrator permission once; the server starts by itself afterwards.",
            );
            return;
        }

        let host = host_path();
        if !host.exists() {
            self.set_status("Could not locate the QDisplay executable.");
            return;
        }

        let port: u16 = self
            .port_input
            .text()
            .trim()
            .parse()
            .unwrap_or(DEFAULT_PORT);
        let mode = self.mode_combo.selection().unwrap_or(0);
        let fps = self
            .fps_combo
            .selection_string()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(30);
        let quality = self.quality_combo.selection().unwrap_or(1);
        let scale = match quality {
            0 => "0.6",
            2 => "1.0",
            _ => "0.75",
        };
        let bitrate = self
            .bitrate_combo
            .selection_string()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(8);
        let usb = self.usb_check.check_state() == CheckBoxState::Checked;
        let auto_start = self.autostart_check.check_state() == CheckBoxState::Checked;
        sync_windows_startup(auto_start);
        let pin = self.pin_input.text();

        let config = Config {
            mode: mode as u8,
            fps,
            quality: quality as u8,
            bitrate,
            usb,
            auto_start,
            port,
            pin: pin.clone(),
        };
        config.save();

        let mut args: Vec<String> = vec![
            "--host".into(),
            "--fps".into(),
            fps.to_string(),
            "--bitrate".into(),
            bitrate.to_string(),
            "--scale".into(),
            scale.into(),
            "--port".into(),
            port.to_string(),
        ];
        if mode == 0 {
            args.push("--virtual".into());
        }
        if usb {
            args.push("--usb".into());
        }
        if !pin.is_empty() {
            args.push("--pin".into());
            args.push(pin);
        }

        let log_path = log_path();
        let log = match OpenOptions::new().create(true).append(true).open(&log_path) {
            Ok(file) => file,
            Err(error) => {
                self.set_status(&format!("Could not open the log file: {error}"));
                return;
            }
        };
        let stdout = match log.try_clone() {
            Ok(file) => file,
            Err(error) => {
                self.set_status(&format!("Could not prepare the log file: {error}"));
                return;
            }
        };
        let stderr = match log.try_clone() {
            Ok(file) => file,
            Err(error) => {
                self.set_status(&format!("Could not prepare the log file: {error}"));
                return;
            }
        };

        match Command::new(&host)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            Ok(child) => {
                // A fresh Start by the user resets the crash-loop guard;
                // watchdog restarts keep the current failure streak.
                let was_user_stopped = self.user_stopped.get();
                let child_pid = child.id();
                *self.child.borrow_mut() = Some(child);
                if was_user_stopped {
                    self.host_fail_streak.set(0);
                }
                self.user_stopped.set(false);
                *self.host_started_at.borrow_mut() = Some(std::time::Instant::now());
                // Event-driven exit notification: a thread blocks on the
                // host process handle and wakes the UI exactly once when it
                // exits. Nothing runs while the server is healthy and idle.
                let notice = self.watch_notice.sender();
                std::thread::spawn(move || {
                    use windows::Win32::Foundation::CloseHandle;
                    use windows::Win32::System::Threading::{
                        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
                    };
                    if let Ok(handle) =
                        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, child_pid) }
                    {
                        unsafe {
                            WaitForSingleObject(handle, u32::MAX);
                            let _ = CloseHandle(handle);
                        }
                    }
                    notice.notice();
                });
                std::thread::sleep(std::time::Duration::from_millis(400));
                let exited = {
                    let mut guard = self.child.borrow_mut();
                    let mut code = None;
                    if let Some(process) = guard.as_mut() {
                        if let Ok(Some(status)) = process.try_wait() {
                            code = Some(status.code().unwrap_or(-1));
                        }
                    }
                    if code.is_some() {
                        *guard = None;
                    }
                    code
                };
                if let Some(code) = exited {
                    self.set_status(&format!(
                        "Server exited immediately (code {code}).\nOpen the log for details."
                    ));
                } else {
                    self.set_status(&format!(
                        "Server running on port {port}.\nMode: {}\nFPS: {fps}   Quality: {scale}   Bitrate: {bitrate} Mb/s\nUse the Log button for details.",
                        if mode == 0 { "virtual display" } else { "mirror" }
                    ));
                }
            }
            Err(error) => {
                self.set_status(&format!("Could not start the QDisplay server:\n{error}"));
            }
        }
    }

    fn stop_server(&self) {
        self.user_stopped.set(true);
        let child = self.child.borrow_mut().take();
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
            // The virtual monitor stays attached for fast reconnects, so bring
            // any windows on it back to the primary display when stopping.
            qdisplay_host::display::rescue_windows_from_vdd();
            self.set_status("Server stopped.");
        } else {
            self.set_status("Server is not running.");
        }
    }

    fn open_log(&self) {
        let path = log_path();
        if !path.exists() {
            self.set_status("No log file yet. Start the server first.");
            return;
        }
        let _ = Command::new("notepad.exe").arg(&path).spawn();
    }

    fn exit(&self) {
        self.stop_server();
        self.save_config();
        nwg::stop_thread_dispatch();
    }

    fn save_config(&self) {
        use nwg::CheckBoxState;

        let config = Config {
            mode: self.mode_combo.selection().unwrap_or(0) as u8,
            fps: self
                .fps_combo
                .selection_string()
                .and_then(|s| s.parse().ok())
                .unwrap_or(30),
            quality: self.quality_combo.selection().unwrap_or(1) as u8,
            bitrate: self
                .bitrate_combo
                .selection_string()
                .and_then(|s| s.parse().ok())
                .unwrap_or(8),
            usb: self.usb_check.check_state() == CheckBoxState::Checked,
            auto_start: self.autostart_check.check_state() == CheckBoxState::Checked,
            port: self
                .port_input
                .text()
                .trim()
                .parse()
                .unwrap_or(DEFAULT_PORT),
            pin: self.pin_input.text(),
        };
        sync_windows_startup(config.auto_start);
        config.save();
    }

    fn set_status(&self, message: &str) {
        self.status.set_text_unix2dos(message);
        let tip = if self.child.borrow().is_some() {
            "QDisplay Host - running"
        } else {
            "QDisplay Host - stopped"
        };
        self.tray.set_tip(tip);
    }
}

/// Run the bundled PowerShell installer. The script elevates itself (UAC) and
/// waits until the driver is installed. Returns a short status message.
fn run_driver_installer(script: &PathBuf) -> Result<String, String> {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            script.to_string_lossy().as_ref(),
        ])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("Could not start PowerShell: {error}"))?;

    let log_path = app_dir().join("install-driver.log");
    let log_tail = fs::read_to_string(&log_path)
        .ok()
        .and_then(|text| {
            text.lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(|line| line.trim().to_string())
        })
        .unwrap_or_default();

    if output.status.success() {
        Ok(if log_tail.is_empty() {
            "Driver setup completed.".to_string()
        } else {
            log_tail
        })
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !log_tail.is_empty() {
            log_tail
        } else if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("Installer exit code {:?}", output.status.code())
        };
        Err(detail)
    }
}

fn fps_index(fps: u32) -> usize {
    match fps {
        15 => 0,
        24 => 1,
        30 => 2,
        60 => 3,
        _ => 2,
    }
}

fn bitrate_index(bitrate: u32) -> usize {
    match bitrate {
        4 => 0,
        6 => 1,
        8 => 2,
        12 => 3,
        20 => 4,
        _ => 2,
    }
}

fn main() {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };

    // Single-executable design: `QDisplay.exe --host ...` is the headless
    // streaming server spawned by the UI; any other launch opens the tray/UI.
    if std::env::args().skip(1).any(|arg| arg == "--host") {
        qdisplay_host::cli::host_main();
        return;
    }

    // Windows startup registration launches us with --startup: start the server
    // and tray icon but stay in the tray without showing the settings window.
    let startup_launch = std::env::args()
        .skip(1)
        .any(|arg| arg == "--startup" || arg == "--tray");

    let mutex_name: Vec<u16> = "Local\\QDisplayTraySingleton\0".encode_utf16().collect();
    let _singleton = unsafe {
        CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())).ok()
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // Only an interactive launch raises the existing window. A second
        // --startup (logon script, duplicate shortcut) must leave the app
        // hidden and never pop the window or taskbar button.
        if !startup_launch {
            let window_title: Vec<u16> = "QDisplay Host\0".encode_utf16().collect();
            if let Ok(window) =
                unsafe { FindWindowW(PCWSTR::null(), PCWSTR(window_title.as_ptr())) }
            {
                unsafe {
                    let _ = ShowWindow(window, SW_RESTORE);
                    let _ = SetForegroundWindow(window);
                }
            }
        }
        return;
    }

    let _ = std::io::stdout().flush();
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    nwg::init().expect("Failed to initialize Native Windows GUI");
    let mut font = nwg::Font::default();
    let _ = nwg::Font::builder()
        .family("Segoe UI")
        .size_absolute(16)
        .build(&mut font);
    nwg::Font::set_global_default(Some(font));
    let _ui = QDisplayTray::build_ui(QDisplayTray {
        start_hidden: startup_launch,
        ..Default::default()
    })
    .expect("Failed to build the QDisplay UI");
    nwg::dispatch_thread_events();
}
