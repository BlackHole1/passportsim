//! macOS-only platform services: the QoS class machine threads ask for, the native confirmation
//! alert in a window-server session, and the OS version. The POSIX half — owner-only mode bits, the
//! detached `setsid` spawn, the shutdown signals and console detection — is [`super::unix`],
//! shared with Linux.
//!
//! Only this module and its siblings may call raw OS process APIs. The libSystem functions are
//! declared by hand, since std already links them, so there is no `libc` dependency or build
//! script.

use std::path::PathBuf;

use super::unix;
use super::{
    Confirmation, Console, CrashReportOptOut, CrashReports, DaemonSpawn, Dialog,
    DialogAvailability, Host, OwnerOnly, PlatformError, QosClass, Signals, ThreadQos,
    gated_on_availability,
};

pub struct MacOs;

impl Host for MacOs {
    /// The POSIX services, shared with Linux.
    fn owner_only(&self) -> &dyn OwnerOnly {
        &unix::POSIX
    }

    /// `ProductName` and `ProductVersion` from the system version file (what `sw_vers` prints),
    /// read directly so `doctor` spawns no process.
    fn os_version(&self) -> Result<String, PlatformError> {
        const PLIST: &str = "/System/Library/CoreServices/SystemVersion.plist";
        let text = std::fs::read_to_string(PLIST).map_err(|e| PlatformError::io(PLIST, e))?;
        let value = |key: &str| {
            let at = text.find(&format!("<key>{key}</key>"))?;
            let rest = &text[at..];
            let open = rest.find("<string>")? + "<string>".len();
            let close = rest[open..].find("</string>")?;
            Some(rest[open..open + close].trim().to_owned())
        };
        match (value("ProductName"), value("ProductVersion")) {
            (Some(name), Some(version)) => Ok(format!("{name} {version}")),
            _ => Err(PlatformError::io(
                PLIST,
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "no ProductName or ProductVersion",
                ),
            )),
        }
    }

    fn daemon_spawn(&self) -> &dyn DaemonSpawn {
        &unix::POSIX
    }

    fn signals(&self) -> &dyn Signals {
        &unix::POSIX
    }

    fn console(&self) -> &dyn Console {
        &unix::POSIX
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

const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

unsafe extern "C" {
    /// `pthread/qos.h`: sets the calling thread's QoS class; 0 on success, an errno otherwise.
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    fn qos_class_self() -> u32;
}

fn qos_class(raw: u32) -> QosClass {
    match raw {
        0x21 => QosClass::UserInteractive,
        0x19 => QosClass::UserInitiated,
        0x15 => QosClass::Default,
        0x11 => QosClass::Utility,
        0x09 => QosClass::Background,
        0x00 => QosClass::Unspecified,
        _ => QosClass::Unknown,
    }
}

impl ThreadQos for MacOs {
    /// A failed request is an error, not a class, so a report never claims a class not granted.
    fn request_interactive(&self) -> Result<QosClass, PlatformError> {
        // SAFETY: no pointers; changes only the calling thread's class and reports failure by
        // return value.
        let status = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
        if status != 0 {
            return Err(PlatformError::io(
                PathBuf::new(),
                std::io::Error::from_raw_os_error(status),
            ));
        }
        self.current()
    }

    fn current(&self) -> Result<QosClass, PlatformError> {
        // SAFETY: no arguments; it reads the calling thread's class.
        Ok(qos_class(unsafe { qos_class_self() }))
    }
}

const CALLER_SECURITY_SESSION: i32 = -1;
/// `sessionHasGraphicAccess`: the session can draw, which a dialog needs.
const SESSION_HAS_GRAPHIC_ACCESS: u32 = 0x0010;

// SAFETY: `SessionGetInfo` is a documented Security.framework entry point with a stable ABI. Both
// pointers are out-parameters written before returning 0; an error leaves them untouched, which is
// why they are initialized first.
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    /// `OSStatus SessionGetInfo(SecuritySessionId session, SecuritySessionId *sessionId,
    /// SessionAttributeBits *attributes)`.
    #[allow(non_snake_case)]
    fn SessionGetInfo(session: i32, session_id: *mut i32, attributes: *mut u32) -> i32;
}

