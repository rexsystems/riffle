use super::OnKey;
use anyhow::{Context, Result};
use std::{
    collections::HashSet,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};
use windows::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentProcessId,
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL},
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_EXTENDED,
            LLKHF_UP, MSG, SetWindowsHookExW, WH_KEYBOARD_LL,
        },
    },
};
use winit::window::Window;

/// Hooks have no room for a context, so there is one per program.
struct Hook {
    on: AtomicBool,
    /// Keys we have taken: their release belongs to us as well, whatever has
    /// happened since.
    taken: Mutex<HashSet<u16>>,
    on_key: OnKey,
    /// Tests type without a window of their own.
    any_window: bool,
}

static HOOK: OnceLock<Hook> = OnceLock::new();

pub struct Grab;

impl Grab {
    pub fn new(_: &Window, on_key: OnKey) -> Result<Self> {
        start(on_key, false)?;
        Ok(Self)
    }

    pub fn set(&mut self, on: bool) {
        if let Some(h) = HOOK.get() {
            h.on.store(on, Relaxed);
        }
    }
}

fn start(on_key: OnKey, any_window: bool) -> Result<()> {
    let hook = Hook { on: AtomicBool::new(false), taken: Mutex::default(), on_key, any_window };
    HOOK.set(hook).ok().context("started twice")?;
    let (ready, started) = mpsc::channel();
    // Windows waits for the hook on every key press of every program. A thread
    // that does nothing else never keeps it waiting, unlike one that draws.
    std::thread::Builder::new().name("keys".into()).spawn(move || {
        // SAFETY: the callback is a plain function that lives forever; a thread
        // with a hook only has to fetch messages.
        unsafe {
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key), None, 0);
            let ok = hook.is_ok();
            let _ = ready.send(hook.map(|_| ()));
            let mut m = MSG::default();
            while ok && GetMessageW(&mut m, None, 0, 0).0 > 0 {}
        }
    })?;
    started.recv_timeout(Duration::from_secs(5)).context("no answer")?.context("Windows refused the keyboard hook")
}

/// Whether Windows itself would act on this key.
fn is_system_key(code: &str, alt: bool, ctrl: bool) -> bool {
    match code {
        "SuperLeft" | "SuperRight" | "ContextMenu" | "PrintScreen" => true,
        "Tab" | "F4" | "Space" => alt,
        "Escape" => alt || ctrl,
        _ => false,
    }
}

/// Riffle is in front. Even if it hangs, other programs keep their keys.
fn in_front() -> bool {
    let mut process = 0;
    // SAFETY: a valid place for the answer; no window gives 0.
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process));
        process == GetCurrentProcessId()
    }
}

unsafe extern "system" fn key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Windows passes a KBDLLHOOKSTRUCT for non-negative codes.
    unsafe {
        if code >= 0
            && let Some(h) = HOOK.get()
        {
            let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
            if take(h, k) {
                return LRESULT(1);
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}

/// Decides about one key event; true keeps it from everyone else.
fn take(h: &Hook, k: &KBDLLHOOKSTRUCT) -> bool {
    let extended = k.flags.contains(LLKHF_EXTENDED);
    let scan = (k.scanCode as u16 & 0xFF) | if extended { 0xE000 } else { 0 };
    let Some(info) = riffle_proto::keys::KEYS.iter().find(|i| i.scan == scan) else { return false };
    let mut taken = h.taken.lock().unwrap_or_else(|e| e.into_inner());
    if k.flags.contains(LLKHF_UP) {
        let ours = taken.remove(&info.hid);
        if ours {
            (h.on_key)(info.hid, false);
        }
        return ours;
    }
    // SAFETY: no pointers involved.
    let ctrl = unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) } < 0;
    if !h.on.load(Relaxed) || !is_system_key(info.code, k.flags.contains(LLKHF_ALTDOWN), ctrl) || !(h.any_window || in_front()) {
        return false;
    }
    if taken.insert(info.hid) {
        (h.on_key)(info.hid, true);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    fn press(scan: u16, down: bool) {
        let mut flags = KEYEVENTF_SCANCODE;
        if scan >> 8 != 0 {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        let ki = KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: scan & 0xFF, dwFlags: flags, time: 0, dwExtraInfo: 0 };
        let input = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } };
        // SAFETY: one valid INPUT.
        assert_eq!(unsafe { SendInput(&[input], size_of::<INPUT>() as i32) }, 1);
        std::thread::sleep(Duration::from_millis(30));
    }

    /// Presses real keys, so it needs a desktop.
    #[test]
    #[ignore = "types on this computer"]
    fn takes_the_right_keys() {
        const ALT: u16 = 0x38;
        const TAB: u16 = 0x0F;
        const WIN: u16 = 0xE05B;
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        start(Box::new(move |hid, down| tx.lock().unwrap().send((hid, down)).unwrap()), true).unwrap();
        let hook = HOOK.get().unwrap();
        hook.on.store(true, Relaxed);
        for (k, down) in [(ALT, true), (TAB, true), (TAB, false), (ALT, false), (TAB, true), (TAB, false), (WIN, true)] {
            press(k, down);
        }
        // Playing ends with the key still held: its release is ours as well.
        hook.on.store(false, Relaxed);
        press(WIN, false);
        press(ALT, true);
        press(ALT, false);
        let got: Vec<_> = rx.try_iter().collect();
        assert_eq!(got, [(0x2B, true), (0x2B, false), (0xE3, true), (0xE3, false)]);
    }

    #[test]
    fn leaves_ordinary_keys_alone() {
        assert!(is_system_key("SuperLeft", false, false) && is_system_key("Tab", true, false) && is_system_key("Escape", false, true));
        assert!(!is_system_key("Tab", false, false) && !is_system_key("KeyQ", true, true) && !is_system_key("Escape", false, false));
    }
}
