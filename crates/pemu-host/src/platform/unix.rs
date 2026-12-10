//! The POSIX platform services, shared by macOS and Linux: owner-only mode bits, `setsid` for the
//! detached daemon, the shutdown signal handlers, `/dev/tty` plus foreground process group for
//! console detection, and the uid ownership check. [`Posix`] is the value both host modules hand
//! out for those services; [`super::macos`] and [`super::linux`] add what only they have.
//!
//! Only this module, the host modules beside it and `paths` may call raw OS process APIs. The C
//! entry points are declared by hand, since std already links libc, so there is no `libc`
//! dependency or build script.

use std::fs::{DirBuilder, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    Console, DaemonSpawn, DetachedChild, OwnerOnly, PlatformError, ShutdownFlag, ShutdownSignal,
    Signals,
};

pub const FILE_MODE: u32 = 0o600;
pub const DIR_MODE: u32 = 0o700;
/// The permission bits that must all be clear: group and other.
pub const FOREIGN_BITS: u32 = 0o077;
/// `O_NOFOLLOW` (`fcntl.h`): the open fails with `ELOOP` when the final component is a symlink.
/// A symlink planted at `<runtime role>/serve.json` would otherwise redirect the daemon token, and
/// the read check, which follows links, would pass the same user's 0600 target.
///
/// aarch64 has its own value (`arch/arm64/include/uapi/asm/fcntl.h`: `0100000`); x86_64 keeps the
/// asm-generic `0400000`. Other architectures differ again (on arm `0400000` is `O_LARGEFILE`), so
/// the crate root refuses any Linux arch but these two at build time.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const O_NOFOLLOW: i32 = 0o100_000;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const O_NOFOLLOW: i32 = 0o400_000;
/// The BSD-derived systems std supports keep `sys/fcntl.h`'s value.
#[cfg(not(target_os = "linux"))]
const O_NOFOLLOW: i32 = 0x0100;
/// `O_NONBLOCK` (`fcntl.h`): opening a FIFO returns at once instead of waiting for a writer, so
/// [`super::open_regular_no_follow`] can refuse it after the open.
#[cfg(target_os = "linux")]
const O_NONBLOCK: i32 = 0o4000;
#[cfg(not(target_os = "linux"))]
const O_NONBLOCK: i32 = 0x0004;

/// The POSIX arm of [`super::open_regular_no_follow`]: `O_NOFOLLOW | O_NONBLOCK`, and the opened
/// handle must be the `(dev, ino)` that `expected` describes.
pub(crate) fn open_read_no_follow(
    path: &Path,
    expected: &std::fs::Metadata,
) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)?;
    let opened = file.metadata()?;
    if opened.dev() != expected.dev() || opened.ino() != expected.ino() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the file changed between the check and the open",
        ));
    }
    Ok(file)
}

// SAFETY of the declarations: libc entry points with a stable ABI that std links; they take no
// arguments and cannot fail.
unsafe extern "C" {
    fn getuid() -> u32;
    fn geteuid() -> u32;
}

