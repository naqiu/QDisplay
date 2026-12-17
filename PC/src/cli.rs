use anyhow::{bail, Context, Result};
use clap::Parser;
use crate::{display, ffmpeg, input, priority, server, vdd};
use ffmpeg::{choose_plan, find_ffmpeg, EncoderArg};
use std::io::Write;
use std::net::UdpSocket;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Console tools (adb/ffmpeg) must never pop a terminal from the GUI host.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
use std::thread;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(
    name = "qdisplay-host",
    version,
    about = "QDisplay PC host: stream a Windows display to Android over USB or Wi-Fi"
)]
struct Args {
    /// Internal: headless server mode, spawned by the QDisplay tray UI.
    #[arg(long, hide = true)]
    host: bool,

    /// List DXGI outputs and exit.
    #[arg(long)]
    list: bool,

    /// DXGI output index to stream (default: first extended display, else primary).
    #[arg(long, value_name = "INDEX")]
    display: Option<usize>,

    /// TCP port for the Android client.
    #[arg(long, default_value_t = 52380)]
    port: u16,

    /// Target frame rate.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(5..=120))]
    fps: u32,

    /// Target bitrate in megabits per second.
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u32).range(1..=200))]
    bitrate: u32,

    /// Encode scale (0.4 to 1.0). 0.75 keeps text readable and lowers latency.
    #[arg(long, default_value_t = 0.75)]
    scale: f32,

    /// H.264 encoder. Auto picks the best available hardware encoder.
    #[arg(long, value_enum, default_value_t = EncoderArg::Auto)]
    encoder: EncoderArg,

    /// Optional PIN that the Android app must enter.
    #[arg(long, default_value = "")]
    pin: String,

    /// Set up adb reverse for USB streaming and keep it alive.
    #[arg(long)]
    usb: bool,

    /// Use mouse events instead of Windows touch injection.
    #[arg(long)]
    mouse: bool,

    /// Full path to ffmpeg.exe (otherwise auto-detected).
    #[arg(long, value_name = "PATH")]
    ffmpeg: Option<PathBuf>,

    /// Move the pointer to the center of the selected display and exit (diagnostic).
    #[arg(long, hide = true)]
    test_mouse: bool,

    /// Create/prepare the Virtual Display Driver monitor and exit (diagnostic).
    #[arg(long, hide = true)]
    test_vdd: bool,

    /// Print Virtual Display Driver detection and mode information (diagnostic).
    #[arg(long, hide = true)]
    vdd_info: bool,

    /// Stream the persistent Virtual Display Driver monitor instead of an
    /// existing display. Omit the size to follow the tablet's orientation.
    #[arg(long = "virtual", value_name = "WxH", num_args = 0..=1, default_missing_value = "auto")]
    virtual_display: Option<String>,
}

