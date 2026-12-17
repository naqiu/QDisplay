use crate::display::ScreenRect;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT,
};
use windows::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectTouchInput, POINTER_FLAGS, POINTER_TOUCH_INFO,
    TOUCH_FEEDBACK_NONE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, PT_TOUCH, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

const MAX_CONTACTS: u32 = 10;

// POINTER_FLAGS values (avoid depending on generated bitflag operators).
// Do not set POINTER_FLAG_PRIMARY here: InjectTouchInput rejects it with
// ERROR_INVALID_PARAMETER (87) on touch contacts.
const PF_INRANGE: u32 = 0x0000_0002;
const PF_INCONTACT: u32 = 0x0000_0004;
const PF_DOWN: u32 = 0x0001_0000;
const PF_UPDATE: u32 = 0x0002_0000;
const PF_UP: u32 = 0x0004_0000;

// TOUCH_MASK_CONTACTAREA (0x1) | TOUCH_MASK_PRESSURE (0x4).
// (0x2 is TOUCH_MASK_ORIENTATION, not pressure.)
const TOUCH_MASK_CONTACTAREA_AND_PRESSURE: u32 = 0x0000_0005;

fn touch_available() -> bool {
    static INIT: OnceLock<bool> = OnceLock::new();
    *INIT.get_or_init(|| unsafe {
        InitializeTouchInjection(MAX_CONTACTS, TOUCH_FEEDBACK_NONE).is_ok()
    })
}

#[derive(Clone, Copy)]
struct Contact {
    x: i32,
    y: i32,
    pressure: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContactAction {
    Down,
    Move,
    Up,
    Cancel,
}

pub struct InputInjector {
    rect: ScreenRect,
    mouse_only: bool,
    touch_ok: bool,
    contacts: HashMap<u32, Contact>,
    mouse_down: bool,
    warned_touch_failure: bool,
    touch_failures: u8,
    mouse_fallback: bool,
    last_mouse_x: i32,
    last_mouse_y: i32,
    debug: bool,
}

impl InputInjector {
    pub fn new(rect: ScreenRect, mouse_only: bool) -> Self {
        let touch_ok = !mouse_only && touch_available();
        if !mouse_only && !touch_ok {
            eprintln!("[input] Touch injection is unavailable; falling back to mouse events.");
        }
        Self {
            rect,
            mouse_only,
            touch_ok,
            contacts: HashMap::new(),
            mouse_down: false,
            warned_touch_failure: false,
            touch_failures: 0,
            mouse_fallback: false,
            last_mouse_x: rect.left + rect.width / 2,
            last_mouse_y: rect.top + rect.height / 2,
            debug: std::env::var_os("QDISPLAY_DEBUG_INPUT").is_some(),
        }
    }

    pub fn handle(&mut self, value: &Value) {
        match value.get("type").and_then(Value::as_str) {
            Some("touch") => self.handle_touch(value),
            Some("mouse") => self.handle_mouse(value),
            _ => {}
        }
    }

