use crate::display::{self, DisplayInfo, ScreenRect};
use crate::ffmpeg::{spawn_capture, EncodePlan};
use crate::h264::AccessUnit;
use crate::input::InputInjector;
use crate::protocol::{self, TYPE_CONFIG, TYPE_FRAME, TYPE_JSON, TYPE_KEYFRAME};
use crate::vdd;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::net::{Shutdown, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub struct ServerConfig {
    pub display: Option<DisplayInfo>,
    pub virtual_mode: bool,
    pub virtual_size: Option<(u32, u32)>,
    pub fps: u32,
    pub bitrate: u32,
    pub scale: f32,
    pub pin: String,
    pub mouse_only: bool,
    pub ffmpeg: PathBuf,
    pub plan: EncodePlan,
    pub port: u16,
}

pub fn run(config: ServerConfig) -> Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", config.port))
        .with_context(|| format!("Could not listen on port {}", config.port))?;

    // Lets the Android app find this PC on the local network without the user
    // typing an IP address (UDP broadcast discovery).
    start_discovery_responder(config.port);

    if config.virtual_mode {
        // Validate the driver and create the persistent monitor once, before
        // waiting for a client. Reconnects then reuse it without touching the
        // Windows display topology.
        let info = vdd::ensure_display()?;
        println!(
            "[vdd] Persistent virtual monitor: {}x{} at {} ({})",
            info.rect.width,
            info.rect.height,
            info.position_label(),
            info.device_name
        );
        // If a previous session left windows on the virtual monitor while
        // nobody is connected, bring them back to the primary display.
        let rescued = display::rescue_windows_from_vdd();
        if rescued > 0 {
            println!("[display] Moved {rescued} window(s) from the virtual display back to the primary display");
        }
    }

    println!("Waiting for the Android client...");
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let peer = stream
                    .peer_addr()
                    .map(|addr| addr.to_string())
                    .unwrap_or_else(|_| "unknown".to_string());
                println!("\nConnection from {peer}");
                if let Err(error) = handle_client(stream, &config) {
                    eprintln!("Session error: {error:#}");
                }
                println!("Waiting for the Android client...");
            }
            Err(error) => eprintln!("Accept failed: {error}"),
        }
    }
    Ok(())
}

