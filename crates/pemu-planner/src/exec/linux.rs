//! The Linux half of [`super`]: the CDC-ACM port read with its modem-control reset pulse.
//!
//! The private-file modes come from [`super::unix`], which macOS shares. The ioctl numbers and
//! `fcntl` flags below are the same for x86_64 and aarch64 (`asm-generic`), the only Linux
//! architectures the crate root admits, and `struct termios` stays opaque: only glibc touches its
//! layout, which differs from macOS.

use std::fs;
use std::os::unix::fs::OpenOptionsExt as _;
use std::time::Duration;

use crate::flow::SessionError;

pub(super) use super::unix::{
    check_private_dir, create_private_dir, create_private_file, narrow_private_file,
};

// Declared directly, so the port read and the modem-control pulse need no dependency.
unsafe extern "C" {
    /// Variadic; 0, or -1 with `errno` set.
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    /// 0 when every requested permission is granted, -1 with `errno` set otherwise. Checks only:
    /// nothing is opened.
    fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
    /// Reads the port's settings; 0, or -1 with `errno` set.
    fn tcgetattr(fd: i32, termios: *mut u8) -> i32;
    /// Raw mode: no echo, no canonical line assembly, no flow control.
    fn cfmakeraw(termios: *mut u8);
    /// Sets the port's speed; 0, or -1 with `errno` set.
    fn cfsetspeed(termios: *mut u8, speed: u32) -> i32;
    /// Applies the settings; `TCSANOW` means at once. 0, or -1 with `errno` set.
    fn tcsetattr(fd: i32, action: i32, termios: *const u8) -> i32;
}

/// Opaque storage for `struct termios`: only the four glibc calls above touch it, so its layout —
/// 60 bytes on both x86_64 and aarch64 glibc — never enters this crate. Aligned like its
/// `tcflag_t` fields because the C calls write through it, and oversized for margin.
#[repr(C, align(8))]
struct Termios([u8; 128]);

/// `TCSANOW`: apply the settings immediately.
const TCSANOW: i32 = 0;
/// `B115200`, the console's baud. The USB Serial/JTAG ignores line coding, so the value matters
/// only to the kernel's tty, not to the device.
const B115200: u32 = 0o10002;

/// Opens the confirmed port read-only for the boot console.
///
/// `O_NOCTTY` (0o400) and `O_NONBLOCK` (0o4000) of Linux `fcntl.h`, unlike the macOS values: the
/// port must not become this process's controlling terminal, and the open must not wait for
/// carrier.
pub(super) fn open_console(path: &str) -> Result<fs::File, SessionError> {
    const O_NOCTTY: i32 = 0o400;
    const O_NONBLOCK: i32 = 0o4000;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOCTTY | O_NONBLOCK)
        .open(path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::PermissionDenied => permission_denied(path),
            std::io::ErrorKind::ResourceBusy | std::io::ErrorKind::WouldBlock => SessionError::Busy,
            _ => SessionError::Failed(format!("the boot console did not open: {}", e.kind())),
        })?;
    set_raw(&file)?;
    Ok(file)
}

/// The refusal of a port this user may not open: only the port is named, and the group differs by
/// distribution (Arch ships `uucp`, Debian and Ubuntu `dialout`).
fn permission_denied(port: &str) -> SessionError {
    SessionError::Failed(format!(
        "`{port}` is not open to this user: add yourself to the serial group (`uucp` on Arch, \
         `dialout` on Debian and Ubuntu), sign out and in again, then retry"
    ))
}

/// Whether this user may open the port, asked with `access(2)` so nothing is opened. `None` for
/// every other answer: the open that follows reports those.
pub(super) fn port_refusal(port: &str) -> Option<SessionError> {
    const R_OK: i32 = 4;
    const W_OK: i32 = 2;
    const EACCES: i32 = 13;
    const EPERM: i32 = 1;
    let path = std::ffi::CString::new(port).ok()?;
    // SAFETY: `path` is NUL-terminated and outlives the call, and `access` only reads permissions.
    if unsafe { access(path.as_ptr(), R_OK | W_OK) } == 0 {
        return None;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(EACCES | EPERM) => Some(permission_denied(port)),
        _ => None,
    }
}

