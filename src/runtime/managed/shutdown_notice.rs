use std::{
    io,
    mem::MaybeUninit,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};

static ENDING: AtomicU8 = AtomicU8::new(0);

pub(super) fn listen() -> io::Result<&'static AtomicU8> {
    let (ready, observed) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("cnl-windows-shutdown".into())
        .spawn(move || {
            let window = create_window();
            let available = window.is_ok();
            if ready.send(window).is_err() || !available {
                return;
            }
            let mut message = MaybeUninit::uninit();
            // This thread owns the window and its message queue.
            unsafe {
                while GetMessageW(message.as_mut_ptr(), null_mut(), 0, 0) > 0 {
                    DispatchMessageW(message.as_ptr());
                }
            }
        })?;
    observed.recv().map_err(io::Error::other)??;
    Ok(&ENDING)
}

fn create_window() -> io::Result<()> {
    let name: Vec<u16> = "CirnetRuntimeShutdown".encode_utf16().chain([0]).collect();
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0
            || CreateWindowExW(
                0,
                name.as_ptr(),
                name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            )
            .is_null()
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION if w != 0 => {
            ENDING.store(1, Ordering::Release);
            // Give the owner a bounded chance to close its services before
            // Windows terminates it and closes the Job Object.
            thread::sleep(Duration::from_secs(4));
            0
        }
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}