// The native confirmation alert.

const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
/// `kCFUserNotificationCautionAlertLevel` from the SDK's `CFUserNotification.h`: the levels run
/// stop 0, note 1, caution 2, plain 3. A write to real hardware is a caution.
const CF_USER_NOTIFICATION_CAUTION_ALERT_LEVEL: usize = 2;
/// `kCFUserNotificationDefaultResponse`: the default button, which is the confirm button here.
const CF_USER_NOTIFICATION_DEFAULT_RESPONSE: usize = 0;
/// `kCFUserNotificationAlternateResponse`: the decline button. Also the out-parameter's seed, so a
/// call that leaves it untouched reads as a decline, not as the 0 of the default button.
const CF_USER_NOTIFICATION_ALTERNATE_RESPONSE: usize = 1;
/// `kCFUserNotificationCancelResponse`: the window went away without a button. On macOS 27.2 this
/// is what a timeout returns (status 0 after the timeout, not the non-zero status the header
/// suggests); [`dialog_answer`] declines both readings.
const CF_USER_NOTIFICATION_CANCEL_RESPONSE: usize = 3;
/// The response bits that must equal [`CF_USER_NOTIFICATION_DEFAULT_RESPONSE`] for a confirmation:
/// the two button bits and the six reserved above them. Two bits would be a trap: the default
/// response is 0, so a reserved value such as 4 would read as Confirm.
const CF_USER_NOTIFICATION_RESPONSE_MASK: usize = 0xFF;
/// How long the alert waits before [`dialog_answer`] reads a decline, so a wedged or headless
/// window server cannot block the command for ever. Long enough to read a plan.
const DIALOG_TIMEOUT_SECONDS: f64 = 120.0;
const DIALOG_CONFIRM_BUTTON: &str = "Confirm";
/// The decline button. Closing the window, the timeout and every other outcome also decline.
const DIALOG_DECLINE_BUTTON: &str = "Cancel";

// SAFETY of the declarations below: documented CoreFoundation entry points with a stable ABI and
// the C signatures written beside them. `CFTimeInterval` is `double`, `CFOptionFlags` and
// `CFIndex` are pointer-sized on both macOS targets, `CFStringEncoding` is `UInt32` and `Boolean`
// is `unsigned char`.
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    /// `CFStringRef CFStringCreateWithBytes(CFAllocatorRef alloc, const UInt8 *bytes, CFIndex
    /// numBytes, CFStringEncoding encoding, Boolean isExternalRepresentation)`. A null
    /// allocator is `kCFAllocatorDefault`. The caller owns the result.
    #[allow(non_snake_case)]
    fn CFStringCreateWithBytes(
        alloc: *const std::ffi::c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> *const std::ffi::c_void;

    /// `void CFRelease(CFTypeRef cf)`: `cf` must be a non-null reference this process owns.
    #[allow(non_snake_case)]
    fn CFRelease(cf: *const std::ffi::c_void);

    /// `SInt32 CFUserNotificationDisplayAlert(CFTimeInterval timeout, CFOptionFlags flags,
    /// CFURLRef iconURL, CFURLRef soundURL, CFURLRef localizationURL, CFStringRef alertHeader,
    /// CFStringRef alertMessage, CFStringRef defaultButtonTitle, CFStringRef
    /// alternateButtonTitle, CFStringRef otherButtonTitle, CFOptionFlags *responseFlags)`.
    /// Blocks until a person answers or `timeout` elapses; a non-zero status means the alert
    /// was not raised.
    #[allow(non_snake_case)]
    fn CFUserNotificationDisplayAlert(
        timeout: f64,
        flags: usize,
        icon_url: *const std::ffi::c_void,
        sound_url: *const std::ffi::c_void,
        localization_url: *const std::ffi::c_void,
        alert_header: *const std::ffi::c_void,
        alert_message: *const std::ffi::c_void,
        default_button_title: *const std::ffi::c_void,
        alternate_button_title: *const std::ffi::c_void,
        other_button_title: *const std::ffi::c_void,
        response_flags: *mut usize,
    ) -> i32;
}

