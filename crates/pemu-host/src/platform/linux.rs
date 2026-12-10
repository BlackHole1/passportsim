//! Linux implementation of the platform traits: the POSIX services of [`super::unix`], plus the
//! GTK4 confirmation dialog, the core-dump opt-out and the OS version. There is no thread QoS class
//! on Linux, so the request is a no-op.
//!
//! Only this module and its siblings may call raw OS process APIs. The C entry points are declared
//! by hand, since std already links libc, so there is no `libc` dependency or build script.
//!
//! The dialog is behind feature `gtk`: without it this build has no dialogs and confirmation falls
//! back to the terminal's one-time code, or fails closed on a console-less daemon. With it, each
//! dialog is a short-lived helper process (this binary, re-executed), so GTK never runs inside the
//! daemon.

use std::path::PathBuf;

use super::{
    Confirmation, Console, CrashReportOptOut, CrashReports, DaemonSpawn, Dialog,
    DialogAvailability, Host, OwnerOnly, PlatformError, QosClass, Signals, ThreadQos,
    gated_on_availability,
};

pub struct Linux;

impl Host for Linux {
    /// The POSIX services, shared with macOS.
    fn owner_only(&self) -> &dyn OwnerOnly {
        &super::unix::POSIX
    }

    /// `PRETTY_NAME` from `/etc/os-release` (`Arch Linux`, `Debian GNU/Linux 13 (trixie)`), else
    /// the `uname` sysname and release (`Linux 6.18.15-cloudy`). Both a file that cannot be read
    /// and a failing `uname` are reported, so `doctor` shows the reason instead of a guess.
    fn os_version(&self) -> Result<String, PlatformError> {
        const OS_RELEASE: &str = "/etc/os-release";
        match std::fs::read_to_string(OS_RELEASE) {
            Ok(text) => match pretty_name(&text) {
                Some(name) => Ok(name),
                None => uname_version().map_err(|e| PlatformError::io(OS_RELEASE, e)),
            },
            Err(e) => uname_version().map_err(|_| PlatformError::io(OS_RELEASE, e)),
        }
    }

    fn daemon_spawn(&self) -> &dyn DaemonSpawn {
        &super::unix::POSIX
    }

    fn signals(&self) -> &dyn Signals {
        &super::unix::POSIX
    }

    fn console(&self) -> &dyn Console {
        &super::unix::POSIX
    }

    fn dialog(&self) -> &dyn Dialog {
        self
    }

    fn crash_reports(&self) -> &dyn CrashReports {
        self
    }

    fn thread_qos(&self) -> &dyn ThreadQos {
        self
    }
}