    fn handle_touch(&mut self, value: &Value) {
        let action = value.get("action").and_then(Value::as_str).unwrap_or("");
        let id = value.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
        let x = value.get("x").and_then(Value::as_f64).unwrap_or(0.5);
        let y = value.get("y").and_then(Value::as_f64).unwrap_or(0.5);
        let pressure = value.get("p").and_then(Value::as_f64).unwrap_or(0.5);

        if self.debug {
            eprintln!("[input] touch action={action} id={id} x={x:.3} y={y:.3} p={pressure:.2}");
        }

        if self.mouse_only || !self.touch_ok || self.mouse_fallback {
            // If a touch gesture failed midway, the rest of that gesture is
            // replayed as a mouse button (up/cancel releases it). A fresh
            // gesture tries real touch injection again.
            self.mouse_from_touch(action, x, y);
            if action == "up" || action == "cancel" {
                self.mouse_fallback = false;
            }
            return;
        }

        match action {
            "down" => {
                if self.contacts.len() >= MAX_CONTACTS as usize {
                    return;
                }
                let (px, py) = self.map(x, y);
                self.contacts.insert(
                    id,
                    Contact {
                        x: px,
                        y: py,
                        pressure: pressure_to_raw(pressure),
                    },
                );
                if let Err(error) = self.send_contacts_retry(Some(id), ContactAction::Down) {
                    self.touch_failed(action, x, y, &error);
                } else {
                    self.touch_failures = 0;
                }
            }
            "move" => {
                let (px, py) = self.map(x, y);
                if let Some(contact) = self.contacts.get_mut(&id) {
                    contact.x = px;
                    contact.y = py;
                    contact.pressure = pressure_to_raw(pressure);
                } else {
                    return;
                }
                if let Err(error) = self.send_contacts_retry(None, ContactAction::Move) {
                    self.touch_failed(action, x, y, &error);
                }
            }
            "up" => {
                // The second finger's UP may arrive after a multi-touch gesture
                // was already released as a whole.
                if !self.contacts.contains_key(&id) {
                    return;
                }
                let (px, py) = self.map(x, y);
                if let Some(contact) = self.contacts.get_mut(&id) {
                    contact.x = px;
                    contact.y = py;
                }
                // Windows touch injection accepts lifting one finger first, but
                // then rejects the UP of the last remaining contact from that
                // multi-touch gesture with ERROR_INVALID_PARAMETER (87), which
                // used to break touch mode until the session ended. Lift every
                // active contact together instead.
                if self.contacts.len() > 1 {
                    if let Err(error) = self.send_contacts_retry(None, ContactAction::Cancel) {
                        self.touch_failed(action, x, y, &error);
                    } else {
                        self.touch_failures = 0;
                    }
                    self.contacts.clear();
                } else {
                    if let Err(error) = self.send_contacts_retry(Some(id), ContactAction::Up) {
                        self.touch_failed(action, x, y, &error);
                    } else {
                        self.touch_failures = 0;
                    }
                    self.contacts.remove(&id);
                }
            }
            "cancel" => {
                // Cancel must lift every active contact; otherwise Windows keeps
                // the touch stuck down and subsequent gestures fail.
                if self.touch_ok && !self.contacts.is_empty() {
                    if let Err(error) = self.send_contacts_retry(None, ContactAction::Cancel) {
                        eprintln!("[input] Touch cancel release failed ({error}); clearing state.");
                    }
                }
                self.contacts.clear();
                self.mouse_fallback = false;
                if self.mouse_down {
                    self.send_mouse_button(false, false);
                    self.mouse_down = false;
                }
            }
            _ => {}
        }
    }

    fn handle_mouse(&mut self, value: &Value) {
        let action = value.get("action").and_then(Value::as_str).unwrap_or("");
        let x = value.get("x").and_then(Value::as_f64).unwrap_or(0.5);
        let y = value.get("y").and_then(Value::as_f64).unwrap_or(0.5);
        let wheel = value.get("wheel").and_then(Value::as_i64).unwrap_or(0) as i32;

        match action {
            "move" => self.move_mouse(x, y),
            "down" => {
                self.move_mouse(x, y);
                self.send_mouse_button(true, false);
                self.mouse_down = true;
            }
            "up" => {
                self.move_mouse(x, y);
                self.send_mouse_button(false, false);
                self.mouse_down = false;
            }
            "rightclick" => {
                self.move_mouse(x, y);
                self.send_mouse_button(true, true);
                self.send_mouse_button(false, true);
            }
            "wheel" => {
                self.move_mouse(x, y);
                self.send_wheel(wheel);
            }
            _ => {}
        }
    }

    fn touch_failed(&mut self, action: &str, x: f64, y: f64, error: &windows::core::Error) {
        self.contacts.clear();
        self.touch_failures = self.touch_failures.saturating_add(1);
        if !self.warned_touch_failure {
            self.warned_touch_failure = true;
            eprintln!("[input] Touch injection failed ({error}); using the mouse for this gesture.");
        }
        if self.touch_failures >= 3 {
            if self.touch_ok {
                eprintln!(
                    "[input] Touch injection keeps failing ({error}); falling back to the mouse for this session."
                );
            }
            self.touch_ok = false;
            self.mouse_fallback = false;
        } else {
            // Finish only this gesture with the mouse, then retry touch on the
            // next fresh contact.
            self.mouse_fallback = action != "up" && action != "cancel";
        }
        self.mouse_from_touch(action, x, y);
    }

    fn mouse_from_touch(&mut self, action: &str, x: f64, y: f64) {
        match action {
            "down" => {
                self.move_mouse(x, y);
                self.send_mouse_button(true, false);
                self.mouse_down = true;
            }
            "move" => {
                self.move_mouse(x, y);
            }
            "up" => {
                self.move_mouse(x, y);
                self.send_mouse_button(false, false);
                self.mouse_down = false;
            }
            "cancel" => {
                if self.mouse_down {
                    self.send_mouse_button(false, false);
                    self.mouse_down = false;
                }
            }
            _ => {}
        }
    }

    fn map(&self, x: f64, y: f64) -> (i32, i32) {
        let nx = x.clamp(0.0, 1.0);
        let ny = y.clamp(0.0, 1.0);
        let px = self.rect.left + (nx * (self.rect.width.saturating_sub(1)) as f64).round() as i32;
        let py = self.rect.top + (ny * (self.rect.height.saturating_sub(1)) as f64).round() as i32;
        (px, py)
    }