/// A CoreFoundation string this process owns, released on drop, so [`raise_alert`] cannot leak one
/// when a later string fails.
struct CfString(*const std::ffi::c_void);

impl CfString {
    /// The UTF-8 bytes of `text` as a CoreFoundation string, copied as written: nothing shortens
    /// or rewrites what a person is asked to confirm.
    fn new(text: &str) -> Option<CfString> {
        let bytes = text.as_bytes();
        let len = isize::try_from(bytes.len()).ok()?;
        // SAFETY: `bytes` is valid for `len` bytes during the call, which copies them; a null
        // allocator is the default; the bytes are UTF-8 from a `&str`; there is no BOM.
        let raw = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                bytes.as_ptr(),
                len,
                CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        (!raw.is_null()).then_some(CfString(raw))
    }

    fn as_ptr(&self) -> *const std::ffi::c_void {
        self.0
    }
}

impl Drop for CfString {
    fn drop(&mut self) {
        // SAFETY: `self.0` is non-null (checked in `new`) and owned; `CfString` is neither `Copy`
        // nor `Clone`, so this runs once.
        unsafe { CFRelease(self.0) };
    }
}

/// What `CFUserNotificationDisplayAlert` answered. Only the default button is a yes: the alternate
/// button, a cancel (closed window, timeout), any unknown response and a non-zero status decline.
/// A pure function so the mapping is testable without a window server.
fn dialog_answer(status: i32, response: usize) -> Confirmation {
    // A non-zero status means no answer was received, so `response` is not read: it is treated as
    // the cancel response, like a timeout.
    let button = match status {
        0 => response & CF_USER_NOTIFICATION_RESPONSE_MASK,
        _ => CF_USER_NOTIFICATION_CANCEL_RESPONSE,
    };
    match button {
        CF_USER_NOTIFICATION_DEFAULT_RESPONSE => Confirmation::Confirmed,
        _ => Confirmation::Declined,
    }
}

/// Raises the alert and blocks until a person answers or [`DIALOG_TIMEOUT_SECONDS`] elapses. Only
/// called from [`Dialog::ask`] after [`Dialog::availability`] said `Available`.
fn raise_alert(title: &str, body: &str) -> Result<Confirmation, PlatformError> {
    let (Some(header), Some(message), Some(confirm), Some(decline)) = (
        CfString::new(title),
        CfString::new(body),
        CfString::new(DIALOG_CONFIRM_BUTTON),
        CfString::new(DIALOG_DECLINE_BUTTON),
    ) else {
        return Err(PlatformError::io(
            PathBuf::new(),
            std::io::Error::other(
                "the confirmation text could not be handed to CoreFoundation, so no dialog was \
                 raised",
            ),
        ));
    };
    // Seeded with the alternate response, never 0 (the default response), so an unwritten
    // out-parameter cannot read as a confirmation.
    let mut response: usize = CF_USER_NOTIFICATION_ALTERNATE_RESPONSE;
    // SAFETY: the four string references live until the end of this statement and are only read;
    // the three `CFURLRef` arguments and the other-button title are null ("omit"); `response` is a
    // live, initialized `CFOptionFlags` the call may write once.
    let status = unsafe {
        CFUserNotificationDisplayAlert(
            DIALOG_TIMEOUT_SECONDS,
            CF_USER_NOTIFICATION_CAUTION_ALERT_LEVEL,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            header.as_ptr(),
            message.as_ptr(),
            confirm.as_ptr(),
            decline.as_ptr(),
            std::ptr::null(),
            &mut response,
        )
    };
    Ok(dialog_answer(status, response))
}