/// `PRETTY_NAME` from an `os-release(5)` body. Only the surrounding quotes are removed: the escapes
/// the format allows inside a value are left as written, which is what `/etc/os-release` on every
/// distribution checked so far contains. A value that cannot be parsed is skipped, and a name that
/// is empty is not an answer.
fn pretty_name(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some(value) = line.trim().strip_prefix("PRETTY_NAME=") else {
            continue;
        };
        let value = unquote(value.trim());
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

/// Removes one matching pair of `"` or `'` around `value`.
fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|inner| inner.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

/// `_UTSNAME_LENGTH` on Linux: every `struct utsname` field is this many bytes.
const UTSNAME_LENGTH: usize = 65;

/// `struct utsname` (`sys/utsname.h`): six NUL-terminated fields of [`UTSNAME_LENGTH`] bytes.
#[repr(C)]
struct UtsName {
    sysname: [u8; UTSNAME_LENGTH],
    nodename: [u8; UTSNAME_LENGTH],
    release: [u8; UTSNAME_LENGTH],
    version: [u8; UTSNAME_LENGTH],
    machine: [u8; UTSNAME_LENGTH],
    domainname: [u8; UTSNAME_LENGTH],
}

unsafe extern "C" {
    /// POSIX `uname(2)`: -1 on failure, which a Linux kernel does not do for a valid buffer.
    fn uname(name: *mut UtsName) -> i32;
}

/// `uname`: the kernel's sysname and release, the answer when `/etc/os-release` has no name.
fn uname_version() -> std::io::Result<String> {
    let mut name = UtsName {
        sysname: [0; UTSNAME_LENGTH],
        nodename: [0; UTSNAME_LENGTH],
        release: [0; UTSNAME_LENGTH],
        version: [0; UTSNAME_LENGTH],
        machine: [0; UTSNAME_LENGTH],
        domainname: [0; UTSNAME_LENGTH],
    };
    // SAFETY: `name` is a live, writable `struct utsname` for the duration of the call, which
    // writes all six fields and reads nothing.
    if unsafe { uname(&mut name) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(format!("{} {}", field(&name.sysname), field(&name.release)))
}

/// The text of one `utsname` field, up to its NUL. Lossy rather than fallible: a kernel version is
/// shown even if a local uname override is not UTF-8.
fn field(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

impl ThreadQos for Linux {
    /// No QoS classes on Linux, so the request changes nothing and reads [`QosClass::None`]. A
    /// machine thread must still run.
    fn request_interactive(&self) -> Result<QosClass, PlatformError> {
        Ok(QosClass::None)
    }

    fn current(&self) -> Result<QosClass, PlatformError> {
        Ok(QosClass::None)
    }
}

/// `PR_SET_DUMPABLE` (`linux/prctl.h`).
const PR_SET_DUMPABLE: i32 = 4;
/// `RLIMIT_CORE` (`sys/resource.h`), the same number on x86_64 and aarch64.
const RLIMIT_CORE: i32 = 4;

/// `struct rlimit`: `rlim_t` is `unsigned long`, 64 bits on both Linux targets.
#[repr(C)]
struct Rlimit {
    current: u64,
    maximum: u64,
}

unsafe extern "C" {
    /// `prctl(2)`: variadic; the option decides how many `unsigned long` arguments are read.
    fn prctl(option: i32, ...) -> i32;
    fn setrlimit(resource: i32, limit: *const Rlimit) -> i32;
}

impl CrashReports for Linux {
    /// Guest RAM and flash live in this process's heap, so no core dump may carry them.
    ///
    /// Both mechanisms are set, because each covers a case the other does not: a piped
    /// `core_pattern` — what systemd-coredump installs — ignores `RLIMIT_CORE` and checks only
    /// whether the process is dumpable, so `PR_SET_DUMPABLE` is what stops it; a `core_pattern`
    /// naming a file is stopped by `RLIMIT_CORE = 0`. Neither can be undone for this process by
    /// an unprivileged one, and a failure is reported rather than hidden.
    fn opt_out(&self) -> Result<CrashReportOptOut, PlatformError> {
        // SAFETY: `PR_SET_DUMPABLE` reads one `unsigned long`, given here as 0.
        if unsafe { prctl(PR_SET_DUMPABLE, 0u64) } != 0 {
            return Err(PlatformError::io(
                PathBuf::new(),
                std::io::Error::last_os_error(),
            ));
        }
        let zero = Rlimit {
            current: 0,
            maximum: 0,
        };
        // SAFETY: `RLIMIT_CORE` reads one `struct rlimit`, which `zero` matches in layout and
        // outlives the call; lowering a limit needs no privilege.
        if unsafe { setrlimit(RLIMIT_CORE, &zero) } != 0 {
            return Err(PlatformError::io(
                PathBuf::new(),
                std::io::Error::last_os_error(),
            ));
        }
        Ok(CrashReportOptOut::OptedOut)
    }
}

impl Dialog for Linux {
    fn availability(&self) -> DialogAvailability {
        dialog::availability()
    }

    /// Only a GTK Confirm click is a yes: a build without feature `gtk`, a session with no display
    /// and a GTK failure all refuse, and the caller falls through to the terminal path.
    fn ask(&self, title: &str, body: &str) -> Result<Confirmation, PlatformError> {
        gated_on_availability(self.availability(), || dialog::ask(title, body))
    }
}

/// What ended the dialog. Only [`Outcome::Confirm`] is a confirmation.
#[cfg(any(feature = "gtk", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// The Confirm button was clicked.
    Confirm,
    /// The Cancel button was clicked.
    Cancel,
    /// The window was closed (its title bar, or the window manager).
    Closed,
    /// The Escape key was pressed.
    Escape,
    /// The timeout elapsed with no answer.
    Timeout,
}

/// What a person answered. A pure function so the mapping is testable without a display: every
/// path but a Confirm click declines, so nothing can confirm by accident.
#[cfg(any(feature = "gtk", test))]
fn dialog_answer(outcome: Outcome) -> Confirmation {
    match outcome {
        Outcome::Confirm => Confirmation::Confirmed,
        Outcome::Cancel | Outcome::Closed | Outcome::Escape | Outcome::Timeout => {
            Confirmation::Declined
        }
    }
}

/// The dialog of a build without feature `gtk`: there is none, so confirmation falls through to the
/// terminal's one-time code.
#[cfg(not(feature = "gtk"))]
mod dialog {
    use std::path::PathBuf;

    use crate::platform::{Confirmation, DialogAvailability, PlatformError};

    const NO_GTK_DIALOG: &str = "this build has no GTK dialog (feature `gtk`), so confirm in a \
                                 terminal";

    pub(super) fn availability() -> DialogAvailability {
        DialogAvailability::Unavailable(NO_GTK_DIALOG)
    }

    pub(super) fn ask(_title: &str, _body: &str) -> Result<Confirmation, PlatformError> {
        Err(PlatformError::io(
            PathBuf::new(),
            std::io::Error::other(NO_GTK_DIALOG),
        ))
    }
}

/// The dialog helper's entry point, see [`super::dialog_helper`]. Only a build with feature `gtk`
/// has one.
pub(super) fn dialog_helper() -> Option<std::process::ExitCode> {
    #[cfg(feature = "gtk")]
    {
        dialog::helper_main()
    }
    #[cfg(not(feature = "gtk"))]
    {
        None
    }
}

/// The argument that makes this binary the dialog helper ([`super::dialog_helper`]). Together with
/// [`HELPER_ENV`], so a person typing it gets the CLI's usage error instead of a window.
#[cfg(any(feature = "gtk", test))]
const HELPER_ARG: &str = "--pemu-internal-gtk-dialog";
/// Set to `1` on the helper process only.
#[cfg(any(feature = "gtk", test))]
const HELPER_ENV: &str = "PEMU_GTK_DIALOG_HELPER";
/// The helper's exit code when GTK could not be initialised (no compositor listening, no D-Bus
/// session, a driver the toolkit refuses).
#[cfg(any(feature = "gtk", test))]
const EXIT_INIT_FAILED: u8 = 3;
/// The helper's exit code when its request on stdin did not parse.
#[cfg(any(feature = "gtk", test))]
const EXIT_BAD_REQUEST: u8 = 4;
/// The most a request may hold; a plan summary is a few kilobytes.
#[cfg(any(feature = "gtk", test))]
const MAX_REQUEST: usize = 1 << 20;

#[cfg(any(feature = "gtk", test))]
impl Outcome {
    /// The line the helper prints for this outcome, the whole of its stdout.
    #[cfg(any(feature = "gtk", test))]
    fn token(self) -> &'static str {
        match self {
            Outcome::Confirm => "confirm",
            Outcome::Cancel => "cancel",
            Outcome::Closed => "closed",
            Outcome::Escape => "escape",
            Outcome::Timeout => "timeout",
        }
    }
}

/// The helper's request on stdin: the title, one NUL, the body. Neither may contain a NUL.
#[cfg(any(feature = "gtk", test))]
fn encode_request(title: &str, body: &str) -> Vec<u8> {
    let strip = |text: &str| text.replace('\0', "");
    let mut bytes = strip(title).into_bytes();
    bytes.push(0);
    bytes.extend_from_slice(strip(body).as_bytes());
    bytes
}

#[cfg(any(feature = "gtk", test))]
fn decode_request(bytes: &[u8]) -> Option<(String, String)> {
    if bytes.len() > MAX_REQUEST {
        return None;
    }
    let split = bytes.iter().position(|&b| b == 0)?;
    let title = std::str::from_utf8(&bytes[..split]).ok()?;
    let body = std::str::from_utf8(&bytes[split + 1..]).ok()?;
    if body.contains('\0') {
        return None;
    }
    Some((title.to_owned(), body.to_owned()))
}

/// What the parent makes of a finished helper.
#[cfg(any(feature = "gtk", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reply {
    /// The helper showed the window and printed how it ended.
    Answered(Outcome),
    /// GTK could not be initialised: no dialog was shown.
    InitFailed,
    /// Anything else: a crash, a signal, a kill at the deadline, unknown output. Never a yes.
    Failed,
}

