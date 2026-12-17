use crate::display::DisplayInfo;
use crate::h264::{AccessUnit, H264Parser};
use crate::priority;
use anyhow::{bail, Context, Result};
use std::io::{BufRead, BufReader, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum EncoderArg {
    Auto,
    Qsv,
    Nvenc,
    Amf,
    Mf,
    X264,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EncoderKind {
    Qsv,
    Nvenc,
    Amf,
    Mf,
    X264,
}

impl EncoderKind {
    pub fn codec_name(&self) -> &'static str {
        match self {
            EncoderKind::Qsv => "h264_qsv",
            EncoderKind::Nvenc => "h264_nvenc",
            EncoderKind::Amf => "h264_amf",
            EncoderKind::Mf => "h264_mf",
            EncoderKind::X264 => "libx264",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            EncoderKind::Qsv => "h264_qsv (Intel Quick Sync)",
            EncoderKind::Nvenc => "h264_nvenc (NVIDIA NVENC)",
            EncoderKind::Amf => "h264_amf (AMD AMF)",
            EncoderKind::Mf => "h264_mf (Media Foundation zero-copy)",
            EncoderKind::X264 => "libx264 (CPU fallback)",
        }
    }
}

#[derive(Clone, Debug)]
pub struct EncodePlan {
    pub kind: EncoderKind,
    /// Quick Sync can consume D3D11 frames through a derived QSV device. That
    /// avoids `hwdownload` and CPU scaling, which is what keeps latency low
    /// when the CPU is busy.
    pub gpu: bool,
    pub label: String,
}

pub struct Capture {
    pub child: Child,
    pub receiver: Receiver<Result<AccessUnit, String>>,
    pub parser_thread: JoinHandle<()>,
    pub stderr_thread: JoinHandle<()>,
}

impl Capture {
    /// Stop FFmpeg and wait for the reader threads to finish. The receiver is
    /// dropped first so the parser can never block on a full channel.
    pub fn stop(self) {
        let Capture {
            mut child,
            receiver,
            parser_thread,
            stderr_thread,
        } = self;
        let _ = child.kill();
        let _ = child.wait();
        drop(receiver);
        let _ = parser_thread.join();
        let _ = stderr_thread.join();
    }
}

pub fn find_ffmpeg(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        if is_ffmpeg(path) {
            return Ok(path.to_path_buf());
        }
        bail!(
            "The FFmpeg binary at '{}' could not be started.",
            path.display()
        );
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(env_path) = std::env::var_os("QDISPLAY_FFMPEG") {
        candidates.push(PathBuf::from(env_path));
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(Path::to_path_buf);
        for _ in 0..5 {
            if let Some(current) = dir {
                roots.push(current.clone());
                dir = current.parent().map(Path::to_path_buf);
            } else {
                break;
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }

    for root in &roots {
        candidates.push(root.join("bin").join("ffmpeg.exe"));
        candidates.push(root.join("ffmpeg.exe"));
        candidates.push(
            root.join("tools")
                .join("ffmpeg")
                .join("bin")
                .join("ffmpeg.exe"),
        );
        candidates.push(
            root.join("vendor")
                .join("ffmpeg")
                .join("bin")
                .join("ffmpeg.exe"),
        );
    }

    for candidate in candidates {
        if candidate.is_file() && is_ffmpeg(&candidate) {
            return Ok(candidate);
        }
    }

    let from_path = PathBuf::from("ffmpeg");
    if is_ffmpeg(&from_path) {
        return Ok(from_path);
    }

    bail!(
        "FFmpeg was not found.\n\
         Put ffmpeg.exe in PC\\tools\\ffmpeg\\bin\\ffmpeg.exe, add it to PATH, or \
         set QDISPLAY_FFMPEG to its full path."
    )
}

fn is_ffmpeg(path: &Path) -> bool {
    Command::new(path)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // QDisplay is a GUI-subsystem exe; without this, probing the console
        // ffmpeg.exe would flash a terminal window.
        .creation_flags(priority::FFMPEG_CREATION_FLAGS)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn choose_plan(
    ffmpeg: &Path,
    display: &DisplayInfo,
    adapters: &[String],
    fps: u32,
    bitrate_mbps: u32,
    requested: EncoderArg,
) -> Result<EncodePlan> {
    let candidates = candidates(requested, &display.adapter, adapters);
    println!("Probing H.264 encoders for {}...", display.size_label());

    let mut errors = Vec::new();
    for (kind, gpu) in candidates {
        let label = plan_label(kind, gpu);
        match run_probe(ffmpeg, display, fps, bitrate_mbps, kind, gpu) {
            Ok(()) => {
                println!("  [ok] {label}");
                return Ok(EncodePlan { kind, gpu, label });
            }
            Err(error) => {
                println!("  [--] {label}: {}", first_line(&error));
                errors.push(format!("{label}:\n{error}"));
            }
        }
    }

    bail!(
        "No working H.264 encoder was found for this display.\n\n{}",
        errors.join("\n\n")
    )
}

fn plan_label(kind: EncoderKind, gpu: bool) -> String {
    if kind == EncoderKind::Qsv && gpu {
        format!("{} [GPU, zero download]", kind.label())
    } else if kind == EncoderKind::Qsv {
        format!("{} [CPU download]", kind.label())
    } else {
        kind.label().to_string()
    }
}

fn candidates(
    requested: EncoderArg,
    selected_adapter: &str,
    adapters: &[String],
) -> Vec<(EncoderKind, bool)> {
    let mut result = Vec::new();
    let mut push = |kind: EncoderKind, gpu: bool| {
        if !result.contains(&(kind, gpu)) {
            result.push((kind, gpu));
        }
    };
    let push_qsv = |push: &mut dyn FnMut(EncoderKind, bool)| {
        // Prefer keeping frames on the GPU; keep the downloadable path as a
        // fallback for old Quick Sync runtimes.
        push(EncoderKind::Qsv, true);
        push(EncoderKind::Qsv, false);
    };

    match requested {
        EncoderArg::Qsv => push_qsv(&mut push),
        EncoderArg::Nvenc => push(EncoderKind::Nvenc, false),
        EncoderArg::Amf => push(EncoderKind::Amf, false),
        EncoderArg::Mf => push(EncoderKind::Mf, false),
        EncoderArg::X264 => push(EncoderKind::X264, false),
        EncoderArg::Auto => {
            let hint = format!("{} {}", selected_adapter, adapters.join(" ")).to_lowercase();
            if hint.contains("intel") {
                push_qsv(&mut push);
            }
            if hint.contains("nvidia") {
                push(EncoderKind::Nvenc, false);
            }
            if hint.contains("amd") || hint.contains("radeon") {
                push(EncoderKind::Amf, false);
            }
            // Vendor async encoders keep a single frame in flight. The Media
            // Foundation encoder is hardware too, but its MFT buffers several
            // frames, which shows up as a large constant delay, so it is only a
            // fallback.
            push(EncoderKind::Mf, false);
            // If the vendor was not detected, still try the hardware encoders
            // rather than silently falling back to CPU.
            if !hint.contains("intel") {
                push_qsv(&mut push);
            }
            if !hint.contains("nvidia") {
                push(EncoderKind::Nvenc, false);
            }
            if !hint.contains("amd") && !hint.contains("radeon") {
                push(EncoderKind::Amf, false);
            }
            push(EncoderKind::X264, false);
        }
    }

    // Always keep a fallback path unless the user pinned the CPU encoder.
    match requested {
        EncoderArg::X264 => {}
        EncoderArg::Mf => push(EncoderKind::X264, false),
        _ => {
            push(EncoderKind::Mf, false);
            push(EncoderKind::X264, false);
        }
    }
    result
}

fn run_probe(
    ffmpeg: &Path,
    display: &DisplayInfo,
    fps: u32,
    bitrate_mbps: u32,
    kind: EncoderKind,
    gpu: bool,
) -> Result<(), String> {
    let mut command = build_command(
        ffmpeg,
        display,
        fps,
        bitrate_mbps,
        kind,
        gpu,
        true,
        display.rect.width as u32,
        display.rect.height as u32,
    );
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(priority::FFMPEG_CREATION_FLAGS);
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start FFmpeg: {e}"))?;
    let stderr = child.stderr.take();
    let stderr_reader = stderr.map(|stderr| {
        thread::spawn(move || {
            let mut text = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut text);
            text
        })
    });

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stderr = stderr_reader
                    .map(|handle| handle.join().unwrap_or_default())
                    .unwrap_or_default();
                if status.success() {
                    return Ok(());
                }
                return Err(clean_tail(&stderr));
            }
            Ok(None) => {
                if start.elapsed() > Duration::from_secs(15) {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(handle) = stderr_reader {
                        let _ = handle.join();
                    }
                    return Err("probe timed out after 15 seconds".to_string());
                }
                thread::sleep(Duration::from_millis(40));
            }
            Err(error) => return Err(format!("could not poll FFmpeg: {error}")),
        }
    }
}

