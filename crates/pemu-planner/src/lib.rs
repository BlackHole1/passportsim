//! Pure flash-plan builder and refusal rules; native execution only with feature `device`.

/// The device boot console: the allow-listed line shapes and the redaction.
pub mod console;
pub mod flow;
/// MD5 (RFC 1321). Public because the rehearsal target computes the region digest over its own
/// emulated flash.
pub mod md5;
pub mod plan;
pub mod rehearse;
pub mod rules;
pub mod stub_md5;

// Feature `device` builds on macOS, Windows and Linux; other hosts compile the pure planner.
#[cfg(all(
    feature = "device",
    not(any(target_os = "macos", windows, target_os = "linux"))
))]
compile_error!(
    "feature `device` builds on macOS, Windows and Linux only; build \
     without it and use the pure planner, which returns E_HOST_UNSUPPORTED for a real-device flash"
);

// The Linux arm declares `fcntl.h` and `ioctl` numbers by hand (`exec/linux.rs`), which hold for
// x86_64 and aarch64 only.
#[cfg(all(
    feature = "device",
    target_os = "linux",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
compile_error!(
    "feature `device` supports Linux on x86_64 and aarch64 only: the port's fcntl.h and ioctl \
     constants are declared for these two architectures"
);

// `cargo xtask layering` exempts the `device` feature from the core-crate API rules, but
// clippy.toml cannot be scoped to a feature, so the module allows its two lints here.
#[cfg(feature = "device")]
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub mod exec;