/// The reply of a helper that exited with `code` (`None` for a signal) after printing `stdout`,
/// the first line the parent read. Only exit code 0 and a line that is exactly one known token
/// answer, so a helper that dies or fails after printing `confirm` does not confirm.
#[cfg(any(feature = "gtk", test))]
fn parse_reply(code: Option<i32>, stdout: &[u8]) -> Reply {
    match code {
        Some(0) => {}
        Some(code) if code == i32::from(EXIT_INIT_FAILED) => return Reply::InitFailed,
        _ => return Reply::Failed,
    }
    let Some(line) = stdout.strip_suffix(b"\n") else {
        return Reply::Failed;
    };
    [
        Outcome::Confirm,
        Outcome::Cancel,
        Outcome::Closed,
        Outcome::Escape,
        Outcome::Timeout,
    ]
    .into_iter()
    .find(|outcome| outcome.token().as_bytes() == line)
    .map_or(Reply::Failed, Reply::Answered)
}

/// The GTK4 dialog, raised by a short-lived helper process: this binary re-executed with
/// [`HELPER_ARG`]. The daemon never initialises GTK itself, so a display server that goes away
/// (a logout, a compositor restart, a dropped `ssh -X`) can only end the helper, whose fatal
/// connection handler exits, and never the daemon; and each window ends with its process, so
/// nothing is left on screen once an answer is in. Concurrent requests get a window each.
#[cfg(feature = "gtk")]
mod dialog {
    use std::cell::Cell;
    use std::ffi::OsStr;
    use std::io::{BufRead as _, Read as _, Write as _};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use gtk4::prelude::*;

