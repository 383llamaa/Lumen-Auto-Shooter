use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::{env, mem, thread, time::Duration};

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::Media::timeBeginPeriod;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// Tag stamped on every click we generate, so we can recognise our own events.
const MAGIC: usize = 0x4C43_4B52;
const LLMHF_INJECTED_FLAG: u32 = 0x01;
const VK_F8_CODE: u32 = 0x77;

static LEFT_DOWN: AtomicBool = AtomicBool::new(false);
static RIGHT_DOWN: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        // Ignore anything synthetic: OS-flagged injected OR carrying our tag.
        let synthetic = (info.flags & LLMHF_INJECTED_FLAG) != 0 || info.dwExtraInfo == MAGIC;
        if !synthetic {
            match wparam.0 as u32 {
                WM_LBUTTONDOWN => LEFT_DOWN.store(true, SeqCst),
                WM_LBUTTONUP => LEFT_DOWN.store(false, SeqCst),
                WM_RBUTTONDOWN => RIGHT_DOWN.store(true, SeqCst),
                WM_RBUTTONUP => RIGHT_DOWN.store(false, SeqCst),
                _ => {}
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

// Observe-only: used just for the F8 kill switch. Never sends or blocks keys.
unsafe extern "system" fn kbd_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && (wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN) {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if kb.vkCode == VK_F8_CODE {
            PostQuitMessage(0);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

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

fn clicker_thread(cps: f64) {
    let interval = Duration::from_secs_f64(1.0 / cps);
    let mut armed = false;
    loop {
        let active = LEFT_DOWN.load(SeqCst) && !RIGHT_DOWN.load(SeqCst);
        if active {
            if !armed {
                // The physical press already clicked once; wait a beat before repeating.
                armed = true;
                thread::sleep(interval);
                continue;
            }
            send_left_click();
            thread::sleep(interval);
        } else {
            armed = false;
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn main() -> windows::core::Result<()> {
    let cps: f64 = env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(15.0).clamp(1.0, 100.0);
    println!("Auto clicker running at {cps} clicks/sec.");
    println!("Hold LEFT to spam. Hold RIGHT to pause. F8 (or Ctrl+C) to exit.");

    unsafe {
        timeBeginPeriod(1); // finer sleep resolution for accurate click rates
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinst, 0)?;
        let kbd_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kbd_proc), hinst, 0)?;

        thread::spawn(move || clicker_thread(cps));

        // Low-level hooks require a message loop on this thread.
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnhookWindowsHookEx(mouse_hook);
        let _ = UnhookWindowsHookEx(kbd_hook);
    }
    println!("Exited cleanly.");
    Ok(())
}