/// Entry point for the headless server mode of the single QDisplay.exe
/// (invoked by the tray UI as `QDisplay.exe --host ...`).
pub fn host_main() {
    // Match FFmpeg/ddagrab's physical pixel coordinates instead of a
    // DPI-virtualized 125% desktop.
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let args = Args::parse();
    priority::boost_process();
    if let Err(error) = run(args) {
        eprintln!("\nError: {error:#}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<()> {
    let (displays, adapters) = display::list_displays()?;

    if args.list {
        print_displays(&displays, &adapters);
        return Ok(());
    }

    if args.port == 0 {
        bail!("--port must be between 1 and 65535");
    }
    if !(0.4..=1.0).contains(&args.scale) {
        bail!("--scale must be between 0.4 and 1.0");
    }

    let virtual_mode = args.virtual_display.is_some();
    if virtual_mode && args.display.is_some() {
        bail!("--display cannot be combined with --virtual");
    }
    let virtual_size = match args.virtual_display.as_deref() {
        Some("auto") | None => None,
        Some(spec) => Some(parse_size(spec)?),
    };

    if args.vdd_info {
        vdd::describe()?;
        return Ok(());
    }

    if args.test_vdd {
        let (width, height) = virtual_size.unwrap_or((1920, 1200));
        let info = vdd::prepare(width, height, 60)?;
        println!(
            "Virtual display: {} {}x{} at {} ({})",
            info.device_name,
            info.rect.width,
            info.rect.height,
            info.position_label(),
            info.adapter
        );
        return Ok(());
    }

    let selected = if virtual_mode {
        None
    } else {
        Some(display::select_display(&displays, args.display)?)
    };

    if args.test_mouse {
        let Some(selected) = selected.as_ref() else {
            bail!("--test-mouse requires a physical display");
        };
        let mut injector = input::InputInjector::new(selected.rect, true);
        injector.handle(&serde_json::json!({
            "type": "mouse",
            "action": "move",
            "x": 0.5,
            "y": 0.5
        }));
        println!(
            "Moved the pointer to the center of display [{}] ({},{}).",
            selected.index,
            selected.rect.left + selected.rect.width / 2,
            selected.rect.top + selected.rect.height / 2
        );
        std::thread::sleep(Duration::from_millis(300));
        return Ok(());
    }

    let probe_display = selected
        .clone()
        .or_else(|| {
            displays
                .iter()
                .find(|display| display.attached && display.primary)
                .or_else(|| displays.iter().find(|display| display.attached))
                .cloned()
        })
        .context("No active display was found for encoder probing")?;

    let ffmpeg = find_ffmpeg(args.ffmpeg.as_deref())?;
    println!("FFmpeg: {}", ffmpeg.display());

    let plan = choose_plan(
        &ffmpeg,
        &probe_display,
        &adapters,
        args.fps,
        args.bitrate,
        args.encoder,
    )?;

    print_banner(
        selected.as_ref(),
        &displays,
        &plan,
        &args,
        virtual_mode,
        virtual_size,
    );

    if args.usb {
        start_usb_mode(args.port);
    }

    server::run(server::ServerConfig {
        display: selected,
        virtual_mode,
        virtual_size,
        fps: args.fps,
        bitrate: args.bitrate,
        scale: args.scale,
        pin: args.pin,
        mouse_only: args.mouse,
        ffmpeg,
        plan,
        port: args.port,
    })
}

fn print_displays(displays: &[display::DisplayInfo], adapters: &[String]) {
    println!("DXGI adapters:");
    for adapter in adapters {
        println!("  - {adapter}");
    }
    println!("\nDXGI outputs:");
    if displays.is_empty() {
        println!("  (none)");
        return;
    }
    for display in displays {
        let mut tags = Vec::new();
        if display.primary {
            tags.push("primary");
        }
        if display.attached {
            tags.push("attached");
        } else {
            tags.push("not attached");
        }
        println!(
            "  [{}] {:<16} {:>5}x{:<5} at {:<12} {:<22} {}",
            display.index,
            display.device_name,
            display.rect.width,
            display.rect.height,
            display.position_label(),
            tags.join(", "),
            display.adapter
        );
    }
    println!("\nUse --display <INDEX> to choose an output.");
}

fn print_banner(
    selected: Option<&display::DisplayInfo>,
    displays: &[display::DisplayInfo],
    plan: &ffmpeg::EncodePlan,
    args: &Args,
    virtual_mode: bool,
    virtual_size: Option<(u32, u32)>,
) {
    println!();
    println!("QDisplay Host {}", env!("CARGO_PKG_VERSION"));
    if virtual_mode {
        match virtual_size {
            Some((width, height)) => {
                println!("Display  Virtual Display Driver  {width}x{height} (persistent)")
            }
            None => println!("Display  Virtual Display Driver  follows tablet orientation"),
        }
    } else if let Some(selected) = selected {
        println!(
            "Display  [{}] {}  {}x{} at {}",
            selected.index,
            selected.device_name,
            selected.rect.width,
            selected.rect.height,
            selected.position_label()
        );
    }
    println!("Encoder  {}", plan.label);
    println!("Stream   {} fps, {} Mb/s target", args.fps, args.bitrate);
    println!("Listen   0.0.0.0:{}", args.port);

    match local_ipv4() {
        Some(ip) => println!("Wi-Fi    {ip}:{}", args.port),
        None => println!("Wi-Fi    (no network address detected)"),
    }

    if args.usb {
        println!("USB      127.0.0.1:{} via adb reverse", args.port);
    }

    if args.pin.is_empty() {
        println!("PIN      (none)");
    } else {
        println!("PIN      {}", args.pin);
    }

    if !virtual_mode {
        let active = displays.iter().filter(|d| d.attached).count();
        if active <= 1 {
            println!();
            println!(
                "Note: only one active display was found, so this mirrors the primary desktop."
            );
            println!("Run with --virtual for a true extended virtual display.");
        }
    } else {
        println!();
        println!("The Virtual Display Driver monitor is persistent and reused across");
        println!("reconnects. Its mode follows the tablet's orientation unless you pass");
        println!("--virtual 1920x1200 or --virtual 1200x1920.");
    }

    println!();
    let _ = std::io::stdout().flush();
}

fn local_ipv4() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    Some(socket.local_addr().ok()?.ip().to_string())
}

fn start_usb_mode(port: u16) {
    let Some(adb) = find_adb() else {
        eprintln!(
            "[usb] adb was not found. Install Android platform-tools or set the ADB environment variable."
        );
        return;
    };
    println!("[usb] Using adb: {}", adb.display());

    let control_port = if port < u16::MAX { port + 1 } else { port };
    let ports: Vec<u16> = if control_port == port {
        vec![port]
    } else {
        vec![port, control_port]
    };

    let all_ok = adb_reverse_ok(&adb, &ports);
    if all_ok {
        let list = ports
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        println!("[usb] adb reverse active: device tcp:{list} -> PC tcp:{list}");
    } else {
        eprintln!(
            "[usb] adb reverse is not active yet. Connect the device with USB debugging \
             enabled; retrying in the background."
        );
    }

    // Event-driven: no polling loop. Windows notifies us when a USB device
    // arrives or leaves (CM_Register_Notification); only then do we re-add
    // the adb reverse mappings, with a few bounded retries while adb catches
    // up with the new device.
    std::thread::spawn(move || {
        use std::ffi::c_void;
        use std::sync::mpsc;
        use windows::core::GUID;
        use windows::Win32::Devices::DeviceAndDriverInstallation::{
            CM_Register_Notification, CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL,
            CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER,
            CM_NOTIFY_FILTER_0, CM_NOTIFY_FILTER_0_2, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            CR_SUCCESS, HCMNOTIFICATION,
        };

        unsafe extern "system" fn usb_callback(
            _hnotify: HCMNOTIFICATION,
            context: *const c_void,
            action: CM_NOTIFY_ACTION,
            _eventdata: *const CM_NOTIFY_EVENT_DATA,
            _eventdatasize: u32,
        ) -> u32 {
            if (action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL
                || action == CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL)
                && !context.is_null()
            {
                let sender = &*(context as *const mpsc::Sender<()>);
                let _ = sender.send(());
            }
            0
        }

        let (sender, receiver) = mpsc::channel::<()>();
        // The callback context lives for the whole process.
        let context = Box::into_raw(Box::new(sender)) as *const c_void;
        let filter = CM_NOTIFY_FILTER {
            cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32,
            Flags: 0,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            Reserved: 0,
            u: CM_NOTIFY_FILTER_0 {
                // GUID_DEVINTERFACE_USB_DEVICE
                DeviceInterface: CM_NOTIFY_FILTER_0_2 {
                    ClassGuid: GUID::from_u128(0xa5dcbf10_6530_11d2_901f_00c04fb951ed),
                },
            },
        };
        let mut notification = HCMNOTIFICATION::default();
        if unsafe {
            CM_Register_Notification(&filter, Some(context), Some(usb_callback), &mut notification)
        } != CR_SUCCESS
        {
            eprintln!(
                "[usb] Could not register USB device notifications; adb reverse is only set up at startup."
            );
            return;
        }

        // Blocks here with zero CPU until Windows reports a USB change.
        while receiver.recv().is_ok() {
            while receiver.try_recv().is_ok() {}
            let mut delay = 800u64;
            let mut ok = false;
            for _ in 0..5 {
                thread::sleep(Duration::from_millis(delay));
                if adb_reverse_ok(&adb, &ports) {
                    ok = true;
                    break;
                }
                delay = (delay * 2).min(4000);
            }
            if ok {
                priority::boost_named_processes("adb.exe");
                println!("[usb] adb reverse is active.");
            } else {
                eprintln!(
                    "[usb] adb reverse is not active yet. Connect the device with USB debugging enabled."
                );
            }
        }
    });
}

/// Verify that every port is already forwarded by adb. Uses a single hidden
/// `adb reverse --list` call; only adds mappings that are really missing (or
/// when a freshly connected device has none yet). Returns false when no adb
/// device is available.
fn adb_reverse_ok(adb: &PathBuf, ports: &[u16]) -> bool {
    let output = match Command::new(adb)
        .args(["reverse", "--list"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return false,
    };
    let listed = String::from_utf8_lossy(&output.stdout);
    let mut ok = true;
    for &port in ports {
        let needle = format!("tcp:{port} tcp:{port}");
        let present = listed.lines().any(|line| line.trim_end().ends_with(&needle));
        if !present && adb_reverse(adb, port).is_err() {
            ok = false;
        }
    }
    ok
}

fn find_adb() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("ADB") {
        candidates.push(PathBuf::from(path));
    }
    // A portable build keeps adb next to the host executable.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("bin").join("adb.exe"));
            candidates.push(dir.join("adb.exe"));
            candidates.push(dir.join("platform-tools").join("adb.exe"));
        }
    }
    candidates.push(PathBuf::from("adb"));
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("Android")
                .join("Sdk")
                .join("platform-tools")
                .join("adb.exe"),
        );
    }
    // QDisplay ships its own adb next to the host executable; no third-party
    // app is needed.
    candidates.into_iter().find(|path| {
        Command::new(path)
            .arg("version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    })
}

fn adb_reverse(adb: &PathBuf, port: u16) -> Result<(), String> {
    let output = Command::new(adb)
        .args(["reverse", &format!("tcp:{port}"), &format!("tcp:{port}")])
        // The USB keep-alive calls adb every few seconds; CREATE_NO_WINDOW
        // stops Windows Terminal from popping up on every call.
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| error.to_string())?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Err(if stderr.is_empty() { stdout } else { stderr })
    }
}

fn parse_size(spec: &str) -> Result<(u32, u32)> {
    let parts: Vec<&str> = spec.split(['x', 'X']).collect();
    if parts.len() != 2 {
        bail!("Invalid virtual display size '{spec}'. Use WIDTHxHEIGHT, e.g. 1920x1200.");
    }
    let width: u32 = parts[0]
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid virtual display width"))?;
    let height: u32 = parts[1]
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid virtual display height"))?;
    Ok((
        (width & !1).clamp(640, 7680),
        (height & !1).clamp(480, 7680),
    ))
}