/// Makes a FIFO at `path` with `mkfifo(3)` for tests. In process rather than spawning `mkfifo(1)`:
/// a child forked while another test holds an `flock` inherits that lock until it execs.
#[cfg(test)]
pub(crate) fn make_fifo(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    /// `mode_t` is 16 bits on macOS and 32 bits on Linux.
    #[cfg(target_os = "linux")]
    type ModeT = u32;
    #[cfg(not(target_os = "linux"))]
    type ModeT = u16;
    unsafe extern "C" {
        /// POSIX `mkfifo(3)`.
        fn mkfifo(path: *const std::ffi::c_char, mode: ModeT) -> i32;
    }
    let text = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: `text` is a NUL-terminated string that outlives the call, which only reads it.
    if unsafe { mkfifo(text.as_ptr(), 0o600) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub(crate) fn owned_by_current_user(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (std::fs::metadata(path), current_uid()) {
        (Ok(meta), Some(uid)) => meta.uid() == uid,
        _ => false,
    }
}

/// The uid an owner-only file must belong to. Real and effective ids must match, so a set-user-id
/// run cannot accept a file that belongs to neither.
fn current_uid() -> Option<u32> {
    // SAFETY: neither call has a failure mode or a side effect.
    let (real, effective) = unsafe { (getuid(), geteuid()) };
    (real == effective).then_some(real)
}

/// The POSIX half of the platform traits, handed out by [`super::macos::MacOs`] and
/// [`super::linux::Linux`].
pub struct Posix;

pub(crate) static POSIX: Posix = Posix;

impl OwnerOnly for Posix {
    /// Creates the directory with mode 0700 in the `mkdir` call itself, parents too; the umask can
    /// only take bits away. `DirBuilder::recursive` applies the mode only to directories it
    /// creates, so the leaf and every created level must pass [`OwnerOnly::check`], and every
    /// pre-existing one [`check_ancestor`], which accepts a stock 0750 home or 0755 `/Users`.
    fn create_dir(&self, path: &Path) -> Result<(), PlatformError> {
        let existing = deepest_existing(path);
        if let Some(ancestor) = existing.as_deref() {
            for level in ancestor.ancestors().filter(|a| !a.as_os_str().is_empty()) {
                check_ancestor(level)?;
            }
        }
        if let Err(e) = DirBuilder::new()
            .mode(DIR_MODE)
            .recursive(true)
            .create(path)
        {
            return Err(PlatformError::io(path, e));
        }
        for dir in created_levels(existing.as_deref(), path) {
            self.check(&dir)?;
        }
        Ok(())
    }

    /// One non-recursive `mkdir(2)` with mode 0700, failing with `EEXIST` on anything already at
    /// `path`. The new directory is then held to [`OwnerOnly::check`].
    fn create_new_dir(&self, path: &Path) -> Result<(), PlatformError> {
        DirBuilder::new()
            .mode(DIR_MODE)
            .create(path)
            .map_err(|e| PlatformError::io(path, e))?;
        self.check(path)
    }

    /// Opens `path` for writing, creating it with mode 0600. An existing file keeps its mode and
    /// may not be made private afterwards, so it is opened without `O_TRUNC`, the descriptor is
    /// checked, and only then `set_len(0)`: a refusal leaves the token or discovery file exactly
    /// as found. [`O_NOFOLLOW`] refuses a symlink at `path` before any write.
    fn create_file(&self, path: &Path) -> Result<File, PlatformError> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .custom_flags(O_NOFOLLOW)
            .mode(FILE_MODE)
            .open(path)
            .map_err(|e| PlatformError::io(path, e))?;
        check_metadata(
            path,
            &file.metadata().map_err(|e| PlatformError::io(path, e))?,
        )?;
        file.set_len(0).map_err(|e| PlatformError::io(path, e))?;
        Ok(file)
    }

    /// Creates `path` with mode 0600 and `O_EXCL`, failing on anything already there, a symlink
    /// included. The metadata check still runs, for the umask.
    fn create_new_file(&self, path: &Path) -> Result<File, PlatformError> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(O_NOFOLLOW)
            .mode(FILE_MODE)
            .open(path)
            .map_err(|e| PlatformError::io(path, e))?;
        check_metadata(
            path,
            &file.metadata().map_err(|e| PlatformError::io(path, e))?,
        )?;
        Ok(file)
    }

    /// Owner uid equals the current uid and `mode & 0o077 == 0`. `metadata` follows symlinks on
    /// purpose: it describes what an open reaches, and a symlink's own mode is always 0777.
    fn check(&self, path: &Path) -> Result<(), PlatformError> {
        let meta = std::fs::metadata(path).map_err(|e| PlatformError::io(path, e))?;
        check_metadata(path, &meta)
    }
}