impl Dialog for MacOs {
    /// Whether this process is in a session with a window server: `sessionHasGraphicAccess` of
    /// `SessionGetInfo`. An `ssh` login, a system `launchd` job and a build agent all lack it.
    fn availability(&self) -> DialogAvailability {
        let mut id: i32 = 0;
        let mut attributes: u32 = 0;
        // SAFETY: both out-parameters are valid for the call and written only on success;
        // `CALLER_SECURITY_SESSION` means "my own session".
        let status = unsafe { SessionGetInfo(CALLER_SECURITY_SESSION, &mut id, &mut attributes) };
        if status != 0 {
            return DialogAvailability::Unavailable(
                "this process is in no security session that could own a window",
            );
        }
        match attributes & SESSION_HAS_GRAPHIC_ACCESS != 0 {
            true => DialogAvailability::Available,
            false => DialogAvailability::Unavailable(
                "this session has no window server, so no dialog can be raised",
            ),
        }
    }

    /// The native alert, with no shell and no other process. Without a session that can draw it
    /// refuses with an error, raising nothing. Only the default button is a yes. `title` and
    /// `body` go in as written (already redacted), never the terminal path's one-time code. A human
    /// gate, not a security boundary: Accessibility rights can click it.
    fn ask(&self, title: &str, body: &str) -> Result<Confirmation, PlatformError> {
        gated_on_availability(self.availability(), || raise_alert(title, body))
    }
}

