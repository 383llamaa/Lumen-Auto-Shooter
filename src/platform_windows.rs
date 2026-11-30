//! Windows backend: low-level mouse/keyboard hooks + SendInput.

use std::mem;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{wake, EXIT, INPUT_FAILED, LEFT_DOWN, RIGHT_DOWN};

pub const INPUT_ERROR_HELP: &str = "Could not install mouse/keyboard hooks.";

const MAGIC: usize = 0x4C43_4B52; // tag on every click we send
const LLMHF_INJECTED_FLAG: u32 = 0x01; // OS "this event is synthetic" flag
const VK_F8_CODE: u32 = 0x77;

static HOOK_TID: AtomicU32 = AtomicU32::new(0);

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
            Err(_) => { INPUT_FAILED.store(true, Relaxed); return; }
        };
        let mh = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinst, 0);
        let kh = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kbd_proc), hinst, 0);
        if mh.is_err() || kh.is_err() {
            INPUT_FAILED.store(true, Relaxed);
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

pub fn send_left_click() {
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

pub struct Listener {
    hook: JoinHandle<()>,
}

pub fn start() -> Listener {
    unsafe {
        timeBeginPeriod(1); // accurate click timing; undone in stop()
    }
    Listener { hook: thread::spawn(hook_thread) }
}

impl Listener {
    pub fn stop(self) {
        // Wait briefly for the hook thread to publish its id (or to have exited early).
        while HOOK_TID.load(Relaxed) == 0 && !self.hook.is_finished() {
            thread::sleep(Duration::from_millis(1));
        }
        let tid = HOOK_TID.load(Relaxed);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        let _ = self.hook.join();
        unsafe {
            timeEndPeriod(1);
        }
    }
}