// SAFETY of the declarations below: POSIX entry points of libc, which std already links, with the
// signatures written beside them. None takes a pointer, and each fails with a negative return.
unsafe extern "C" {
    /// POSIX `setsid(2)`: makes the caller a session leader with no controlling terminal; -1 only
    /// for a process-group leader, which a freshly forked child never is.
    fn setsid() -> i32;
    /// POSIX `getsid(2)`: the session id of `pid`, or -1.
    #[cfg(test)]
    fn getsid(pid: i32) -> i32;
    fn getpgrp() -> i32;
    /// POSIX `tcgetpgrp(3)`: the foreground process group of the terminal on `fd`, or -1.
    fn tcgetpgrp(fd: i32) -> i32;
    fn isatty(fd: i32) -> i32;
    /// POSIX `signal(3)`: installs `handler` (an `extern "C" fn(i32)` cast to `usize`) for `sig`
    /// and returns the previous one, or `SIG_ERR`.
    fn signal(sig: i32, handler: usize) -> usize;
    /// POSIX `raise(3)`: sends `sig` to the calling thread.
    #[cfg(test)]
    fn raise(sig: i32) -> i32;
}

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIG_ERR: usize = usize::MAX;
#[cfg(test)]
const SIG_DFL: usize = 0;

const POSIX_SHUTDOWN_SIGNALS: &[ShutdownSignal] =
    &[ShutdownSignal::Interrupt, ShutdownSignal::Terminate];

/// The flag every installed handler sets. A handler runs between two arbitrary instructions, so it
/// stores one lock-free atomic and returns; the daemon's thread does the flushing.
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

extern "C" fn shutdown_handler(_sig: i32) {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

impl DaemonSpawn for Posix {
    /// Starts a new session in the child (`setsid` in `pre_exec`) and sends all three stdio handles
    /// to the null device. Out of the shell's session and foreground group, the child gets no
    /// `SIGHUP` when the terminal closes and no `Ctrl-C`. It writes its own log, so the parent can
    /// exit at once.
    fn spawn_detached(&self, command: &mut Command) -> Result<DetachedChild, PlatformError> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: the closure runs between `fork` and `exec`, where only async-signal-safe calls
        // are allowed; it calls `setsid` and nothing else.
        unsafe {
            command.pre_exec(|| match setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        command
            .spawn()
            .map(DetachedChild::new)
            .map_err(|e| PlatformError::io(std::path::PathBuf::new(), e))
    }
}

impl Signals for Posix {
    fn shutdown_signals(&self) -> &'static [ShutdownSignal] {
        POSIX_SHUTDOWN_SIGNALS
    }

    /// Installs the handler for `SIGINT` and `SIGTERM`. The flag is one process-wide cell, because
    /// signal dispositions are process-wide.
    fn install_shutdown(&self) -> Result<ShutdownFlag, PlatformError> {
        let flag = ShutdownFlag::from_static(&SHUTDOWN);
        for sig in [SIGINT, SIGTERM] {
            // SAFETY: `shutdown_handler` has the `extern "C"` signature `signal(3)` requires and
            // only stores to a lock-free atomic.
            let previous = unsafe { signal(sig, shutdown_handler as *const () as usize) };
            if previous == SIG_ERR {
                return Err(PlatformError::io(
                    std::path::PathBuf::new(),
                    std::io::Error::last_os_error(),
                ));
            }
        }
        Ok(flag)
    }
}

impl Console for Posix {
    /// The process has a controlling terminal and is in its foreground process group. The
    /// terminal is opened rather than fd 0 inspected, because a redirected stdin says nothing
    /// about a person; the foreground test rules out a background job, which `SIGTTOU` would stop
    /// at the prompt. A heuristic: a `script` or node-pty pseudo-terminal passes. The open goes
    /// through [`crate::paths::allow_controlling_terminal`], the one exemption of
    /// `refuse_device`.
    fn is_interactive(&self) -> bool {
        let path = crate::paths::allow_controlling_terminal();
        if crate::paths::refuse_device(path).is_err() {
            return false;
        }
        let Ok(tty) = std::fs::File::open(path) else {
            return false;
        };
        let fd = tty.as_raw_fd();
        // SAFETY: `fd` is open for the whole expression, and both calls only read terminal state.
        unsafe { isatty(fd) == 1 && tcgetpgrp(fd) == getpgrp() && getpgrp() != -1 }
    }
}

/// The deepest ancestor of `path` that already exists, `path` included. Everything below it is
/// what a recursive create makes and the emulator owns.
fn deepest_existing(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|a| !a.as_os_str().is_empty() && a.exists())
        .map(Path::to_path_buf)
}

