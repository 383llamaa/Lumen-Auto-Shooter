#![cfg_attr(windows, windows_subsystem = "windows")] // no console window on Windows

use eframe::egui;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed};
use std::sync::OnceLock;
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

#[cfg(windows)]
mod platform_windows;
#[cfg(windows)]
use platform_windows as platform;

#[cfg(target_os = "linux")]
mod platform_linux;
#[cfg(target_os = "linux")]
use platform_linux as platform;

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("Only Windows and Linux are supported.");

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
static INPUT_FAILED: AtomicBool = AtomicBool::new(false);
static FOCUSED: AtomicBool = AtomicBool::new(true); // is our own window focused?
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
            // Don't click while our own window is focused, otherwise the injected
            // clicks would break dragging sliders / using the GUI.
            if !FOCUSED.load(Relaxed) {
                platform::send_left_click();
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
        FOCUSED.store(ctx.input(|i| i.focused), Relaxed);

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
            if INPUT_FAILED.load(Relaxed) {
                ui.colored_label(egui::Color32::RED, platform::INPUT_ERROR_HELP);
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
    let listener = platform::start();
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

    // Clean shutdown: stop worker, stop input listener, join threads.
    EXIT.store(true, Relaxed);
    wake(false);
    listener.stop();
    let _ = worker_handle.join();
}
