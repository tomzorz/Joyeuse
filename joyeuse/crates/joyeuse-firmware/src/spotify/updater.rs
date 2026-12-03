//! Getting Soloist onto the speaker and keeping it current.
//!
//! Spotify forbids redistributing Soloist, so it is never in the firmware: the
//! speaker downloads Spotify's own build, with the tree's curl, into
//! `/lsync/joyeuse/soloist/bin`. Each build stops working 90 days after its
//! build date, and Spotify publishes new builds at the same URL, so the
//! subsystem checks daily whether the published build changed (its ETag or
//! Last-Modified header) and installs it. A new build replaces the old one only
//! after it has run `--version` in the tree.

use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use super::root;

/// Spotify's linux/arm build.
pub const URL: &str = "https://soloist-builds.spotifycdn.com/soloist_release_arm32.tar.gz";

/// Spotify's builds stop working this long after they were built.
const LIFETIME_SECS: i64 = 90 * 86_400;

/// The installed build.
#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    /// `soloist --version`'s line, e.g. `soloist 1.4.0.24 build 1795996873 (20261130) …`.
    pub version: String,
    /// When it was built, in Unix seconds. The days it has left are only
    /// meaningful once the speaker's clock is synced (it has no RTC).
    pub build_time: i64,
}

/// When the build of `soloist --version`'s line was made, in Unix seconds: the
/// number after `build`, else midnight UTC of the first `(YYYYMMDD)`.
pub fn build_time(version_line: &str) -> Option<i64> {
    let mut words = version_line.split_whitespace();
    while let Some(word) = words.next() {
        if word == "build" {
            if let Some(secs) = words.next().and_then(|w| w.parse::<i64>().ok()) {
                return Some(secs);
            }
        }
    }
    build_date(version_line).map(|(y, m, d)| days_from_civil(y, m, d) * 86_400)
}

/// The build date in `soloist --version`'s line: the first `(YYYYMMDD)`.
pub fn build_date(version_line: &str) -> Option<(i64, u32, u32)> {
    version_line.split_whitespace().find_map(|word| {
        let digits = word.strip_prefix('(')?.strip_suffix(')')?;
        if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let y = digits[..4].parse().ok()?;
        let m = digits[4..6].parse().ok()?;
        let d = digits[6..].parse().ok()?;
        ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y, m, d))
    })
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// days_from_civil).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Whole days a build made at `build_time` has left at `now` (Unix seconds),
/// counted the way Soloist reports it ("client expires in N days").
pub fn days_left(build_time: i64, now: i64) -> i32 {
    (build_time + LIFETIME_SECS - now).div_euclid(86_400) as i32
}

/// As [`days_left`], for the build of `soloist --version`'s line.
#[cfg(test)]
pub fn expires_in_days(version_line: &str, now: i64) -> Option<i32> {
    Some(days_left(build_time(version_line)?, now))
}