impl CrashReports for MacOs {
    /// Nothing is needed: ReportCrash records stack and registers rather than heap, so a report
    /// does not carry guest RAM or flash (unverified on macOS 27). The opt-out mechanism is
    /// Windows-only.
    fn opt_out(&self) -> Result<CrashReportOptOut, PlatformError> {
        Ok(CrashReportOptOut::NotNeeded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qos_classes_follow_sys_qos_h() {
        let named: Vec<&str> = [0x21, 0x19, 0x15, 0x11, 0x09, 0x00, 0x42]
            .into_iter()
            .map(|raw| qos_class(raw).as_str())
            .collect();
        assert_eq!(
            named,
            [
                "user-interactive",
                "user-initiated",
                "default",
                "utility",
                "background",
                "unspecified",
                "unknown"
            ]
        );
        assert_eq!(QOS_CLASS_USER_INTERACTIVE, 0x21);
    }

    /// A spawned thread reads `default` whatever its parent runs at, which is why every machine
    /// thread asks, and then reads back the class it asked for.
    #[test]
    fn a_spawned_thread_starts_at_default_and_reads_back_what_it_asked_for() {
        let (before, after) = std::thread::spawn(|| {
            let before = MacOs.current().expect("reads");
            let after = MacOs.request_interactive().expect("granted");
            (before, after)
        })
        .join()
        .expect("joins");
        assert_eq!(before, QosClass::Default);
        assert_eq!(after, QosClass::UserInteractive);
        assert_eq!(super::super::qos_report(Ok(after)), "user-interactive");
    }

    /// Never calls `ask` in a graphic session: that would put a real alert on the developer's
    /// screen for two minutes. The gate and the answer mapping have their own tests.
    #[test]
    fn the_dialog_never_answers_by_itself() {
        let availability = MacOs.availability();
        assert_eq!(
            availability,
            MacOs.availability(),
            "the availability of a session does not flicker"
        );
        if let DialogAvailability::Unavailable(why) = availability {
            let refused = MacOs
                .ask("Flash the device?", "This writes to the attached hardware.")
                .expect_err("no confirmation exists without a desktop to show one on");
            assert!(
                refused.to_string().contains(why),
                "the refusal carries the reason `availability` gave: {refused}"
            );
        }
    }

    /// Driven through `gated_on_availability` so it holds on a Mac whose session is available.
    #[test]
    fn the_availability_gate_refuses_without_raising_anything() {
        let refused = gated_on_availability(
            DialogAvailability::Unavailable("this session has no window server"),
            || panic!("the alert must not be raised when no desktop exists"),
        )
        .expect_err("a dialog that cannot be shown is never a confirmation");
        assert!(
            refused.to_string().contains("no window server"),
            "the reason travels to the caller, which falls through to another path: {refused}"
        );
    }

    #[test]
    fn only_the_default_button_is_a_confirmation() {
        assert_eq!(
            dialog_answer(0, CF_USER_NOTIFICATION_DEFAULT_RESPONSE),
            Confirmation::Confirmed,
            "the default button is the confirm button"
        );
        for response in [
            CF_USER_NOTIFICATION_ALTERNATE_RESPONSE,
            2, // kCFUserNotificationOtherResponse, a button this alert does not offer
            CF_USER_NOTIFICATION_CANCEL_RESPONSE,
            // A reserved value: 4 & 3 is 0, the default response, which is why the mask is not
            // two bits wide.
            4,
            0xFE,
        ] {
            assert_eq!(
                dialog_answer(0, response),
                Confirmation::Declined,
                "response {response} is not the default button, so it is a decline"
            );
        }
        for status in [-1, 1, i32::MIN, i32::MAX] {
            assert_eq!(
                dialog_answer(status, CF_USER_NOTIFICATION_DEFAULT_RESPONSE),
                Confirmation::Declined,
                "status {status} means the alert was never raised or received: the untouched \
                 out-parameter must not read as a yes"
            );
        }
    }

    /// The measured macOS 27.2 timeout (status 0, cancel response) is a decline.
    #[test]
    fn a_timed_out_alert_is_a_decline_as_this_host_reports_it() {
        assert_eq!(
            dialog_answer(0, CF_USER_NOTIFICATION_CANCEL_RESPONSE),
            Confirmation::Declined,
            "the timeout this host actually returns"
        );
        assert_eq!(
            dialog_answer(-1, CF_USER_NOTIFICATION_ALTERNATE_RESPONSE),
            Confirmation::Declined,
            "and the non-zero status a host that reported it the other way would return"
        );
    }

    /// The check-box and text-field bits (from bit 8) never change the answer; this alert offers
    /// neither, and the mask keeps that an assumption the code does not rely on.
    #[test]
    fn the_response_flags_are_read_by_their_button_bits_only() {
        let check_box_checked = 1usize << 8;
        assert_eq!(
            dialog_answer(0, CF_USER_NOTIFICATION_DEFAULT_RESPONSE | check_box_checked),
            Confirmation::Confirmed
        );
        assert_eq!(
            dialog_answer(
                0,
                CF_USER_NOTIFICATION_ALTERNATE_RESPONSE | check_box_checked
            ),
            Confirmation::Declined
        );
    }

    /// CoreFoundation accepts every shape a redacted prompt can take (empty, long, non-ASCII), so
    /// a prompt is never cut short on the way to the alert. The alert itself needs a window server.
    #[test]
    fn the_callers_text_reaches_corefoundation_whole() {
        let long = "Flash 3 segments to /dev/cu.usbmodem1101. ".repeat(200);
        for text in ["", "Flash the device?", "确认写入设备？ \u{1f9ff}", &long] {
            let string =
                CfString::new(text).expect("UTF-8 bytes are always a CoreFoundation string");
            assert!(!string.as_ptr().is_null(), "a usable reference");
        }
    }

    #[test]
    fn the_macos_crash_report_opt_out_is_not_needed() {
        assert_eq!(
            MacOs.opt_out().expect("no host call to fail"),
            CrashReportOptOut::NotNeeded
        );
    }
}