fn clean_tail(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        "FFmpeg exited without a diagnostic".to_string()
    } else {
        lines[lines.len().saturating_sub(4)..].join("\n")
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text)
}

pub fn spawn_capture(
    ffmpeg: &Path,
    display: &DisplayInfo,
    fps: u32,
    bitrate_mbps: u32,
    plan: &EncodePlan,
    encode_width: u32,
    encode_height: u32,
) -> Result<Capture> {
    let mut command = build_command(
        ffmpeg,
        display,
        fps,
        bitrate_mbps,
        plan.kind,
        plan.gpu,
        false,
        encode_width,
        encode_height,
    );
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // The encoder and capture graph must keep running when other
        // processes saturate the machine. CREATE_NO_WINDOW also prevents a
        // flashing console when the host is launched by the tray app.
        .creation_flags(priority::FFMPEG_CREATION_FLAGS);

    let mut child = command
        .spawn()
        .with_context(|| format!("Could not start FFmpeg ({})", ffmpeg.display()))?;

    let stdout = child.stdout.take().context("FFmpeg stdout was not piped")?;
    let stderr = child.stderr.take().context("FFmpeg stderr was not piped")?;

    let stderr_thread = thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            match line {
                Ok(line) if !line.trim().is_empty() => eprintln!("[ffmpeg] {line}"),
                _ => break,
            }
        }
    });

    let (sender, receiver) = mpsc::sync_channel::<Result<AccessUnit, String>>(1);
    let parser_thread = thread::spawn(move || {
        // Wake as soon as FFmpeg has a frame ready instead of waiting for the
        // scheduler to get around to a normal-priority reader.
        priority::boost_reader_thread();
        let mut parser = H264Parser::new();
        let mut reader = BufReader::with_capacity(512 * 1024, stdout);
        let mut chunk = vec![0u8; 128 * 1024];

        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    for access_unit in parser.push(&chunk[..count]) {
                        if sender.send(Ok(access_unit)).is_err() {
                            return;
                        }
                    }
                }
                Err(error) => {
                    let _ = sender.send(Err(format!("FFmpeg read error: {error}")));
                    return;
                }
            }
        }

        for access_unit in parser.flush() {
            if sender.send(Ok(access_unit)).is_err() {
                return;
            }
        }
        let _ = sender.send(Err("FFmpeg capture ended".to_string()));
    });

    Ok(Capture {
        child,
        receiver,
        parser_thread,
        stderr_thread,
    })
}

