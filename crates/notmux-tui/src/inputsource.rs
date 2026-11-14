//! herdr's `switch_ascii_input_source_in_prefix`: while prefix commands and
//! the modes they open take keys, switch to an ASCII-capable input source;
//! restore the previous one for terminal input and text fields.
//! macOS: the current ASCII-capable keyboard layout (Text Input Sources).
//! Windows: the IME's alphanumeric mode (as in herdr, meant for the Korean
//! IME). Other platforms: nothing.

#[derive(Default)]
pub struct Switcher {
    /// The input source to go back to, while switched.
    saved: Option<platform::Saved>,
}

impl Switcher {
    /// `ascii`: prefix keys are being read now.
    pub fn sync(&mut self, enabled: bool, ascii: bool) {
        if enabled && ascii {
            if self.saved.is_none() {
                self.saved = platform::switch_to_ascii();
            }
        } else if let Some(saved) = self.saved.take() {
            platform::restore(saved);
        }
    }
}

impl Drop for Switcher {
    fn drop(&mut self) {
        if let Some(saved) = self.saved.take() {
            platform::restore(saved);
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::c_void;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn TISCopyCurrentKeyboardInputSource() -> *mut c_void;
        fn TISCopyCurrentASCIICapableKeyboardInputSource() -> *mut c_void;
        fn TISSelectInputSource(source: *mut c_void) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(object: *const c_void);
    }

    /// An owned TISInputSourceRef.
    pub struct Saved(*mut c_void);

    pub fn switch_to_ascii() -> Option<Saved> {
        // SAFETY: Text Input Sources calls; the returned objects follow the
        // Copy rule and are released exactly once.
        unsafe {
            let current = TISCopyCurrentKeyboardInputSource();
            if current.is_null() {
                return None;
            }
            let ascii = TISCopyCurrentASCIICapableKeyboardInputSource();
            if ascii.is_null() {
                CFRelease(current);
                return None;
            }
            if ascii == current {
                CFRelease(ascii);
                CFRelease(current);
                return None;
            }
            TISSelectInputSource(ascii);
            CFRelease(ascii);
            Some(Saved(current))
        }
    }

    pub fn restore(saved: Saved) {
        // SAFETY: `saved` holds a reference from a Copy call.
        unsafe {
            TISSelectInputSource(saved.0);
            CFRelease(saved.0);
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;

    const WM_IME_CONTROL: u32 = 0x0283;
    const IMC_GETCONVERSIONMODE: usize = 0x0001;
    const IMC_SETCONVERSIONMODE: usize = 0x0002;
    /// IME_CMODE_NATIVE: Hangul (or other native) input.
    const IME_CMODE_NATIVE: isize = 0x0001;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleWindow() -> *mut c_void;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    }
    #[link(name = "imm32")]
    unsafe extern "system" {
        fn ImmGetDefaultIMEWnd(hwnd: *mut c_void) -> *mut c_void;
    }

    /// The IME window and its conversion mode before switching.
    pub struct Saved(*mut c_void, isize);

    fn ime_window() -> Option<*mut c_void> {
        // SAFETY: plain window lookups.
        unsafe {
            let mut window = GetConsoleWindow();
            if window.is_null() {
                window = GetForegroundWindow();
            }
            let ime = ImmGetDefaultIMEWnd(window);
            (!ime.is_null()).then_some(ime)
        }
    }

    pub fn switch_to_ascii() -> Option<Saved> {
        let ime = ime_window()?;
        // SAFETY: WM_IME_CONTROL to the IME's default window.
        unsafe {
            let mode = SendMessageW(ime, WM_IME_CONTROL, IMC_GETCONVERSIONMODE, 0);
            if mode & IME_CMODE_NATIVE == 0 {
                return None;
            }
            SendMessageW(ime, WM_IME_CONTROL, IMC_SETCONVERSIONMODE, mode & !IME_CMODE_NATIVE);
            Some(Saved(ime, mode))
        }
    }

    pub fn restore(saved: Saved) {
        // SAFETY: as above.
        unsafe {
            SendMessageW(saved.0, WM_IME_CONTROL, IMC_SETCONVERSIONMODE, saved.1);
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub struct Saved;

    pub fn switch_to_ascii() -> Option<Saved> {
        None
    }

    pub fn restore(_saved: Saved) {}
}