    use super::super::{Confirmation, DialogAvailability, PlatformError};
    use super::{
        EXIT_BAD_REQUEST, EXIT_INIT_FAILED, HELPER_ARG, HELPER_ENV, MAX_REQUEST, Outcome, Reply,
        decode_request, dialog_answer, encode_request, parse_reply,
    };

    /// No display variable, so GTK could not open anything: an `ssh` login without `-X`, a
    /// `systemd` unit with no session, a console-only boot.
    const NO_DISPLAY: &str =
        "neither WAYLAND_DISPLAY nor DISPLAY is set, so no dialog can be raised";
    /// A display was named but GTK4 still failed in the helper.
    const GTK_INIT_FAILED: &str = "GTK4 could not be initialised, so no dialog can be raised";
    /// The helper ended without an answer the parent could read.
    const HELPER_FAILED: &str = "the GTK dialog helper ended without an answer";
    /// The running binary. `/proc/self/exe` rather than its path: the helper is this very build
    /// even if the file was replaced by an upgrade since the daemon started.
    const SELF_EXE: &str = "/proc/self/exe";
    /// How long the dialog waits before it is a decline, so a wedged compositor cannot block the
    /// command for ever. Long enough to read a plan; the same as the macOS alert.
    const DIALOG_TIMEOUT_SECONDS: u32 = 120;
    /// Slack over the dialog's own timeout for GTK to start and the answer to travel back. At the
    /// deadline the helper is killed and the answer is a decline.
    const ANSWER_DEADLINE: Duration = Duration::from_secs(DIALOG_TIMEOUT_SECONDS as u64 + 30);
    /// How long a helper that has printed its answer may take to exit.
    const EXIT_DEADLINE: Duration = Duration::from_secs(5);
    /// The longest reply line read: the tokens are a few bytes.
    const MAX_REPLY: u64 = 64;

