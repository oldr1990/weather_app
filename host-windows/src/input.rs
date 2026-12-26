//! Receives 17-byte Touch / S Pen packets from the Android client over USB TCP
//! and injects them immediately into Windows mapped to the current virtual display bounds.
//!
//! Uses Windows Touch Injection (`InitializeTouchInjection` / `InjectTouchInput`) for
//! multi-touch fingers and Synthetic Pen Injection (`CreateSyntheticPointerDevice` /
//! `InjectSyntheticPointerInput`) for S Pen stylus with pressure & hover, with automatic
//! `SendInput` (`MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`) fallback.

use std::collections::HashMap;
use std::io::Read;
use std::mem::size_of;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_INDIRECT, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, InjectTouchInput, InitializeTouchInjection, POINTER_FLAG_CANCELED,
    POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_NONE,
    POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
    TOUCH_FEEDBACK_INDIRECT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, PEN_FLAG_NONE, PEN_MASK_PRESSURE, PT_PEN, PT_TOUCH, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TOUCH_FLAG_NONE,
    TOUCH_MASK_CONTACTAREA, TOUCH_MASK_PRESSURE,
};

use crate::capture::DisplayBounds;
use crate::protocol::{
    TouchPacket, ACTION_DOWN, ACTION_HOVER, ACTION_MOVE, ACTION_UP, TOOL_FINGER, TOOL_STYLUS,
    TOUCH_PACKET_SIZE,
};

pub fn spawn_input_reader(
    mut stream: TcpStream,
    bounds: Arc<RwLock<DisplayBounds>>,
    stop_flag: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut injector = InputInjector::new();
        let mut buf = [0u8; TOUCH_PACKET_SIZE];

        while !stop_flag.load(Ordering::Relaxed) {
            match stream.read_exact(&mut buf) {
                Ok(()) => {
                    if let Some(pkt) = TouchPacket::decode(&buf) {
                        let cur_bounds = *bounds.read().unwrap();
                        injector.handle_packet(pkt, cur_bounds);
                    }
                }
                Err(_) => break,
            }
        }
    })
}

struct ActiveTouch {
    x: i32,
    y: i32,
    pressure: u32,
}

struct InputInjector {
    touch_ready: bool,
    pen_device: Option<HSYNTHETICPOINTERDEVICE>,
    active_touches: HashMap<u16, ActiveTouch>,
    pen_down: bool,
}