/// Puts the console read in raw mode, as esptool leaves the port: no line discipline echoes bytes
/// back to the device, and a line reaches the read as it arrives rather than at its newline.
fn set_raw(file: &fs::File) -> Result<(), SessionError> {
    use std::os::fd::AsRawFd as _;

    let fd = file.as_raw_fd();
    let failed = |call: &str| {
        SessionError::Failed(format!(
            "the boot console could not be put in raw mode ({call}): {}",
            std::io::Error::last_os_error().kind()
        ))
    };
    let mut termios = Termios([0; 128]);
    let ptr = termios.0.as_mut_ptr();
    // SAFETY: `fd` is open for the whole call; `termios` is a live, aligned buffer at least the
    // size of glibc's `struct termios`, written by `tcgetattr`, modified in place by the two glibc
    // helpers that know its layout, and read by `tcsetattr`.
    unsafe {
        if tcgetattr(fd, ptr) != 0 {
            return Err(failed("tcgetattr"));
        }
        cfmakeraw(ptr);
        if cfsetspeed(ptr, B115200) != 0 {
            return Err(failed("cfsetspeed"));
        }
        if tcsetattr(fd, TCSANOW, ptr) != 0 {
            return Err(failed("tcsetattr"));
        }
    }
    Ok(())
}

/// `TIOCMBIC` and `TIOCMBIS` of Linux `asm-generic/ioctls.h`, the same values on x86_64 and
/// aarch64: the generic tty calls that lower and raise the modem lines through the driver's
/// `dtr_rts` hook, which is the path esptool's pyserial takes for the same pulse on Linux. They
/// act on a read-only descriptor and send no byte, as the macOS pulse does.
const TIOCMBIC: u64 = 0x5417;
const TIOCMBIS: u64 = 0x5416;
const TIOCM_DTR: i32 = 0x0002;
const TIOCM_RTS: i32 = 0x0004;

/// The two modem-line calls of one [`super::LineState`], DTR first as in the Windows backend.
fn line_calls(state: super::LineState) -> [(u64, i32); 2] {
    let call = |bit: i32, assert: bool| (if assert { TIOCMBIS } else { TIOCMBIC }, bit);
    [call(TIOCM_DTR, state.dtr), call(TIOCM_RTS, state.rts)]
}

/// Restarts the device on an already-open, read-only descriptor by pulsing its reset line, as the
/// macOS backend does: both lines quiet, RTS asserted (the edge that pulls the chip's reset), both
/// quiet again. The first state is needed because the tty layer raises DTR and RTS when the port
/// opens. UNVERIFIED on the device over Linux.
pub(super) fn pulse_reset(file: &fs::File, hold: Duration) -> Result<(), SessionError> {
    use std::os::fd::AsRawFd as _;

    let fd = file.as_raw_fd();
    let states = super::RESET_STATES;
    let last = states.len() - 1;
    for (index, state) in states.into_iter().enumerate() {
        for (request, bit) in line_calls(state) {
            // SAFETY: `fd` is open for the whole call, and the request reads one `int` through the
            // pointer, which is valid and aligned for the duration.
            if unsafe { ioctl(fd, request, &raw const bit) } != 0 {
                return Err(SessionError::Failed(format!(
                    "the reset line could not be driven: {}",
                    std::io::Error::last_os_error().kind()
                )));
            }
        }
        // The last state needs no hold: the read window starts right after it.
        if index < last {
            std::thread::sleep(hold);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::RESET_STATES;
    use super::*;

    #[test]
    fn the_reset_pulse_quietens_both_lines_before_it_asserts_rts() {
        assert_eq!(
            line_calls(RESET_STATES[0]),
            [(TIOCMBIC, TIOCM_DTR), (TIOCMBIC, TIOCM_RTS)],
            "the first state clears both lines, without which the pulse creates no edge"
        );
        assert_eq!(
            line_calls(RESET_STATES[1]),
            [(TIOCMBIC, TIOCM_DTR), (TIOCMBIS, TIOCM_RTS)],
            "DTR stays quiet while RTS is pulled, which is the reset edge"
        );
        assert_eq!(
            line_calls(RESET_STATES[2]),
            line_calls(RESET_STATES[0]),
            "the pulse ends with both lines released"
        );
        assert_eq!(RESET_STATES.len(), 3);
    }
}
