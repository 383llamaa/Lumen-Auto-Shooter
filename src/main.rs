#![windows_subsystem = "windows"] // no console window

use eframe::egui;
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed};
use std::sync::OnceLock;
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// ---- constants -------------------------------------------------------------
const MAGIC: usize = 0x4C43_4B52; // tag on every click we send
const LLMHF_INJECTED_FLAG: u32 = 0x01; // OS "this event is synthetic" flag
const VK_F8_CODE: u32 = 0x77;

const MODE_LEFT_HOLD: u8 = 0; // hold LEFT to click, RIGHT held pauses
const MODE_RIGHT_HOLD: u8 = 1; // only click while RIGHT is held

// ---- shared state (lock-free, no allocation) ---------------------------------
static ENABLED: AtomicBool = AtomicBool::new(true);
static CPS: AtomicU32 = AtomicU32::new(15);
static MODE: AtomicU8 = AtomicU8::new(MODE_LEFT_HOLD);
static NEED_LEFT: AtomicBool = AtomicBool::new(false);
static LEFT_DOWN: AtomicBool = AtomicBool::new(false);
static RIGHT_DOWN: AtomicBool = AtomicBool::new(false);
static EXIT: AtomicBool = AtomicBool::new(false);
static HOOK_FAILED: AtomicBool = AtomicBool::new(false);
static HOOK_TID: AtomicU32 = AtomicU32::new(0);
static WORKER: OnceLock<Thread> = OnceLock::new();
static CTX: OnceLock<egui::Context> = OnceLock::new();

fn is_active() -> bool {
    if !ENABLED.load(Relaxed) {
        return false;
    }
    let l = LEFT_DOWN.load(Relaxed);
    let r = RIGHT_DOWN.load(Relaxed);
    match MODE.load(Relaxed) {
        MODE_RIGHT_HOLD => r && (!NEED_LEFT.load(Relaxed) || l),
        _ => l && !r,
    }
}

/// Wake the clicker thread and ask the GUI to redraw (only called on real state changes).
fn wake(repaint: bool) {
    if let Some(t) = WORKER.get() {
        t.unpark();
    }
    if repaint {
        if let Some(c) = CTX.get() {
            c.request_repaint();
        }
    }
}

// ---- hooks -------------------------------------------------------------------
unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        // Feedback-loop guard: ignore OS-flagged injected events AND anything carrying our tag.
        let synthetic = (info.flags & LLMHF_INJECTED_FLAG) != 0 || info.dwExtraInfo == MAGIC;
        if !synthetic {
            let changed = match wparam.0 as u32 {
                WM_LBUTTONDOWN => { LEFT_DOWN.store(true, Relaxed); true }
                WM_LBUTTONUP => { LEFT_DOWN.store(false, Relaxed); true }
                WM_RBUTTONDOWN => { RIGHT_DOWN.store(true, Relaxed); true }
                WM_RBUTTONUP => { RIGHT_DOWN.store(false, Relaxed); true }
                _ => false,
            };
            if changed {
                wake(true);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

// Observe-only: F8 kill switch. Never sends, blocks or modifies keys.
unsafe extern "system" fn kbd_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && (wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN) {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if kb.vkCode == VK_F8_CODE {
            EXIT.store(true, Relaxed);
            wake(true);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

fn hook_thread() {
    unsafe {
        let hinst: HINSTANCE = match GetModuleHandleW(None) {
            Ok(h) => h.into(),
            Err(_) => { HOOK_FAILED.store(true, Relaxed); return; }
        };
        let mh = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinst, 0);
        let kh = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kbd_proc), hinst, 0);
        if mh.is_err() || kh.is_err() {
            HOOK_FAILED.store(true, Relaxed);
        }

        // Make sure this thread has a message queue before publishing its id.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        HOOK_TID.store(GetCurrentThreadId(), Relaxed);

        // Low-level hooks need a message loop on the thread that installed them.
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if let Ok(h) = mh { let _ = UnhookWindowsHookEx(h); }
        if let Ok(h) = kh { let _ = UnhookWindowsHookEx(h); }
    }
}

// ---- clicker -----------------------------------------------------------------
fn send_left_click() {
    let make = |flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: flags, time: 0, dwExtraInfo: MAGIC },
        },
    };
    let inputs = [make(MOUSEEVENTF_LEFTDOWN), make(MOUSEEVENTF_LEFTUP)];
    unsafe {
        SendInput(&inputs, mem::size_of::<INPUT>() as i32);
    }
}