impl InputInjector {
    fn new() -> Self {
        unsafe {
            let touch_ready = InitializeTouchInjection(10, TOUCH_FEEDBACK_INDIRECT).is_ok();
            let pen_device =
                CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_INDIRECT).ok();
            if !touch_ready {
                eprintln!("[INPUT] Touch injection unavailable; using SendInput mouse fallback.");
            }
            if pen_device.is_none() {
                eprintln!(
                    "[INPUT] Synthetic pen injection unavailable (non-uiAccess); S Pen uses SendInput fallback."
                );
            }
            Self {
                touch_ready,
                pen_device,
                active_touches: HashMap::new(),
                pen_down: false,
            }
        }
    }

    fn handle_packet(&mut self, pkt: TouchPacket, bounds: DisplayBounds) {
        let px = bounds.left
            + (pkt.norm_x.clamp(0.0, 1.0) * (bounds.width().saturating_sub(1)) as f32).round()
                as i32;
        let py = bounds.top
            + (pkt.norm_y.clamp(0.0, 1.0) * (bounds.height().saturating_sub(1)) as f32).round()
                as i32;
        let pressure_1024 = (pkt.pressure.clamp(0.0, 1.0) * 1024.0).round() as u32;

        match pkt.tool_type {
            TOOL_STYLUS => {
                if !self.inject_pen(pkt.action, px, py, pressure_1024) {
                    self.inject_mouse_fallback(pkt.action, px, py);
                }
            }
            TOOL_FINGER | _ => {
                if !self.inject_touch(pkt.action, pkt.pointer_id, px, py, pressure_1024) {
                    // Multi-touch fallback: track primary pointer via SendInput
                    if pkt.pointer_id == 0 || self.active_touches.is_empty() {
                        self.inject_mouse_fallback(pkt.action, px, py);
                    }
                }
            }
        }
    }

    fn inject_touch(
        &mut self,
        action: u8,
        pointer_id: u16,
        px: i32,
        py: i32,
        pressure: u32,
    ) -> bool {
        if !self.touch_ready {
            return false;
        }

        let mut contacts = Vec::with_capacity(self.active_touches.len() + 1);

        match action {
            ACTION_DOWN => {
                self.active_touches.insert(
                    pointer_id,
                    ActiveTouch {
                        x: px,
                        y: py,
                        pressure,
                    },
                );
                for (&id, t) in &self.active_touches {
                    let flags = if id == pointer_id {
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    } else {
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    };
                    contacts.push(make_touch_info(id as u32, t.x, t.y, t.pressure, flags));
                }
            }
            ACTION_MOVE => {
                let is_new = !self.active_touches.contains_key(&pointer_id);
                self.active_touches.insert(
                    pointer_id,
                    ActiveTouch {
                        x: px,
                        y: py,
                        pressure,
                    },
                );
                for (&id, t) in &self.active_touches {
                    let flags = if id == pointer_id && is_new {
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    } else {
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    };
                    contacts.push(make_touch_info(id as u32, t.x, t.y, t.pressure, flags));
                }
            }
            ACTION_UP => {
                self.active_touches.remove(&pointer_id);
                contacts.push(make_touch_info(
                    pointer_id as u32,
                    px,
                    py,
                    0,
                    POINTER_FLAG_UP,
                ));
                for (&id, t) in &self.active_touches {
                    contacts.push(make_touch_info(
                        id as u32,
                        t.x,
                        t.y,
                        t.pressure,
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                    ));
                }
            }
            _ => return true,
        }

        if contacts.is_empty() {
            return true;
        }

        unsafe { InjectTouchInput(&contacts).is_ok() }
    }

    fn inject_pen(&mut self, action: u8, px: i32, py: i32, pressure: u32) -> bool {
        let Some(dev) = self.pen_device else {
            return false;
        };

        let flags = match action {
            ACTION_DOWN => {
                self.pen_down = true;
                POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
            }
            ACTION_MOVE => {
                if self.pen_down {
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                } else {
                    self.pen_down = true;
                    POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                }
            }
            ACTION_UP => {
                self.pen_down = false;
                POINTER_FLAG_UP | POINTER_FLAG_INRANGE
            }
            ACTION_HOVER => {
                self.pen_down = false;
                POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE
            }
            _ => POINTER_FLAG_NONE | POINTER_FLAG_CANCELED,
        };

        let pen_info = POINTER_PEN_INFO {
            pointerInfo: POINTER_INFO {
                pointerType: PT_PEN,
                pointerId: 0,
                pointerFlags: flags,
                ptPixelLocation: POINT { x: px, y: py },
                ..Default::default()
            },
            penFlags: PEN_FLAG_NONE,
            penMask: PEN_MASK_PRESSURE,
            pressure: if action == ACTION_HOVER || action == ACTION_UP {
                0
            } else {
                pressure.max(1)
            },
            rotation: 0,
            tiltX: 0,
            tiltY: 0,
        };

        let pti = POINTER_TYPE_INFO {
            r#type: PT_PEN,
            Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen_info },
        };

        unsafe { InjectSyntheticPointerInput(dev, &[pti]).is_ok() }
    }

    fn inject_mouse_fallback(&self, action: u8, px: i32, py: i32) {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

            let abs_x = (((px - vx) as f64 / vw as f64) * 65535.0).round() as i32;
            let abs_y = (((py - vy) as f64 / vh as f64) * 65535.0).round() as i32;

            let mut flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
            match action {
                ACTION_DOWN => flags |= MOUSEEVENTF_LEFTDOWN,
                ACTION_UP => flags |= MOUSEEVENTF_LEFTUP,
                ACTION_MOVE | ACTION_HOVER => {}
                _ => return,
            }

            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: abs_x,
                        dy: abs_y,
                        mouseData: 0,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let _ = SendInput(&[input], size_of::<INPUT>() as i32);
        }
    }
}

impl Drop for InputInjector {
    fn drop(&mut self) {
        if let Some(dev) = self.pen_device.take() {
            unsafe {
                DestroySyntheticPointerDevice(dev);
            }
        }
    }
}

fn make_touch_info(
    id: u32,
    px: i32,
    py: i32,
    pressure: u32,
    flags: windows::Win32::UI::Input::Pointer::POINTER_FLAGS,
) -> POINTER_TOUCH_INFO {
    POINTER_TOUCH_INFO {
        pointerInfo: POINTER_INFO {
            pointerType: PT_TOUCH,
            pointerId: id,
            pointerFlags: flags,
            ptPixelLocation: POINT { x: px, y: py },
            ..Default::default()
        },
        touchFlags: TOUCH_FLAG_NONE,
        touchMask: TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE,
        rcContact: RECT {
            left: px - 2,
            top: py - 2,
            right: px + 2,
            bottom: py + 2,
        },
        orientation: 90,
        pressure: pressure.clamp(0, 1024),
        ..Default::default()
    }
}
