//! Native host: daemon and instance pool, MCP (stdio and streamable HTTP), HTTP and WebSocket,
//! USB Serial/JTAG endpoints, pty (macOS and Linux), WISP relay, artifacts, boot cache and native
//! asset overrides. It also holds the host-specific layers every other crate goes through: directory
//! roles (`paths`) and platform services (`platform`).

// The Linux C constants this crate declares by hand (`platform::unix`, `platform::linux`,
// `endpoints::pty`) hold for x86_64 and aarch64 only: arm, powerpc, mips and others give `fcntl.h`
// and `ioctl` numbers other values, so a wrong one would silently drop a protection such as
// `O_NOFOLLOW`. Refused at build time rather than guessed.
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
compile_error!(
    "pemu-host supports Linux on x86_64 and aarch64 only: its hand-declared fcntl.h and ioctl \
     constants are those of these two architectures"
);

pub mod artifacts;
pub mod assets;
pub mod attach;
pub mod audio_root;
pub mod auth;
pub mod backend;
pub mod boot_cache;
pub mod build_dir;
pub mod build_id;
pub mod daemon;
pub mod device;
pub mod endpoints;
pub mod hooks;
pub mod host_file;
pub mod http;
pub mod hub;
pub mod mcp_http;
pub mod mcp_stdio;
pub mod pacing;
pub mod paths;
pub mod platform;
pub mod png;
pub mod pool;
pub mod relay_wisp;
pub mod wav;
pub mod webui;
pub mod ws;