/// The directories a recursive create of `leaf` is responsible for, outermost first. If `leaf`
/// already existed the list is `leaf` alone, so it is still re-checked.
fn created_levels(existing: Option<&Path>, leaf: &Path) -> Vec<PathBuf> {
    let mut levels: Vec<PathBuf> = leaf
        .ancestors()
        .take_while(|a| !a.as_os_str().is_empty() && Some(*a) != existing)
        .map(Path::to_path_buf)
        .collect();
    if levels.is_empty() {
        levels.push(leaf.to_path_buf());
    }
    levels.reverse();
    levels
}

/// Root's uid, the one other owner an ancestor may have (`/`, `/home`, `/tmp`).
const ROOT_UID: u32 = 0;
/// Group and other write: the bits that let somebody else rename or replace entries.
const FOREIGN_WRITE: u32 = 0o022;
/// The sticky bit: only an entry's owner may rename or delete it, which makes `/tmp` safe above
/// the tree.
const STICKY: u32 = 0o1000;

/// The rule for a directory the emulator did not create but passes through. Weaker than
/// [`OwnerOnly::check`] (a stock home is 0750 and `/Users` 0755), it demands what protects the tree
/// below: nobody else may rename or replace an entry (no group or other write unless sticky), and
/// the owner is this user or root.
fn check_ancestor(path: &Path) -> Result<(), PlatformError> {
    let meta = std::fs::metadata(path).map_err(|e| PlatformError::io(path, e))?;
    let Some(uid) = current_uid() else {
        return Err(PlatformError::wider(
            path,
            "the real and effective user ids differ, so there is no single \"current uid\" to \
             compare the owner against",
        ));
    };
    if meta.uid() != uid && meta.uid() != ROOT_UID {
        return Err(PlatformError::wider(
            path,
            format!(
                "an ancestor of the tree belongs to uid {}, which is neither uid {uid} nor root",
                meta.uid()
            ),
        ));
    }
    let mode = meta.mode() & 0o7777;
    if mode & FOREIGN_WRITE != 0 && mode & STICKY == 0 {
        return Err(PlatformError::wider(
            path,
            format!(
                "an ancestor of the tree has mode {mode:04o}, so another user may rename or \
                 replace what the emulator creates below it"
            ),
        ));
    }
    Ok(())
}

