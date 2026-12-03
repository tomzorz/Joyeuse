//! The chroot Soloist and PulseAudio run in, and how programs start there.
//!
//! The stock rootfs has glibc 2.23; Soloist needs 2.38. build_soloist_root.sh
//! puts a minimal Debian armhf tree (glibc, PulseAudio, curl, CA certificates)
//! read-only at [`root`]. At start the subsystem mounts what the tree needs
//! that a squashfs cannot hold: the kernel filesystems, two tmpfs (PulseAudio's
//! socket, Soloist's cache), the speaker's resolv.conf, and [`STATE`] for
//! everything that must survive a reboot.

use std::ffi::{CStr, CString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

/// The tree, read-only in the rootfs: Joyeuse's, or the same tree an Encore
/// rootfs has under its own name (see legacy.rs).
pub fn root() -> &'static str {
    static ROOT: OnceLock<&'static str> = OnceLock::new();
    ROOT.get_or_init(|| {
        crate::legacy::rootfs_path(
            "/usr/lib/joyeuse/soloist-root",
            "/usr/lib/encore/soloist-root",
        )
    })
}

/// [`root`] for chroot(2), built before any fork: the child may not allocate.
fn root_c() -> &'static CStr {
    static ROOT_C: OnceLock<CString> = OnceLock::new();
    ROOT_C.get_or_init(|| CString::new(root()).expect("a static path has no NUL"))
}

/// PulseAudio's configuration, as seen inside the tree; an Encore-built tree
/// names it after Encore.
pub fn pulse_config() -> &'static str {
    if host("/etc/pulse/joyeuse.pa").exists() {
        "/etc/pulse/joyeuse.pa"
    } else {
        "/etc/pulse/encore.pa"
    }
}
/// Soloist's persistent state on /lsync, mounted on `/var/lib/soloist` in the
/// tree: `data/` (the stored key, login and device id), `bin/` (the downloaded
/// build), and the `api-key-set` marker.
pub const STATE: &str = "/lsync/joyeuse/soloist";

/// Paths as seen inside the tree.
pub const IN_DATA: &str = "/var/lib/soloist/data";
pub const IN_BIN: &str = "/var/lib/soloist/bin/soloist";
pub const IN_CACHE: &str = "/var/cache/soloist";
/// Soloist's WebSocket API, loopback only: it has no authentication.
pub const WS: &str = "127.0.0.1:8099";

/// PulseAudio's socket directory and runtime directory, on the tree's /tmp.
const PULSE_DIRS: [&str; 2] = ["tmp/pulse", "tmp/pulse-run"];

/// PulseAudio's daemon.conf, read as `~/.config/pulse/daemon.conf` with HOME
/// at /var/lib/soloist, i.e. [`STATE`]. With flat volumes on, recording a sink
/// input hands over its audio before its volume (Soloist's Spotify slider);
/// without them the recording carries it (both checked on an Invoke).
const PULSE_DAEMON_CONF: &str = "flat-volumes = yes\n";

/// A path in [`STATE`], from the host side.
pub fn state(rel: &str) -> PathBuf {
    Path::new(STATE).join(rel)
}

/// A path inside the tree, from the host side (not for /var/lib/soloist,
/// which is [`STATE`]).
pub fn host(inside: &str) -> PathBuf {
    Path::new(root()).join(inside.trim_start_matches('/'))
}

/// Whether the firmware has the tree at all.
pub fn present() -> bool {
    host("/usr/bin/pulseaudio").exists()
}