fn handle_client(mut stream: TcpStream, config: &ServerConfig) -> Result<()> {
    stream.set_nodelay(true).context("set_nodelay failed")?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .context("set handshake timeout failed")?;

    let (kind, payload) = match protocol::read_packet(&mut stream) {
        Ok(Some(packet)) => packet,
        Ok(None) => {
            println!("Client disconnected during handshake.");
            return Ok(());
        }
        Err(error) => {
            eprintln!("Handshake read failed: {error}");
            return Ok(());
        }
    };

    if kind != TYPE_JSON {
        send_error(&mut stream, "Expected a JSON hello packet");
        return Ok(());
    }

    let hello: Value = match serde_json::from_slice(&payload) {
        Ok(value) => value,
        Err(_) => {
            send_error(&mut stream, "Invalid hello JSON");
            return Ok(());
        }
    };

    if hello.get("type").and_then(Value::as_str) != Some("hello") {
        send_error(&mut stream, "Expected type=hello");
        return Ok(());
    }

    let proto = hello.get("proto").and_then(Value::as_u64).unwrap_or(0);
    if proto != 1 {
        send_error(
            &mut stream,
            &format!("Unsupported protocol version {proto}; this host speaks version 1"),
        );
        return Ok(());
    }

    if !config.pin.is_empty() {
        let client_pin = hello.get("pin").and_then(Value::as_str).unwrap_or("");
        if client_pin != config.pin {
            eprintln!("Client supplied an incorrect PIN.");
            send_error(&mut stream, "Incorrect PIN");
            return Ok(());
        }
    }

    let client_name: String = hello
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Android device")
        .chars()
        .take(80)
        .collect();
    println!("Client: {client_name}");

    let mut display = if config.virtual_mode {
        let (width, height) = config
            .virtual_size
            .unwrap_or_else(|| client_display_size(&hello));
        // Virtual Display Driver modes are all 60 Hz. The stream frame rate is
        // independent, so always ask for the 60 Hz variant.
        match vdd::prepare(width, height, 60) {
            Ok(info) => {
                println!(
                    "[vdd] Using persistent virtual monitor: {}x{} at {},{}",
                    info.rect.width, info.rect.height, info.rect.left, info.rect.top
                );
                info
            }
            Err(error) => {
                let message = format!("Could not prepare the virtual display: {error:#}");
                send_error(&mut stream, &message);
                return Err(error);
            }
        }
    } else {
        let configured = config
            .display
            .clone()
            .context("No capture display is configured")?;
        // The DXGI index can move if the user plugged or unplugged a screen
        // since the host started. Re-resolve by stable device name.
        display::list_displays()
            .ok()
            .and_then(|(displays, _)| {
                displays
                    .into_iter()
                    .find(|candidate| candidate.device_name == configured.device_name && candidate.attached)
            })
            .unwrap_or(configured)
    };

    let rect = display.rect;
    let (encode_width, encode_height) = if config.plan.kind == crate::ffmpeg::EncoderKind::Mf {
        // The Media Foundation path keeps the D3D11 texture on the GPU at its
        // native size; no CPU download or scaling is performed.
        (rect.width.max(2) as u32, rect.height.max(2) as u32)
    } else {
        encoded_size(rect, config.scale)
    };
    let control_port = config.port.saturating_add(1);
    let control_listener = match TcpListener::bind(("0.0.0.0", control_port)) {
        Ok(listener) => Some(listener),
        Err(error) => {
            eprintln!(
                "[input] Control port {control_port} is unavailable ({error}); \
                 falling back to the video socket."
            );
            None
        }
    };
    let control_port_for_welcome = if control_listener.is_some() {
        control_port
    } else {
        0
    };
    let welcome = json!({
        "type": "welcome",
        "proto": 1,
        "width": encode_width,
        "height": encode_height,
        "desktopWidth": rect.width,
        "desktopHeight": rect.height,
        "fps": config.fps,
        "display": display.device_name,
        "adapter": display.adapter,
        "encoder": config.plan.kind.codec_name(),
        "encoderLabel": config.plan.label,
        "pinRequired": !config.pin.is_empty(),
        "virtual": config.virtual_mode,
        "controlPort": control_port_for_welcome,
    });
    protocol::write_json(&mut stream, &welcome).context("sending welcome failed")?;
    stream.set_read_timeout(None).ok();

    // Refresh the DXGI output index right before capture. The persistent VDD
    // monitor is already attached, so this normally succeeds on the first try.
    thread::sleep(Duration::from_millis(150));
    let mut resolved = false;
    for _ in 0..20 {
        if let Ok((displays, _)) = display::list_displays() {
            if let Some(updated) = displays.iter().find(|candidate| {
                candidate.attached
                    && candidate.device_name == display.device_name
                    && candidate.rect.width > 0
                    && candidate.rect.height > 0
            }) {
                display = updated.clone();
                resolved = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    if !resolved {
        let message = "The selected display is no longer attached to the desktop.";
        send_error(&mut stream, message);
        bail!("{message}");
    }
    println!(
        "[capture] Using display [{}] {} {}x{} at {}",
        display.index,
        display.device_name,
        display.rect.width,
        display.rect.height,
        display.position_label()
    );

    let mut capture = match spawn_capture(
        &config.ffmpeg,
        &display,
        config.fps,
        config.bitrate,
        &config.plan,
        encode_width,
        encode_height,
    ) {
        Ok(capture) => capture,
        Err(error) => {
            let message = format!("Could not start capture: {error:#}");
            send_error(&mut stream, &message);
            return Err(error);
        }
    };

    let alive = Arc::new(AtomicBool::new(true));
    let control_slot: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));
    let control_thread = control_listener.map(|listener| {
        let alive = alive.clone();
        let slot = control_slot.clone();
        let mouse_only = config.mouse_only;
        thread::spawn(move || {
            listener.set_nonblocking(true).ok();
            loop {
                if !alive.load(Ordering::Relaxed) {
                    break;
                }
                match listener.accept() {
                    Ok((control_stream, _)) => {
                        // Accepted sockets inherit the listener's non-blocking
                        // flag on Windows; restore blocking mode for the reader.
                        control_stream.set_nonblocking(false).ok();
                        control_stream.set_read_timeout(None).ok();
                        control_stream.set_nodelay(true).ok();
                        if let Ok(clone) = control_stream.try_clone() {
                            if let Ok(mut guard) = slot.lock() {
                                *guard = Some(clone);
                            }
                        }
                        input_loop(control_stream, rect, mouse_only, alive.clone());
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(100));
                    }
                    Err(error) => {
                        eprintln!("[input] Control accept failed: {error}");
                        break;
                    }
                }
            }
        })
    });

    // From here on this thread owns the latency-critical socket writes. Keep it
    // ahead of ordinary background work when the PC is under load.
    crate::priority::boost_stream_thread();

    println!(
        "Streaming {}x{} from {}x{} desktop at up to {} fps with {} ({} Mb/s target).",
        encode_width,
        encode_height,
        rect.width,
        rect.height,
        config.fps,
        config.plan.label,
        config.bitrate
    );

    let read_stream = stream.try_clone().context("duplicating socket failed")?;
    read_stream.set_read_timeout(None).ok();
    let input_alive = alive.clone();
    let mouse_only = config.mouse_only;
    let input_thread = thread::spawn(move || {
        input_loop(read_stream, rect, mouse_only, input_alive);
    });

    let fps = config.fps.max(1);
    let session_start = Instant::now();
    let mut next_stats = Duration::from_secs(5);
    let mut frame_index: u64 = 0;
    let mut sent_frames: u64 = 0;
    let mut sent_bytes: u64 = 0;
    let mut last_config: Option<Vec<u8>> = None;
    let mut stream_error: Option<anyhow::Error> = None;

    loop {
        if !alive.load(Ordering::Relaxed) {
            break;
        }

        match capture.receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(Ok(access_unit)) => {
                if let Some(config_bytes) = config_packet(&access_unit) {
                    if last_config.as_ref() != Some(&config_bytes) {
                        if let Err(error) =
                            protocol::write_packet(&mut stream, TYPE_CONFIG, &config_bytes)
                        {
                            stream_error = Some(error.into());
                            break;
                        }
                        last_config = Some(config_bytes);
                    }
                }

                if last_config.is_none() && access_unit.keyframe {
                    // We cannot configure the decoder without SPS/PPS yet.
                    continue;
                }

                let pts_us = frame_index.saturating_mul(1_000_000) / fps as u64;
                let inband_config = if access_unit.keyframe {
                    last_config.as_ref()
                } else {
                    None
                };
                let config_len = inband_config.map(|config| config.len()).unwrap_or(0);
                let mut video_payload = Vec::with_capacity(17 + config_len + access_unit.data.len());
                video_payload.extend_from_slice(&pts_us.to_be_bytes());
                video_payload.push(u8::from(access_unit.keyframe));
                // Wall-clock timestamp of this frame in milliseconds since the
                // Unix epoch. The client uses it to measure the real
                // encode/transport/decode latency it is experiencing.
                let sent_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_millis() as u64)
                    .unwrap_or(0);
                video_payload.extend_from_slice(&sent_ms.to_be_bytes());
                // Repeat SPS/PPS in front of every IDR. This makes the stream
                // self-contained and lets decoders that ignore out-of-band CSD
                // initialize from the elementary stream.
                if let Some(config) = inband_config {
                    video_payload.extend_from_slice(config);
                }
                video_payload.extend_from_slice(&access_unit.data);

                let packet_type = if access_unit.keyframe {
                    TYPE_KEYFRAME
                } else {
                    TYPE_FRAME
                };
                match protocol::write_packet(&mut stream, packet_type, &video_payload) {
                    Ok(()) => {
                        frame_index += 1;
                        sent_frames += 1;
                        sent_bytes += video_payload.len() as u64;
                    }
                    Err(error) => {
                        stream_error = Some(error.into());
                        break;
                    }
                }

                if session_start.elapsed() >= next_stats {
                    let elapsed = session_start.elapsed().as_secs_f64().max(0.001);
                    println!(
                        "[client] {:.1} fps, {:.2} MB/s, {:.1} Mb/s",
                        sent_frames as f64 / elapsed,
                        sent_bytes as f64 / 1_000_000.0 / elapsed,
                        sent_bytes as f64 * 8.0 / 1_000_000.0 / elapsed
                    );
                    next_stats += Duration::from_secs(5);
                }
            }
            Ok(Err(message)) => {
                eprintln!("[capture] {message}");
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Ok(Some(status)) = capture.child.try_wait() {
                    eprintln!("[ffmpeg] exited with {status}");
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    alive.store(false, Ordering::Relaxed);
    let _ = stream.shutdown(Shutdown::Both);
    if let Ok(mut guard) = control_slot.lock() {
        if let Some(control_stream) = guard.take() {
            let _ = control_stream.shutdown(Shutdown::Both);
        }
    }
    if let Some(handle) = control_thread {
        let _ = handle.join();
    }
    capture.stop();
    let _ = input_thread.join();

    if let Some(error) = stream_error {
        let normal_disconnect = error
            .downcast_ref::<std::io::Error>()
            .map(|io_error| {
                matches!(
                    io_error.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                )
            })
            .unwrap_or(false);
        if !normal_disconnect {
            eprintln!("Streaming stopped: {error}");
        }
    }

    if sent_frames > 0 {
        let elapsed = session_start.elapsed().as_secs_f64().max(0.001);
        println!(
            "Session ended: {} frames, {:.1} MB, {:.1} fps average.",
            sent_frames,
            sent_bytes as f64 / 1_000_000.0,
            sent_frames as f64 / elapsed
        );
    } else {
        println!("Session ended before any video was sent.");
    }

    // The virtual monitor is intentionally kept. Removing and recreating it on
    // every disconnect caused desktop reshuffles and multi-second reconnects;
    // keeping it persistent is also what makes the display stable.
    Ok(())
}

fn input_loop(mut stream: TcpStream, rect: ScreenRect, mouse_only: bool, alive: Arc<AtomicBool>) {
    let debug = std::env::var_os("QDISPLAY_DEBUG_INPUT").is_some();
    if debug {
        eprintln!("[input] reader started");
    }
    let mut injector = InputInjector::new(rect, mouse_only);
    loop {
        if !alive.load(Ordering::Relaxed) {
            if debug {
                eprintln!("[input] reader stopping: session ended");
            }
            break;
        }
        match protocol::read_packet(&mut stream) {
            Ok(Some((kind, payload))) => {
                if debug {
                    eprintln!(
                        "[input] packet kind={kind} len={} text={}",
                        payload.len(),
                        String::from_utf8_lossy(&payload)
                    );
                }
                if kind == TYPE_JSON {
                    match serde_json::from_slice::<Value>(&payload) {
                        Ok(value) => injector.handle(&value),
                        Err(error) => {
                            if debug {
                                eprintln!("[input] JSON parse failed: {error}");
                            }
                        }
                    }
                }
            }
            Ok(None) => {
                if debug {
                    eprintln!("[input] reader stopping: EOF");
                }
                break;
            }
            Err(error) => {
                if debug {
                    eprintln!("[input] reader stopping: {error}");
                }
                break;
            }
        }
    }
    if debug {
        eprintln!("[input] reader exited");
    }
    alive.store(false, Ordering::Relaxed);
    let _ = stream.shutdown(Shutdown::Both);
}

fn config_packet(access_unit: &AccessUnit) -> Option<Vec<u8>> {
    let sps = access_unit.sps.as_ref()?;
    let pps = access_unit.pps.as_ref()?;
    if sps.is_empty() || pps.is_empty() {
        return None;
    }
    let mut data = Vec::with_capacity(sps.len() + pps.len() + 8);
    data.extend_from_slice(&[0, 0, 0, 1]);
    data.extend_from_slice(sps);
    data.extend_from_slice(&[0, 0, 0, 1]);
    data.extend_from_slice(pps);
    Some(data)
}

/// UDP port the tablet broadcasts to when looking for a host on the LAN.
/// Fixed (independent of the stream port) so custom stream ports still work.
fn start_discovery_responder(stream_port: u16) {
    const DISCOVERY_PORT: u16 = 52382;
    let socket = match UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)) {
        Ok(socket) => socket,
        Err(error) => {
            eprintln!(
                "[discovery] UDP {DISCOVERY_PORT} unavailable ({error}); Wi-Fi auto-discovery is disabled (manual IP still works)"
            );
            return;
        }
    };
    let _ = socket.set_broadcast(true);
    let hostname = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "QDisplay PC".to_string());
    println!("[discovery] Wi-Fi auto-discovery ready on UDP {DISCOVERY_PORT}");
    thread::spawn(move || {
        let mut buffer = [0u8; 512];
        loop {
            match socket.recv_from(&mut buffer) {
                Ok((length, peer)) => {
                    let request = String::from_utf8_lossy(&buffer[..length]);
                    if request.trim_start().starts_with("QDISPLAY_DISCOVER") {
                        let response = json!({
                            "type": "qdisplay",
                            "proto": 1,
                            "name": hostname,
                            "port": stream_port,
                            "version": env!("CARGO_PKG_VERSION"),
                        })
                        .to_string();
                        let _ = socket.send_to(response.as_bytes(), peer);
                    }
                }
                Err(error) => {
                    eprintln!("[discovery] receive error: {error}");
                    thread::sleep(Duration::from_millis(200));
                }
            }
        }
    });
}

fn send_error(stream: &mut TcpStream, message: &str) {
    let _ = protocol::write_json(stream, &json!({"type": "error", "message": message}));
}

fn encoded_size(rect: ScreenRect, scale: f32) -> (u32, u32) {
    let width = ((rect.width.max(2) as f32 * scale).round() as u32).max(2) & !1;
    let height = ((rect.height.max(2) as f32 * scale).round() as u32).max(2) & !1;
    (width, height)
}

fn client_display_size(hello: &Value) -> (u32, u32) {    let width = hello
        .get("screenWidth")
        .and_then(Value::as_u64)
        .unwrap_or(1920) as u32;
    let height = hello
        .get("screenHeight")
        .and_then(Value::as_u64)
        .unwrap_or(1200) as u32;
    let mut width = (width & !1).clamp(640, 7680);
    let mut height = (height & !1).clamp(480, 7680);

    if let Some(orientation) = hello.get("orientation").and_then(Value::as_str) {
        if orientation == "portrait" && width > height {
            std::mem::swap(&mut width, &mut height);
        } else if orientation == "landscape" && height > width {
            std::mem::swap(&mut width, &mut height);
        }
    }
    (width, height)
}