    pub(super) fn availability() -> DialogAvailability {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
            return DialogAvailability::Unavailable(NO_DISPLAY);
        }
        DialogAvailability::Available
    }

    pub(super) fn ask(title: &str, body: &str) -> Result<Confirmation, PlatformError> {
        let failed =
            |why: &'static str| PlatformError::io(PathBuf::new(), std::io::Error::other(why));
        let mut child = Command::new(SELF_EXE)
            .arg(HELPER_ARG)
            .env(HELPER_ENV, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| PlatformError::io(Path::new(SELF_EXE), e))?;
        let deadline = Instant::now() + ANSWER_DEADLINE;
        let request = encode_request(title, body);
        // The helper reads all of stdin before it prints anything, so writing first cannot
        // deadlock; a helper that died early makes the write fail, which is no answer.
        let wrote = child
            .stdin
            .take()
            .map(|mut stdin| stdin.write_all(&request))
            .is_some_and(|written| written.is_ok());
        if !wrote {
            reap(&mut child, Instant::now());
            return Err(failed(HELPER_FAILED));
        }
        let Some(stdout) = child.stdout.take() else {
            reap(&mut child, Instant::now());
            return Err(failed(HELPER_FAILED));
        };
        // One line, read on a thread so the deadline holds even if the helper never prints.
        let (line, read) = mpsc::channel();
        std::thread::Builder::new()
            .name("pemu-dialog-reply".to_owned())
            .spawn(move || {
                let mut reply = Vec::new();
                let _ =
                    std::io::BufReader::new(stdout.take(MAX_REPLY)).read_until(b'\n', &mut reply);
                let _ = line.send(reply);
            })
            .map_err(|e| PlatformError::io(PathBuf::new(), e))?;
        let Ok(reply) = read.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        else {
            // No answer in time: the window goes with its process, and nothing confirmed.
            reap(&mut child, Instant::now());
            return Ok(dialog_answer(Outcome::Timeout));
        };
        let code = reap(&mut child, Instant::now() + EXIT_DEADLINE);
        match parse_reply(code, &reply) {
            Reply::Answered(outcome) => Ok(dialog_answer(outcome)),
            Reply::InitFailed => Err(PlatformError::Unsupported(GTK_INIT_FAILED)),
            Reply::Failed => Err(failed(HELPER_FAILED)),
        }
    }

    /// Waits for the helper until `deadline`, then kills it. Its exit code, or `None` when it was
    /// killed or ended by a signal.
    fn reap(child: &mut Child, deadline: Instant) -> Option<i32> {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    /// The helper side: `None` unless this process was started by [`ask`].
    pub(super) fn helper_main() -> Option<ExitCode> {
        if std::env::args_os().nth(1).as_deref() != Some(OsStr::new(HELPER_ARG))
            || std::env::var_os(HELPER_ENV).as_deref() != Some(OsStr::new("1"))
        {
            return None;
        }
        let mut request = Vec::new();
        let limit = u64::try_from(MAX_REQUEST).unwrap_or(u64::MAX) + 1;
        if std::io::stdin()
            .take(limit)
            .read_to_end(&mut request)
            .is_err()
        {
            return Some(ExitCode::from(EXIT_BAD_REQUEST));
        }
        let Some((title, body)) = decode_request(&request) else {
            return Some(ExitCode::from(EXIT_BAD_REQUEST));
        };
        if gtk4::init().is_err() {
            return Some(ExitCode::from(EXIT_INIT_FAILED));
        }
        let outcome = show(&title, &body);
        let mut stdout = std::io::stdout().lock();
        if writeln!(stdout, "{}", outcome.token())
            .and_then(|()| stdout.flush())
            .is_err()
        {
            return Some(ExitCode::FAILURE);
        }
        Some(ExitCode::SUCCESS)
    }

    /// Shows one window and runs its main loop until it ends. The first ending wins, so a Confirm
    /// that lands in the same iteration as an earlier Cancel, close or timeout cannot override it.
    fn show(title: &str, body: &str) -> Outcome {
        let window = gtk4::Window::builder()
            .title(title)
            .default_width(520)
            .resizable(true)
            .build();

        let label = gtk4::Label::builder()
            .label(body)
            .wrap(true)
            .selectable(true)
            .xalign(0.0)
            .build();
        let scroller = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .max_content_height(360)
            .propagate_natural_height(true)
            .child(&label)
            .build();
        let cancel = gtk4::Button::with_label("Cancel");
        // The default and focused button is Cancel: Enter never confirms, as on macOS.
        cancel.set_receives_default(true);
        let confirm = gtk4::Button::with_label("Confirm");
        let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        buttons.set_halign(gtk4::Align::End);
        buttons.append(&cancel);
        buttons.append(&confirm);
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);
        content.append(&scroller);
        content.append(&buttons);
        window.set_child(Some(&content));
        window.set_default_widget(Some(&cancel));

        let answer: Rc<Cell<Option<Outcome>>> = Rc::new(Cell::new(None));
        let main_loop = gtk4::glib::MainLoop::new(None, false);
        // One recorder shared by every way the window can end; it quits the loop the thread runs.
        let record = {
            let answer = Rc::clone(&answer);
            let main_loop = main_loop.clone();
            move |outcome: Outcome| {
                if answer.get().is_none() {
                    answer.set(Some(outcome));
                }
                main_loop.quit();
            }
        };
        cancel.connect_clicked({
            let record = record.clone();
            move |_| record(Outcome::Cancel)
        });
        confirm.connect_clicked({
            let record = record.clone();
            move |_| record(Outcome::Confirm)
        });
        window.connect_close_request({
            let record = record.clone();
            move |_| {
                record(Outcome::Closed);
                gtk4::glib::Propagation::Proceed
            }
        });
        let keys = gtk4::EventControllerKey::new();
        keys.connect_key_pressed({
            let record = record.clone();
            move |_, key, _, _| {
                if key == gtk4::gdk::Key::Escape {
                    record(Outcome::Escape);
                    gtk4::glib::Propagation::Stop
                } else {
                    gtk4::glib::Propagation::Proceed
                }
            }
        });
        window.add_controller(keys);
        gtk4::glib::timeout_add_seconds_local_once(DIALOG_TIMEOUT_SECONDS, {
            let record = record.clone();
            move || record(Outcome::Timeout)
        });

        cancel.grab_focus();
        window.present();
        main_loop.run();
        // The window goes with the helper process, which exits right after printing the answer.
        answer.get().unwrap_or(Outcome::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_name_reads_the_os_release_value_whole() {
        let arch = "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\n";
        assert_eq!(pretty_name(arch).as_deref(), Some("Arch Linux"));
        let debian = "PRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\nID=debian\n";
        assert_eq!(
            pretty_name(debian).as_deref(),
            Some("Debian GNU/Linux 13 (trixie)")
        );
        assert_eq!(
            pretty_name("PRETTY_NAME=Linux\n").as_deref(),
            Some("Linux"),
            "an unquoted value is read as written"
        );
        assert_eq!(
            pretty_name("PRETTY_NAME='NixOS 26.05 (Yarara)'\n").as_deref(),
            Some("NixOS 26.05 (Yarara)")
        );
        assert_eq!(pretty_name("PRETTY_NAME=\"\"\n"), None, "an empty name");
        assert_eq!(pretty_name("NAME=\"Arch\"\n"), None, "no PRETTY_NAME");
        assert_eq!(pretty_name(""), None);
    }

    #[test]
    fn the_uname_fallback_names_the_kernel() {
        let version = uname_version().expect("uname works on Linux");
        assert!(version.starts_with("Linux "), "{version}");
        assert!(version.len() > "Linux ".len(), "{version}");
    }

    #[test]
    fn the_os_version_is_answered_without_spawning_anything() {
        let version = Linux.os_version().expect("os-release or uname answers");
        assert!(!version.is_empty());
        assert!(!version.contains('\n'), "{version}");
    }

    /// Only a Confirm click is a yes; every other ending declines, which is what the terminal path
    /// then falls back to.
    #[test]
    fn only_a_confirm_click_confirms() {
        assert_eq!(
            dialog_answer(Outcome::Confirm),
            Confirmation::Confirmed,
            "the Confirm button is the only yes"
        );
        for outcome in [
            Outcome::Cancel,
            Outcome::Closed,
            Outcome::Escape,
            Outcome::Timeout,
        ] {
            assert_eq!(
                dialog_answer(outcome),
                Confirmation::Declined,
                "{outcome:?} is not a Confirm click"
            );
        }
    }

    /// The request survives the pipe whole, and a NUL cannot move the title/body split.
    #[test]
    fn the_helper_request_round_trips() {
        let bytes = encode_request("Flash the device?", "line 1\nline 2: ü");
        assert_eq!(
            decode_request(&bytes),
            Some((
                "Flash the device?".to_owned(),
                "line 1\nline 2: ü".to_owned()
            ))
        );
        let bytes = encode_request("a\0b", "c\0d");
        assert_eq!(
            decode_request(&bytes),
            Some(("ab".to_owned(), "cd".to_owned()))
        );
        assert_eq!(decode_request(b"no separator"), None);
        assert_eq!(decode_request(b"t\0b\0extra"), None);
        assert_eq!(decode_request(b"\xff\0body"), None, "not UTF-8");
        assert_eq!(decode_request(&vec![b'x'; MAX_REQUEST + 1]), None);
    }

    /// Only exit code 0 with exactly one known line answers; nothing else can confirm.
    #[test]
    fn only_a_clean_exit_with_the_confirm_line_confirms() {
        for outcome in [
            Outcome::Confirm,
            Outcome::Cancel,
            Outcome::Closed,
            Outcome::Escape,
            Outcome::Timeout,
        ] {
            let line = format!("{}\n", outcome.token());
            assert_eq!(
                parse_reply(Some(0), line.as_bytes()),
                Reply::Answered(outcome)
            );
        }
        assert_eq!(
            parse_reply(Some(1), b"confirm\n"),
            Reply::Failed,
            "a failing exit"
        );
        assert_eq!(
            parse_reply(None, b"confirm\n"),
            Reply::Failed,
            "a signal or a kill"
        );
        assert_eq!(
            parse_reply(Some(0), b"confirm"),
            Reply::Failed,
            "no newline"
        );
        assert_eq!(parse_reply(Some(0), b"confirm\nconfirm\n"), Reply::Failed);
        assert_eq!(parse_reply(Some(0), b"Confirm\n"), Reply::Failed);
        assert_eq!(parse_reply(Some(0), b""), Reply::Failed, "no answer at all");
        assert_eq!(
            parse_reply(Some(i32::from(EXIT_INIT_FAILED)), b""),
            Reply::InitFailed
        );
        assert_eq!(
            parse_reply(Some(i32::from(EXIT_BAD_REQUEST)), b""),
            Reply::Failed
        );
        assert!(HELPER_ARG.starts_with("--") && !HELPER_ENV.is_empty());
    }

    /// Never raises a dialog when none can be shown. With a display (and feature `gtk`) the gate
    /// is not exercised here, exactly as on macOS.
    #[test]
    fn the_dialog_never_answers_by_itself() {
        let availability = Linux.availability();
        assert_eq!(
            availability,
            Linux.availability(),
            "the availability does not flicker"
        );
        if let DialogAvailability::Unavailable(why) = availability {
            let refused = Linux
                .ask("Flash the device?", "This writes to the attached hardware.")
                .expect_err("no confirmation exists without a desktop to show one on");
            assert!(
                refused.to_string().contains(why),
                "the refusal carries the reason `availability` gave: {refused}"
            );
        }
    }

    #[test]
    fn the_crash_report_opt_out_is_applied() {
        assert_eq!(
            Linux.opt_out().expect("prctl and setrlimit are allowed"),
            CrashReportOptOut::OptedOut,
            "guest RAM must not reach a core dump"
        );
    }

    #[test]
    fn there_is_no_thread_class_to_read() {
        assert_eq!(Linux.current().expect("reads"), QosClass::None);
        assert_eq!(
            Linux.request_interactive().expect("a no-op cannot fail"),
            QosClass::None
        );
    }
}
