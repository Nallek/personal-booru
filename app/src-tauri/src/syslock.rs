//! Hidden Win32 watcher window that locks the container on:
//! - Win+L / session lock (`WM_WTSSESSION_CHANGE` / `WTS_SESSION_LOCK`)
//! - Sleep / suspend (`WM_POWERBROADCAST` / `PBT_APMSUSPEND`)
//! - Sign-out / shutdown (`WM_QUERYENDSESSION`, locking synchronously BEFORE answering)

use std::sync::{Arc, OnceLock};

type LockCallback = Arc<dyn Fn() + Send + Sync>;

static LOCK_CB: OnceLock<LockCallback> = OnceLock::new();

pub fn start_system_lock_watcher(on_lock: LockCallback) {
    let _ = LOCK_CB.set(on_lock);
    #[cfg(windows)]
    {
        let _ = std::thread::Builder::new()
            .name("lb-syslock".into())
            .spawn(run_watcher_loop);
    }
}

#[cfg(windows)]
fn run_watcher_loop() {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, RegisterClassExW, TranslateMessage,
        MSG, WNDCLASSEXW, WS_OVERLAPPED,
    };

    let class_name: Vec<u16> = OsStr::new("LockedBooruSysLockWatcher")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };

    unsafe {
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = WTSUnRegisterSessionNotification(hwnd);
    }
}

#[cfg(windows)]
unsafe extern "system" fn wnd_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, WM_ENDSESSION, WM_POWERBROADCAST, WM_QUERYENDSESSION,
        WM_WTSSESSION_CHANGE,
    };

    const WTS_SESSION_LOCK: usize = 0x7;
    const PBT_APMSUSPEND: usize = 0x4;

    match msg {
        WM_WTSSESSION_CHANGE if wparam == WTS_SESSION_LOCK => {
            if let Some(cb) = LOCK_CB.get() {
                cb();
            }
            0
        }
        WM_POWERBROADCAST if wparam == PBT_APMSUSPEND => {
            if let Some(cb) = LOCK_CB.get() {
                cb();
            }
            1
        }
        WM_QUERYENDSESSION => {
            // Lock synchronously BEFORE answering so Tauri cannot exit without running lock path
            if let Some(cb) = LOCK_CB.get() {
                cb();
            }
            1
        }
        WM_ENDSESSION if wparam != 0 => {
            if let Some(cb) = LOCK_CB.get() {
                cb();
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
