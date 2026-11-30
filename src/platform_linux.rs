//! Linux backend: reads physical input via evdev (/dev/input/event*) and clicks via
//! a uinput virtual mouse. Works on X11 and Wayland.
//!
//! Feedback-loop guard: our synthetic clicks come from our own virtual device, and we
//! never open/read that device, so they can never be mistaken for physical input.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};
use std::thread;

use evdev::uinput::{VirtualDevice, VirtualDeviceBuilder};
use evdev::{AttributeSet, Device, EventType, InputEvent, Key, RelativeAxisType};

use crate::{wake, EXIT, INPUT_FAILED, LEFT_DOWN, RIGHT_DOWN};

pub const INPUT_ERROR_HELP: &str =
    "Cannot access /dev/input or /dev/uinput. Run with sudo, or add your user to the 'input' group (see README).";

const VDEV_NAME: &str = "left-autoclicker-virtual";

static VDEV: OnceLock<Mutex<VirtualDevice>> = OnceLock::new();

fn build_virtual_mouse() -> std::io::Result<VirtualDevice> {
    let mut keys = AttributeSet::<Key>::new();
    keys.insert(Key::BTN_LEFT);
    // REL_X/REL_Y make desktop input stacks (libinput) treat it as a real mouse.
    let mut rel = AttributeSet::<RelativeAxisType>::new();
    rel.insert(RelativeAxisType::REL_X);
    rel.insert(RelativeAxisType::REL_Y);
    VirtualDeviceBuilder::new()?
        .name(VDEV_NAME)
        .with_keys(&keys)?
        .with_relative_axes(&rel)?
        .build()
}

pub fn send_left_click() {
    if let Some(m) = VDEV.get() {
        if let Ok(mut d) = m.lock() {
            let _ = d.emit(&[InputEvent::new(EventType::KEY, Key::BTN_LEFT.code(), 1)]);
            let _ = d.emit(&[InputEvent::new(EventType::KEY, Key::BTN_LEFT.code(), 0)]);
        }
    }
}

fn read_loop(mut dev: Device) {
    loop {
        match dev.fetch_events() {
            Ok(events) => {
                for ev in events {
                    // Only key/button events; value 2 is key auto-repeat, ignore it.
                    if ev.event_type() != EventType::KEY || ev.value() == 2 {
                        continue;
                    }
                    let down = ev.value() == 1;
                    let code = ev.code();
                    if code == Key::BTN_LEFT.code() {
                        LEFT_DOWN.store(down, Relaxed);
                        wake(true);
                    } else if code == Key::BTN_RIGHT.code() {
                        RIGHT_DOWN.store(down, Relaxed);
                        wake(true);
                    } else if code == Key::KEY_F8.code() && down {
                        EXIT.store(true, Relaxed);
                        wake(true);
                    }
                }
            }
            Err(_) => break, // device unplugged / error
        }
    }
}

pub struct Listener;

pub fn start() -> Listener {
    match build_virtual_mouse() {
        Ok(v) => {
            let _ = VDEV.set(Mutex::new(v));
        }
        Err(_) => INPUT_FAILED.store(true, Relaxed),
    }

    let mut readers = 0;
    for (_path, dev) in evdev::enumerate() {
        if dev.name() == Some(VDEV_NAME) {
            continue; // never listen to ourselves
        }
        let wanted = dev.supported_keys().map_or(false, |k| {
            k.contains(Key::BTN_LEFT) || k.contains(Key::BTN_RIGHT) || k.contains(Key::KEY_F8)
        });
        if wanted {
            readers += 1;
            thread::spawn(move || read_loop(dev));
        }
    }
    if readers == 0 {
        INPUT_FAILED.store(true, Relaxed);
    }
    Listener
}

impl Listener {
    /// Reader threads are blocked in the kernel read; they end when the process exits.
    pub fn stop(self) {}
}