/// Don't click while this app's own window is focused, otherwise the injected
/// clicks would break dragging sliders / using the GUI.
fn own_window_focused() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid as *mut u32));
        pid == GetCurrentProcessId()
    }
}

fn worker() {
    let mut next: Option<Instant> = None;
    while !EXIT.load(Relaxed) {
        if is_active() {
            let interval = Duration::from_secs_f64(1.0 / CPS.load(Relaxed).max(1) as f64);
            let now = Instant::now();
            let due = *next.get_or_insert(now + interval);
            if now < due {
                // Sleeps, but wakes instantly if a button state changes.
                thread::park_timeout(due - now);
                continue; // re-check state before clicking
            }
            if !own_window_focused() {
                send_left_click();
            }
            let mut n = due + interval; // fixed cadence, no drift
            if n < Instant::now() {
                n = Instant::now() + interval; // fell behind: resync
            }
            next = Some(n);
        } else {
            next = None;
            thread::park(); // fully idle: 0% CPU until a button event wakes us
        }
    }
}

// ---- GUI ---------------------------------------------------------------------
struct App {
    enabled: bool,
    cps: u32,
    mode: u8,
    need_left: bool,
}

impl App {
    fn new() -> Self {
        Self { enabled: true, cps: 15, mode: MODE_LEFT_HOLD, need_left: false }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if EXIT.load(Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Left Auto Clicker");
            ui.separator();

            let mut changed = false;
            changed |= ui.checkbox(&mut self.enabled, "Enabled").changed();
            ui.horizontal(|ui| {
                ui.label("Clicks per second");
                changed |= ui.add(egui::Slider::new(&mut self.cps, 1..=100)).changed();
            });

            ui.add_space(4.0);
            ui.label("Mode");
            changed |= ui
                .radio_value(&mut self.mode, MODE_LEFT_HOLD, "Hold LEFT to click (holding RIGHT pauses)")
                .changed();
            changed |= ui
                .radio_value(&mut self.mode, MODE_RIGHT_HOLD, "Only click while RIGHT is held")
                .changed();
            if self.mode == MODE_RIGHT_HOLD {
                changed |= ui
                    .checkbox(&mut self.need_left, "...and only if LEFT is also held")
                    .changed();
            }

            if changed {
                ENABLED.store(self.enabled, Relaxed);
                CPS.store(self.cps, Relaxed);
                MODE.store(self.mode, Relaxed);
                NEED_LEFT.store(self.need_left, Relaxed);
                wake(false);
            }

            ui.separator();
            let l = LEFT_DOWN.load(Relaxed);
            let r = RIGHT_DOWN.load(Relaxed);
            ui.label(format!(
                "Left: {}    Right: {}",
                if l { "DOWN" } else { "up" },
                if r { "DOWN" } else { "up" }
            ));
            if HOOK_FAILED.load(Relaxed) {
                ui.colored_label(egui::Color32::RED, "Could not install mouse/keyboard hooks.");
            } else if is_active() {
                ui.colored_label(egui::Color32::LIGHT_GREEN, "Status: CLICKING");
            } else if self.enabled {
                ui.label("Status: waiting");
            } else {
                ui.label("Status: disabled");
            }

            ui.add_space(4.0);
            ui.small("F8 = exit. Only left clicks are ever sent.\nClicking pauses while this window is focused.");
        });
    }
}

fn main() {
    unsafe {
        timeBeginPeriod(1); // accurate click timing; undone on exit
    }

    let hook = thread::spawn(hook_thread);
    let worker_handle = thread::spawn(worker);
    let _ = WORKER.set(worker_handle.thread().clone());

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([360.0, 320.0])
            .with_resizable(false),
        ..Default::default()
    };
    let _ = eframe::run_native(
        "Left Auto Clicker",
        options,
        Box::new(|cc| {
            let _ = CTX.set(cc.egui_ctx.clone());
            Ok(Box::new(App::new()))
        }),
    );

    // Clean shutdown: stop worker, end hook message loop (which unhooks), join threads.
    EXIT.store(true, Relaxed);
    wake(false);
    let tid = HOOK_TID.load(Relaxed);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    let _ = worker_handle.join();
    let _ = hook.join();
    unsafe {
        timeEndPeriod(1);
    }
}