fn check_metadata(path: &Path, meta: &std::fs::Metadata) -> Result<(), PlatformError> {
    let Some(uid) = current_uid() else {
        return Err(PlatformError::wider(
            path,
            "the real and effective user ids differ, so there is no single \"current uid\" to \
             compare the owner against",
        ));
    };
    if meta.uid() != uid {
        return Err(PlatformError::wider(
            path,
            format!("it belongs to uid {}, not to uid {uid}", meta.uid()),
        ));
    }
    let mode = meta.mode() & 0o7777;
    if mode & FOREIGN_BITS != 0 {
        return Err(PlatformError::wider(
            path,
            format!("its mode is {mode:04o}, which grants group or other access"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::super::scratch_dir;
    use super::*;

    #[test]
    fn created_file_is_accepted_and_a_wider_one_is_refused() {
        let dir = scratch_dir("posix-owner-file");
        Posix.create_dir(&dir).expect("owner-only directory");
        let file = dir.join("token");
        {
            let handle = Posix.create_file(&file).expect("owner-only file");
            drop(handle);
        }
        let mode = std::fs::metadata(&file).expect("metadata").mode() & 0o7777;
        assert_eq!(mode, FILE_MODE, "created with the POSIX file mode");
        Posix
            .check(&file)
            .expect("the file it just created is owner-only");

        for wider in [0o640, 0o604, 0o666, 0o700] {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(wider))
                .expect("widen the mode");
            let refused = Posix.check(&file);
            if wider & FOREIGN_BITS == 0 {
                refused.expect("0700 grants nothing to group or other");
            } else {
                let detail = refused.expect_err("a wider mode is refused").to_string();
                assert!(
                    detail.contains("not owner-only") && detail.contains("group or other"),
                    "the refusal names the rule it broke: {detail}"
                );
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn created_directory_is_0700_and_a_wider_one_is_refused() {
        let dir = scratch_dir("posix-owner-dir");
        Posix.create_dir(&dir).expect("owner-only directory");
        let mode = std::fs::metadata(&dir).expect("metadata").mode() & 0o7777;
        assert_eq!(mode, DIR_MODE, "created with the POSIX directory mode");

        Posix
            .create_dir(&dir)
            .expect("an existing owner-only directory is not an error");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
            .expect("widen the mode");
        let refused = Posix
            .create_dir(&dir)
            .expect_err("a widened directory is refused, not repaired");
        assert_eq!(
            std::fs::metadata(&dir).expect("metadata").mode() & 0o7777,
            0o755,
            "the refusal changed nothing on disk"
        );
        assert!(refused.to_string().contains("0755"), "{refused}");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(DIR_MODE)).ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parents_are_created_owner_only() {
        let root = scratch_dir("posix-owner-parents");
        let leaf = root.join("boot-cache").join("entries");
        Posix.create_dir(&leaf).expect("owner-only directory tree");
        for dir in [&root, &root.join("boot-cache"), &leaf] {
            assert_eq!(
                std::fs::metadata(dir).expect("metadata").mode() & 0o7777,
                DIR_MODE,
                "every level of `{}` is owner-only",
                dir.display()
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// Regression: a `create_file` passing `truncate(true)` emptied the file before the owner-only
    /// check, so the caller got an error and a destroyed token or discovery file.
    #[test]
    fn a_refusal_leaves_the_file_it_refuses_untouched() {
        let dir = scratch_dir("posix-refusal-keeps-content");
        Posix.create_dir(&dir).expect("owner-only directory");
        let file = dir.join("serve.json");
        let content = b"{\"token\":\"a-real-daemon-token\"}";
        std::fs::write(&file, content).expect("a file an earlier run left behind");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))
            .expect("widened by an earlier run or a different umask");

        let refused = Posix
            .create_file(&file)
            .expect_err("a widened file is refused");
        assert!(refused.to_string().contains("0644"), "{refused}");
        assert_eq!(
            std::fs::read(&file).expect("the file is still there"),
            content,
            "the refusal destroyed nothing, so the caller can still remove and recreate"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_accepted_file_is_still_truncated() {
        let dir = scratch_dir("posix-accepted-truncates");
        Posix.create_dir(&dir).expect("owner-only directory");
        let file = dir.join("token");
        {
            use std::io::Write;
            let mut handle = Posix.create_file(&file).expect("owner-only file");
            handle
                .write_all(b"the first, longer content")
                .expect("write");
        }
        {
            use std::io::Write;
            let mut handle = Posix.create_file(&file).expect("owner-only file");
            handle.write_all(b"short").expect("write");
        }
        assert_eq!(
            std::fs::read(&file).expect("read back"),
            b"short",
            "a create that is accepted starts the file empty"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_symlink_at_the_target_is_refused() {
        let dir = scratch_dir("posix-symlink-target");
        Posix.create_dir(&dir).expect("owner-only directory");
        let elsewhere = dir.join("notes.txt");
        let content = b"a file of the user's that is not the emulator's to write";
        std::fs::write(&elsewhere, content).expect("the link target");
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(FILE_MODE))
            .expect("owned by the same user, at the same mode, so `check` would accept it");
        let planted = dir.join("serve.json");
        std::os::unix::fs::symlink(&elsewhere, &planted).expect("plant the symlink");

        Posix
            .create_file(&planted)
            .expect_err("a symlink at the target is not a file this call may create");
        assert_eq!(
            std::fs::read(&elsewhere).expect("the target is still there"),
            content,
            "nothing was written through the link"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The second half matters: an owner-only rule on ancestors would refuse a stock 0750 home
    /// or 0755 home parent.
    #[test]
    fn a_foreign_writable_ancestor_is_refused_and_a_readable_one_is_not() {
        let root = scratch_dir("posix-ancestor");
        Posix.create_dir(&root).expect("owner-only directory");

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o750)).expect("chmod");
        Posix
            .create_dir(&root.join("run"))
            .expect("a group-readable ancestor is not the emulator's to refuse");

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        let refused = Posix
            .create_dir(&root.join("logs"))
            .expect_err("a foreign-writable ancestor is refused");
        assert!(
            refused.to_string().contains("0777") && refused.to_string().contains("rename"),
            "the refusal names the ancestor and the power it grants: {refused}"
        );
        assert!(
            !root.join("logs").exists() || Posix.check(&root.join("logs")).is_ok(),
            "the refusal is about the ancestor, not about what was created below it"
        );

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o1777)).expect("chmod");
        Posix
            .create_dir(&root.join("sticky"))
            .expect("a sticky world-writable ancestor lets only an entry's owner rename it");

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(DIR_MODE)).ok();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_new_directory_is_0700_and_exclusive() {
        let root = scratch_dir("posix-new-dir");
        Posix.create_dir(&root).expect("owner-only directory");
        let run = root.join("run-1");
        Posix.create_new_dir(&run).expect("a fresh name");
        assert_eq!(
            std::fs::metadata(&run).expect("metadata").mode() & 0o7777,
            DIR_MODE
        );
        let taken = Posix.create_new_dir(&run).expect_err("the name is taken");
        assert!(
            matches!(&taken, PlatformError::Io { source, .. } if source.kind() == std::io::ErrorKind::AlreadyExists),
            "{taken}"
        );
        std::os::unix::fs::symlink(&run, root.join("link")).expect("symlink");
        Posix
            .create_new_dir(&root.join("link"))
            .expect_err("a symlink is something already there");
        Posix
            .create_new_dir(&root.join("missing").join("run"))
            .expect_err("non-recursive: the parent must exist");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_current_uid_is_the_owner_of_a_file_this_process_creates() {
        let dir = scratch_dir("posix-owner-uid");
        Posix.create_dir(&dir).expect("owner-only directory");
        let uid = current_uid().expect("an ordinary run has one current uid");
        assert_eq!(
            std::fs::metadata(&dir).expect("metadata").uid(),
            uid,
            "the owner uid equals the current uid"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod service_tests {
    use std::time::{Duration, Instant};

    use super::super::scratch_dir;
    use super::*;

    /// Waits up to two seconds for `ready`, polling rather than sleeping a guessed amount.
    fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if ready() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn a_detached_child_runs_in_its_own_session() {
        let dir = scratch_dir("spawn-detached");
        Posix.create_dir(&dir).expect("owner-only directory");
        let marker = dir.join("started");
        let script = format!("printf started > '{}'; sleep 3", marker.to_string_lossy());
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(&script);
        let mut child = Posix
            .spawn_detached(&mut command)
            .expect("the detached spawn");

        wait_for("the detached child to run", || marker.exists());
        let pid = child.pid() as i32;
        // SAFETY: `getsid` only reads the session id of a live process.
        let (child_session, own_session) = unsafe { (getsid(pid), getsid(0)) };
        assert_eq!(
            child_session, pid,
            "`setsid` in `pre_exec` makes the child its own session leader"
        );
        assert_ne!(
            child_session, own_session,
            "the child left the session of the process that started it"
        );

        child.kill().expect("end the child");
        child.wait().expect("reap the child");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Names the marker file for [`spawn_helper_parent`], and by being set tells it that it is the
    /// intermediate parent of [`a_spawned_child_outlives_its_parent`].
    const OUTLIVE_MARKER: &str = "PEMU_TEST_OUTLIVE_MARKER";

    const OUTLIVE_HELPER: &str = "platform::unix::service_tests::spawn_helper_parent";

    /// Not an assertion: the intermediate parent [`a_spawned_child_outlives_its_parent`] re-runs
    /// this binary for. It spawns detached and returns, so its process exits while the child runs.
    /// Without [`OUTLIVE_MARKER`] it does nothing.
    #[test]
    fn spawn_helper_parent() {
        let Some(marker) = std::env::var_os(OUTLIVE_MARKER) else {
            return;
        };
        let marker = PathBuf::from(marker);
        // The grandchild appends to the marker about twenty times a second and stops on its own
        // after roughly three seconds, so the test needs no kill and leaves nothing behind.
        let script = format!(
            "i=0; while [ $i -lt 60 ]; do printf x >> '{}'; i=$((i+1)); sleep 0.05; done",
            marker.to_string_lossy()
        );
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(&script);
        Posix
            .spawn_detached(&mut command)
            .expect("the detached spawn");
    }

    /// A parent that stays alive can never show this, so the parent is a second copy of this
    /// binary filtered to [`spawn_helper_parent`]: it spawns and exits, `status()` reaps it, and
    /// the grandchild's marker must keep growing after that.
    #[test]
    fn a_spawned_child_outlives_its_parent() {
        let dir = scratch_dir("spawn-outlives");
        Posix.create_dir(&dir).expect("owner-only directory");
        let marker = dir.join("alive");

        let status = Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", OUTLIVE_HELPER])
            .env(OUTLIVE_MARKER, &marker)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run the intermediate parent");
        assert!(
            status.success(),
            "the intermediate parent ran the detached spawn: {status}"
        );

        wait_for("the detached grandchild to start", || marker.exists());
        let seen = std::fs::metadata(&marker).map_or(0, |m| m.len());
        wait_for("the child to go on running after its parent exited", || {
            std::fs::metadata(&marker).is_ok_and(|m| m.len() > seen)
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_spawn_that_cannot_start_reports_the_error() {
        let missing = scratch_dir("spawn-missing").join("no-such-program");
        let mut command = Command::new(&missing);
        let e = Posix
            .spawn_detached(&mut command)
            .expect_err("a program that does not exist");
        assert!(
            !e.is_unsupported(),
            "a missing program is not an unsupported host: {e}"
        );
    }

    /// `SIGINT` is raised on this thread and the default disposition put back afterwards.
    #[test]
    fn the_shutdown_handler_catches_the_posix_signals() {
        assert_eq!(
            Posix.shutdown_signals(),
            &[ShutdownSignal::Interrupt, ShutdownSignal::Terminate],
            "SIGINT and SIGTERM on a POSIX host"
        );
        let flag = Posix.install_shutdown().expect("install the handler");
        assert!(!flag.is_set(), "nothing has been delivered yet");
        // SAFETY: `raise` delivers to the calling thread, where the handler installed above
        // stores to one atomic and returns.
        let delivered = unsafe { raise(SIGINT) };
        assert_eq!(delivered, 0, "raise(SIGINT) succeeded");
        assert!(flag.is_set(), "the handler set the shutdown flag");
        // SAFETY: restoring the default disposition of SIGINT for the rest of the test run.
        unsafe {
            signal(SIGINT, SIG_DFL);
            signal(SIGTERM, SIG_DFL);
        }
    }

    /// The value depends on how the test was started (it is a heuristic), so only stability and
    /// agreement with the terminal's existence are asserted.
    #[test]
    fn console_detection_is_consistent_with_the_controlling_terminal() {
        let interactive = Posix.is_interactive();
        assert_eq!(interactive, Posix.is_interactive(), "a stable answer");
        if std::fs::File::open(crate::paths::allow_controlling_terminal()).is_err() {
            assert!(
                !interactive,
                "no controlling terminal means no interactive console"
            );
        }
    }
}
