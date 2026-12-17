//! Scheduling helpers so capture, encode, and socket forwarding still get CPU
//! time when the rest of the PC is under heavy load.

use std::ffi::c_void;
use std::mem::size_of;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, ProcessPowerThrottling, SetPriorityClass,
    SetProcessInformation, SetThreadPriority, ABOVE_NORMAL_PRIORITY_CLASS,
    HIGH_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
};

/// Creation flags for FFmpeg: no console window and high CPU priority.
pub const FFMPEG_CREATION_FLAGS: u32 = 0x0800_0000 | 0x0000_0080; // CREATE_NO_WINDOW | HIGH_PRIORITY_CLASS

/// Raise the host process above normal applications and opt out of Windows
/// EcoQoS / power throttling, which otherwise slows background apps down when
/// the machine is busy or on battery.
pub fn boost_process() {
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const c_void,
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

/// Give the thread that forwards encoded video to the socket a higher share of
/// CPU than ordinary work on the same machine.
pub fn boost_stream_thread() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// Parser/reader threads should wake immediately when FFmpeg produces a frame.
pub fn boost_reader_thread() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

/// Give every process with this executable name (for example `adb.exe`) a
/// higher CPU priority. The adb server forwards USB traffic for QDisplay, so
/// starving it when the PC is busy adds transport latency.
pub fn boost_named_processes(exe_name: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SET_INFORMATION};

    let target: Vec<u16> = OsStr::new(exe_name).encode_wide().collect();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                if entry.szExeFile[..len] == target[..] && entry.th32ProcessID != 0 {
                    if let Ok(process) =
                        OpenProcess(PROCESS_SET_INFORMATION, false, entry.th32ProcessID)
                    {
                        let _ = SetPriorityClass(process, HIGH_PRIORITY_CLASS);
                        let _ = CloseHandle(process);
                    }
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
}

/// Keep the tray/UI process responsive rather than competing with the host.
pub fn set_above_normal_process() {
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
    }
}
