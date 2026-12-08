//! Linux implementation of the platform traits: the POSIX services of [`super::unix`], plus the
//! GTK4 confirmation dialog, the core-dump opt-out and the OS version. There is no thread QoS class
//! on Linux, so the request is a no-op.
//!
//! Only this module and its siblings may call raw OS process APIs. The C entry points are declared
//! by hand, since std already links libc, so there is no `libc` dependency or build script.
//!
//! The dialog is behind feature `gtk`: without it this build has no dialogs and confirmation falls
//! back to the terminal's one-time code, or fails closed on a console-less daemon.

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

/// The GTK4 dialog. GTK may only be called from the thread that initialised it, while
/// [`super::Dialog::ask`] comes from arbitrary worker threads, so one dedicated thread owns GTK and
/// serves one window per request.
#[cfg(feature = "gtk")]
mod dialog {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::LazyLock;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    use gtk4::prelude::*;

    use super::super::{Confirmation, DialogAvailability, PlatformError};
    use super::{Outcome, dialog_answer};

    /// No display variable, so GTK could not open anything: an `ssh` login without `-X`, a
    /// `systemd` unit with no session, a console-only boot.
    const NO_DISPLAY: &str =
        "neither WAYLAND_DISPLAY nor DISPLAY is set, so no dialog can be raised";
    /// A display was named but GTK4 still failed: no compositor listening, no D-Bus session, a
    /// driver the toolkit refuses.
    const GTK_INIT_FAILED: &str = "GTK4 could not be initialised, so no dialog can be raised";
    /// How long the dialog waits before it is a decline, so a wedged compositor cannot block the
    /// command for ever. Long enough to read a plan; the same as the macOS alert.
    const DIALOG_TIMEOUT_SECONDS: u32 = 120;
    /// Slack over the dialog's own timeout for the request to travel back, so a `ask` that returns
    /// [`Confirmation::Declined`] is bounded even if the GTK thread died.
    const ANSWER_DEADLINE: Duration = Duration::from_secs(DIALOG_TIMEOUT_SECONDS as u64 + 30);
    /// How long the GTK thread may take to initialise before the first call reports failure.
    const INIT_DEADLINE: Duration = Duration::from_secs(30);

    /// One confirmation for the GTK thread. The answer travels back on `answer`, so a thread that
    /// left the window open still cannot block the caller.
    struct Request {
        title: String,
        body: String,
        answer: Sender<Outcome>,
    }

    pub(super) fn availability() -> DialogAvailability {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
            return DialogAvailability::Unavailable(NO_DISPLAY);
        }
        match service() {
            Some(_) => DialogAvailability::Available,
            None => DialogAvailability::Unavailable(GTK_INIT_FAILED),
        }
    }

    pub(super) fn ask(title: &str, body: &str) -> Result<Confirmation, PlatformError> {
        let Some(requests) = service() else {
            return Err(PlatformError::Unsupported(GTK_INIT_FAILED));
        };
        let (answer, answered) = mpsc::channel();
        requests
            .send(Request {
                title: title.to_owned(),
                body: body.to_owned(),
                answer,
            })
            .map_err(|_| {
                PlatformError::io(
                    PathBuf::new(),
                    std::io::Error::other("the GTK dialog thread is not running"),
                )
            })?;
        let outcome = answered
            .recv_timeout(ANSWER_DEADLINE)
            .unwrap_or(Outcome::Timeout);
        Ok(dialog_answer(outcome))
    }

    /// The request channel of the GTK thread, started on first use. `None` when GTK could not be
    /// initialised, which is the one failure a later call cannot retry past.
    static SERVICE: LazyLock<Option<Sender<Request>>> = LazyLock::new(start);

    fn service() -> Option<&'static Sender<Request>> {
        SERVICE.as_ref()
    }

    /// Starts the GTK thread and waits for it to initialise, so `Available` means GTK answered.
    fn start() -> Option<Sender<Request>> {
        let (requests, incoming) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        std::thread::Builder::new()
            .name("pemu-dialog".to_owned())
            .spawn(move || match gtk4::init() {
                Ok(()) => {
                    let _ = ready.send(true);
                    serve(incoming);
                }
                Err(_) => {
                    let _ = ready.send(false);
                }
            })
            .ok()?;
        started
            .recv_timeout(INIT_DEADLINE)
            .ok()?
            .then_some(requests)
    }

    /// Serves requests until the channel closes, which is process exit.
    fn serve(incoming: Receiver<Request>) {
        for request in incoming {
            let outcome = show(&request.title, &request.body);
            let _ = request.answer.send(outcome);
        }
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
        window.destroy();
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