fn build_command(
    ffmpeg: &Path,
    display: &DisplayInfo,
    fps: u32,
    bitrate_mbps: u32,
    kind: EncoderKind,
    gpu: bool,
    probe: bool,
    encode_width: u32,
    encode_height: u32,
) -> Command {
    let mut command = Command::new(ffmpeg);
    let bitrate = format!("{bitrate_mbps}M");
    // Keep the VBV buffer small so one congested moment cannot add hundreds of
    // milliseconds of encoder queueing.
    let buffer = format!("{}M", (bitrate_mbps / 4).max(1));
    let fps = fps.max(1);
    // One keyframe per second keeps recovery from a congested moment short
    // without spending much bandwidth.
    let gop = fps.clamp(15, 60).to_string();
    let qsv_gpu = kind == EncoderKind::Qsv && gpu;

    let source_width = display.rect.width.max(2) as u32;
    let source_height = display.rect.height.max(2) as u32;
    let needs_scale = encode_width != source_width || encode_height != source_height;
    let filter = if qsv_gpu {
        // d3d11va -> qsv mapping keeps the BGRA frames on the GPU. scale_qsv
        // does the resize and NV12 conversion in the Quick Sync engine.
        if needs_scale {
            format!(
                "hwmap=derive_device=qsv,format=qsv,scale_qsv={encode_width}:{encode_height}"
            )
        } else {
            "hwmap=derive_device=qsv,format=qsv".to_string()
        }
    } else if needs_scale {
        format!(
            "hwdownload,format=bgra,scale={encode_width}:{encode_height}:flags=fast_bilinear,format=nv12"
        )
    } else {
        "hwdownload,format=bgra,format=nv12".to_string()
    };

    command
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg(if probe { "error" } else { "warning" })
        .arg("-nostdin")
        .arg("-nostats")
        // Do not let FFmpeg's demuxer/muxer buffer frames ahead.
        .arg("-fflags")
        .arg("+nobuffer")
        .arg("-flags")
        .arg("+low_delay")
        .arg("-filter_threads")
        .arg("1");

    if qsv_gpu {
        command
            .arg("-init_hw_device")
            .arg("d3d11va=dx")
            .arg("-init_hw_device")
            .arg("qsv=qs@dx")
            .arg("-filter_hw_device")
            .arg("qs");
    }

    command
        .arg("-f")
        .arg("lavfi")
        .arg("-i")
        .arg(format!(
            // Keep duplicating frames while the desktop is static. Without
            // this the encoder emits nothing on a still screen, so a decoder
            // waiting for the next IDR (after dropping a congested queue)
            // would show a frozen picture indefinitely.
            "ddagrab=output_idx={}:framerate={}:draw_mouse=1:dup_frames=1",
            display.index,
            fps
        ));

    // h264_mf and the QSV GPU path consume D3D11 frames directly. The
    // downloadable encoders need the CPU filter chain.
    if kind != EncoderKind::Mf {
        command.arg("-vf").arg(filter);
    }

    match kind {
        EncoderKind::Qsv => {
            command.args([
                "-c:v",
                "h264_qsv",
                "-preset",
                "veryfast",
                "-profile:v",
                "high",
                "-b:v",
                &bitrate,
                "-maxrate",
                &bitrate,
                "-bufsize",
                &buffer,
                "-g",
                &gop,
                "-bf",
                "0",
                "-refs",
                "1",
                "-async_depth",
                "1",
                "-look_ahead",
                "0",
                "-forced_idr",
                "1",
                "-scenario",
                "displayremoting",
            ]);
            if qsv_gpu {
                command.args(["-low_power", "0"]);
            }
        }
        EncoderKind::Nvenc => {
            command.args([
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p1",
                "-tune",
                "ull",
                "-profile:v",
                "high",
                "-rc",
                "cbr",
                "-b:v",
                &bitrate,
                "-maxrate",
                &bitrate,
                "-bufsize",
                &buffer,
                "-g",
                &gop,
                "-bf",
                "0",
                "-zerolatency",
                "1",
                "-delay",
                "0",
            ]);
        }
        EncoderKind::Amf => {
            command.args([
                "-c:v", "h264_amf", "-quality", "speed", "-rc", "cbr", "-b:v", &bitrate,
                "-maxrate", &bitrate, "-bufsize", &buffer, "-g", &gop, "-bf", "0",
            ]);
        }
        EncoderKind::Mf => {
            command.args([
                "-c:v",
                "h264_mf",
                "-hw_encoding",
                "true",
                "-rate_control",
                "cbr",
                "-scenario",
                "display_remoting",
                "-quality",
                "50",
                "-b:v",
                &bitrate,
                "-g",
                &gop,
                "-bf",
                "0",
            ]);
        }
        EncoderKind::X264 => {
            command.args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-b:v",
                &bitrate,
                "-maxrate",
                &bitrate,
                "-bufsize",
                &buffer,
                "-g",
                &gop,
                "-bf",
                "0",
                "-pix_fmt",
                "yuv420p",
            ]);
        }
    }

    command.arg("-bsf:v").arg("h264_metadata=aud=insert");

    if probe {
        command.arg("-frames:v").arg("20");
    }

    command
        .arg("-f")
        .arg("h264")
        .arg("-flush_packets")
        .arg("1")
        .arg("pipe:1");
    command
}
