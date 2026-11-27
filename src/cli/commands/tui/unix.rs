use std::{
    io, ptr,
    sync::atomic::{AtomicPtr, Ordering},
};

// console restores raw mode after a key read, but termination may interrupt it.
static ORIGINAL: AtomicPtr<libc::termios> = AtomicPtr::new(ptr::null_mut());
const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

extern "C" fn terminate(signal: libc::c_int) {
    let original = ORIGINAL.load(Ordering::Acquire);
    unsafe {
        if !original.is_null() {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, original);
        }
        libc::_exit(128 + signal);
    }
}

pub(super) struct TerminalGuard {
    original: Box<libc::termios>,
    previous: [libc::sigaction; 3],
    installed: usize,
}

impl TerminalGuard {
    pub(super) fn install() -> io::Result<Self> {
        let mut original = std::mem::MaybeUninit::uninit();
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, original.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut guard = Self {
            original: Box::new(unsafe { original.assume_init() }),
            previous: unsafe { std::mem::zeroed() },
            installed: 0,
        };
        ORIGINAL.store(&mut *guard.original, Ordering::Release);
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = terminate as *const () as libc::sighandler_t;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        for (index, signal) in SIGNALS.iter().enumerate() {
            if unsafe { libc::sigaction(*signal, &action, &mut guard.previous[index]) } != 0 {
                return Err(io::Error::last_os_error());
            }
            guard.installed += 1;
        }
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &*self.original);
            for (signal, previous) in SIGNALS.iter().zip(&self.previous).take(self.installed) {
                libc::sigaction(*signal, previous, ptr::null_mut());
            }
        }
        ORIGINAL.store(ptr::null_mut(), Ordering::Release);
    }
}