/// Make the tree usable: state directories and mounts. Idempotent, so an
/// Joyeuse restart in the same boot finds the mounts in place.
pub fn prepare() -> io::Result<()> {
    std::fs::create_dir_all(state("data"))?;
    std::fs::create_dir_all(state("bin"))?;
    set_mode(Path::new(STATE), 0o700)?;
    // Written only when it differs: /lsync is flash.
    let conf = state(".config/pulse/daemon.conf");
    if std::fs::read_to_string(&conf).ok().as_deref() != Some(PULSE_DAEMON_CONF) {
        std::fs::create_dir_all(state(".config/pulse"))?;
        std::fs::write(&conf, PULSE_DAEMON_CONF)?;
    }

    bind("/proc", &host("/proc"))?;
    bind("/dev", &host("/dev"))?;
    bind("/sys", &host("/sys"))?;
    tmpfs(&host("/tmp"), "size=16m,mode=1777")?;
    // Soloist insists on a cache of at least 100 MB; RAM rather than wearing
    // and filling /lsync with it.
    tmpfs(&host(IN_CACHE), "size=112m,mode=0700")?;
    bind(STATE, &host("/var/lib/soloist"))?;
    // Joyeuse rewrites resolv.conf in place, so a bind of the file stays current.
    if let Ok(resolv) = std::fs::canonicalize("/etc/resolv.conf") {
        bind(&resolv.to_string_lossy(), &host("/etc/resolv.conf"))?;
    }
    for dir in PULSE_DIRS {
        std::fs::create_dir_all(host(dir))?;
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

fn mounted(target: &Path) -> bool {
    let target = target.to_string_lossy();
    std::fs::read_to_string("/proc/mounts")
        .map(|m| {
            m.lines()
                .any(|l| l.split_whitespace().nth(1) == Some(&target))
        })
        .unwrap_or(false)
}

fn bind(source: &str, target: &Path) -> io::Result<()> {
    mount(Some(source), target, None, libc::MS_BIND, None)
}

fn tmpfs(target: &Path, options: &str) -> io::Result<()> {
    mount(Some("tmpfs"), target, Some("tmpfs"), 0, Some(options))
}

fn mount(
    source: Option<&str>,
    target: &Path,
    fstype: Option<&str>,
    flags: libc::c_ulong,
    data: Option<&str>,
) -> io::Result<()> {
    if mounted(target) {
        return Ok(());
    }
    let cstr =
        |s: &str| CString::new(s).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e));
    let source = source.map(cstr).transpose()?;
    let target_c = cstr(&target.to_string_lossy())?;
    let fstype = fstype.map(cstr).transpose()?;
    let data = data.map(cstr).transpose()?;
    // SAFETY: every pointer is a valid NUL-terminated string that outlives the
    // call, or null where mount(2) allows it.
    let rc = unsafe {
        libc::mount(
            source.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            target_c.as_ptr(),
            fstype.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            flags,
            data.as_ref()
                .map_or(std::ptr::null(), |s| s.as_ptr() as *const libc::c_void),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        let e = io::Error::last_os_error();
        Err(io::Error::new(
            e.kind(),
            format!("mount on {}: {}", target.display(), e),
        ))
    }
}

/// The environment every program in the tree gets.
const ENV: [(&str, &str); 5] = [
    ("PATH", "/usr/bin:/bin"),
    ("HOME", "/var/lib/soloist"),
    ("LANG", "C.UTF-8"),
    ("XDG_RUNTIME_DIR", "/tmp/pulse-run"),
    ("PULSE_SERVER", "unix:/tmp/pulse/native"),
];

/// Runs in the child between fork and exec: only async-signal-safe calls.
fn enter_root(root: &CStr) -> io::Result<()> {
    // SAFETY: chroot(2) and chdir(2) with static NUL-terminated paths.
    unsafe {
        if libc::chroot(root.as_ptr()) != 0 || libc::chdir(c"/".as_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// `program` (a path inside the tree) and its arguments, run in the tree.
pub fn command(program: &str, args: &[&str]) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(program);
    c.args(args)
        .env_clear()
        .envs(ENV)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let root = root_c();
    // SAFETY: enter_root only makes async-signal-safe calls.
    unsafe {
        c.pre_exec(move || enter_root(root));
    }
    c
}

/// As [`command`], for a blocking reader thread.
pub fn std_command(program: &str, args: &[&str]) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut c = std::process::Command::new(program);
    c.args(args).env_clear().envs(ENV).stdin(Stdio::null());
    let root = root_c();
    // SAFETY: enter_root only makes async-signal-safe calls.
    unsafe {
        c.pre_exec(move || enter_root(root));
    }
    c
}

/// Kill whatever still runs in the tree: what an earlier Joyeuse left behind
/// if it died without cleaning up. A leftover PulseAudio would hold the socket
/// and a leftover Soloist the Connect identity.
pub fn kill_leftovers() -> usize {
    let mut killed = 0;
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return 0;
    };
    for entry in procs.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if std::fs::read_link(entry.path().join("root")).is_ok_and(|r| r == Path::new(root())) {
            // SAFETY: kill(2) on a pid we just read; at worst it is gone.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            killed += 1;
        }
    }
    killed
}