    /// Windows touch injection sometimes rejects the first frame after a
    /// multi-touch gesture ended (ERROR_INVALID_PARAMETER) even though the next
    /// identical call succeeds. Retry once before falling back to the mouse.
    fn send_contacts_retry(
        &self,
        target: Option<u32>,
        action: ContactAction,
    ) -> windows::core::Result<()> {
        match self.send_contacts(target, action) {
            Ok(()) => Ok(()),
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(5));
                self.send_contacts(target, action)
            }
        }
    }

    fn send_contacts(
        &self,
        target: Option<u32>,
        action: ContactAction,
    ) -> windows::core::Result<()> {
        if self.contacts.is_empty() {
            return Ok(());
        }
        let mut infos: Vec<POINTER_TOUCH_INFO> = Vec::with_capacity(self.contacts.len());
        let cancel_all = action == ContactAction::Cancel;

        for (&id, contact) in &self.contacts {
            let mut flags = PF_INRANGE;
            if cancel_all {
                // Lifting every contact in the gesture (pointer cancel).
                flags |= PF_UP;
            } else if Some(id) == target {
                match action {
                    ContactAction::Down => {
                        flags |= PF_DOWN | PF_INCONTACT;
                    }
                    ContactAction::Move => {
                        flags |= PF_UPDATE | PF_INCONTACT;
                    }
                    ContactAction::Up | ContactAction::Cancel => {
                        flags |= PF_UP;
                    }
                }
            } else {
                flags |= PF_UPDATE | PF_INCONTACT;
            }

            let mut info: POINTER_TOUCH_INFO = unsafe { std::mem::zeroed() };
            info.pointerInfo.pointerType = PT_TOUCH;
            info.pointerInfo.pointerId = id;
            info.pointerInfo.pointerFlags = POINTER_FLAGS(flags);
            info.pointerInfo.ptPixelLocation = POINT {
                x: contact.x,
                y: contact.y,
            };
            info.touchFlags = 0;
            info.touchMask = TOUCH_MASK_CONTACTAREA_AND_PRESSURE;
            info.rcContact = RECT {
                left: contact.x - 2,
                top: contact.y - 2,
                right: contact.x + 2,
                bottom: contact.y + 2,
            };
            info.pressure = contact.pressure;
            infos.push(info);
        }

        unsafe { InjectTouchInput(&infos) }
    }

    fn move_mouse(&mut self, x: f64, y: f64) {
        let (px, py) = self.map(x, y);
        self.last_mouse_x = px;
        self.last_mouse_y = py;

        let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1);
        let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1);

        let ax = (((px - vx) as f64 / (vw - 1).max(1) as f64) * 65535.0)
            .round()
            .clamp(0.0, 65535.0) as i32;
        let ay = (((py - vy) as f64 / (vh - 1).max(1) as f64) * 65535.0)
            .round()
            .clamp(0.0, 65535.0) as i32;

        send_mouse_input(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ax,
            ay,
            0,
        );

        if self.debug {
            eprintln!("[input] mouse {px},{py} -> absolute {ax},{ay}");
        }
    }

    fn send_mouse_button(&mut self, down: bool, right: bool) {
        let flags = match (down, right) {
            (true, false) => MOUSEEVENTF_LEFTDOWN,
            (false, false) => MOUSEEVENTF_LEFTUP,
            (true, true) => MOUSEEVENTF_RIGHTDOWN,
            (false, true) => MOUSEEVENTF_RIGHTUP,
        };
        send_mouse_input(flags, 0, 0, 0);
    }

    fn send_wheel(&mut self, steps: i32) {
        let steps = steps.clamp(-20, 20);
        if steps != 0 {
            send_mouse_input(MOUSEEVENTF_WHEEL, 0, 0, steps * 120);
        }
    }
}

impl Drop for InputInjector {
    fn drop(&mut self) {
        if self.mouse_down {
            self.send_mouse_button(false, false);
        }
        if self.touch_ok && !self.contacts.is_empty() {
            let _ = self.send_contacts(None, ContactAction::Cancel);
        }
    }
}

fn pressure_to_raw(pressure: f64) -> u32 {
    (pressure.clamp(0.0, 1.0) * 1024.0).round() as u32
}

fn send_mouse_input(
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    dx: i32,
    dy: i32,
    data: i32,
) {
    let mut input: INPUT = unsafe { std::mem::zeroed() };
    input.r#type = INPUT_MOUSE;
    input.Anonymous.mi = MOUSEINPUT {
        dx,
        dy,
        mouseData: data as u32,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: 0,
    };
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}