/// Run a program in the tree, with a timeout, returning its stdout.
async fn run(program: &str, args: &[&str], timeout: Duration) -> Result<String> {
    let mut command = root::command(program, args);
    command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let out = tokio::time::timeout(timeout, command.output())
        .await
        .with_context(|| format!("{program} timed out"))?
        .with_context(|| format!("cannot run {program}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{program} failed ({}): {}", out.status, err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `--version` of the build at `inside` (a path in the tree).
async fn version_of(inside: &str) -> Result<Installed> {
    let out = run(inside, &["--version"], Duration::from_secs(20)).await?;
    let version = out.lines().next().unwrap_or_default().trim().to_string();
    let build_time =
        build_time(&version).with_context(|| format!("no build date in {version:?}"))?;
    Ok(Installed {
        version,
        build_time,
    })
}

/// The installed build, if there is one that runs.
pub async fn installed() -> Option<Installed> {
    if !root::state("bin/soloist").exists() {
        return None;
    }
    version_of(root::IN_BIN).await.ok()
}

/// What identifies the published build: its ETag, else its Last-Modified.
pub async fn published_tag() -> Result<String> {
    let head = run(
        "/usr/bin/curl",
        &["-fsSIL", "--max-time", "30", URL],
        Duration::from_secs(40),
    )
    .await?;
    // After redirects, the last response's headers count.
    let mut tag = None;
    for line in head.lines() {
        let line = line.trim();
        if line.starts_with("HTTP/") {
            tag = None;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            if name == "etag" || (name == "last-modified" && tag.is_none()) {
                tag = Some(value.trim().to_string());
            }
        }
    }
    tag.context("the download has neither an ETag nor a Last-Modified header")
}

/// The tag of the installed build, as recorded when it was installed.
pub fn installed_tag() -> Option<String> {
    std::fs::read_to_string(root::state("bin/tag"))
        .ok()
        .map(|s| s.trim().to_string())
}

/// Download the published build and install it in place of the current one.
pub async fn install(tag: &str) -> Result<Installed> {
    let bin = root::state("bin");
    let tarball = bin.join("download.tar.gz");
    let staging = bin.join("new");
    let _ = std::fs::remove_file(&tarball);
    let _ = std::fs::remove_dir_all(&staging);

    run(
        "/usr/bin/curl",
        &[
            "-fsSL",
            "--retry",
            "3",
            "--max-time",
            "600",
            "-o",
            "/var/lib/soloist/bin/download.tar.gz",
            URL,
        ],
        Duration::from_secs(660),
    )
    .await
    .context("download failed")?;

    // The host's busybox unpacks it: the tree has no tar.
    std::fs::create_dir_all(&staging)?;
    let unpack = tokio::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"gunzip -c "$0" | tar -x -C "$1" soloist"#)
        .arg(&tarball)
        .arg(&staging)
        .status()
        .await
        .context("cannot run gunzip and tar")?;
    let _ = std::fs::remove_file(&tarball);
    let new = staging.join("soloist");
    if !unpack.success() || !new.exists() {
        let _ = std::fs::remove_dir_all(&staging);
        bail!("the download holds no soloist binary");
    }
    set_executable(&new)?;

    // Downloads only start once the clock is synced, so the expiry is real.
    let installed = match version_of("/var/lib/soloist/bin/new/soloist").await {
        Ok(v) if days_left(v.build_time, now()) > 0 => v,
        Ok(v) => {
            let _ = std::fs::remove_dir_all(&staging);
            bail!("the published build has already expired ({})", v.version);
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e.context("the new build does not run"));
        }
    };
    std::fs::rename(&new, bin.join("soloist"))?;
    std::fs::write(bin.join("tag"), tag)?;
    let _ = std::fs::remove_dir_all(&staging);
    Ok(installed)
}

fn set_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: &str = "soloist 1.4.0.24 build 1795996873 (20261130) (gcedbef4d51) (linux/arm)";

    #[test]
    fn reads_the_build_date() {
        assert_eq!(build_date(V), Some((2026, 11, 30)));
        // The commit hash in parentheses is not a date.
        assert_eq!(build_date("soloist 1.0 (gcedbef4d51)"), None);
        assert_eq!(build_date("soloist 1.0 (20261340)"), None);
        assert_eq!(build_date(""), None);
    }

    #[test]
    fn civil_days_match_known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2026, 11, 30), 20_787);
    }

    #[test]
    fn reads_the_build_time() {
        // "build 1795996873" is the build's Unix time, 2026-11-29 23:21:13 UTC.
        assert_eq!(build_time(V), Some(1_795_996_873));
        // Without it, midnight UTC of the date.
        assert_eq!(build_time("soloist 1.0 (20261130)"), Some(20_787 * 86_400));
        assert_eq!(build_time("soloist 1.0"), None);
    }

    #[test]
    fn expiry_counts_ninety_days_from_the_build() {
        // On 2026-11-30 at 01:54:21 UTC this build logged "client expires in 89 days".
        assert_eq!(expires_in_days(V, 1_796_003_661), Some(89));
        let built = 1_795_996_873;
        assert_eq!(expires_in_days(V, built), Some(90));
        assert_eq!(expires_in_days(V, built + 90 * 86_400 - 1), Some(0));
        assert_eq!(expires_in_days(V, built + 90 * 86_400), Some(0));
        assert_eq!(expires_in_days(V, built + 90 * 86_400 + 1), Some(-1));
        assert_eq!(expires_in_days("no date", built), None);
    }
}
