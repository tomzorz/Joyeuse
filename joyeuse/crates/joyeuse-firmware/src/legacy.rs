//! Running on a rootfs built by Encore, the project Joyeuse is forked from.
//!
//! Encore's boot scripts start whatever binary is at /lsync/encore/encore, so
//! they can start a Joyeuse binary too. Everything else Joyeuse expects under
//! its own name is then still under Encore's: the data folder, the name the
//! boot script promotes a staged update from, and the files baked into the
//! rootfs. This module is the one place those old names live; the rest of the
//! firmware asks it for a path and gets whichever this speaker has. A speaker
//! leaves this state with its first Joyeuse rootfs, whose boot script
//! (mount_partition.sh) makes the same data folder move before any binary runs.

use std::path::Path;

const DATA_DIR: &str = "/lsync/joyeuse";
const ENCORE_DATA_DIR: &str = "/lsync/encore";

/// Only a Joyeuse rootfs has this; its boot script promotes `joyeuse_next`.
const JOYEUSE_SUPERVISOR: &str = "/sbin/joyeuse_supervisor.sh";

/// Moves Encore's data folder to Joyeuse's, once, and leaves the old path as a
/// link to the new folder: through it, an Encore rootfs still finds the binary
/// it starts, the update it promotes and root's SSH keys. Runs before anything
/// reads the data folder; returns what it did, for the log, which is not open
/// yet when it runs.
pub fn migrate_data_dir() -> Option<String> {
    migrate(Path::new(ENCORE_DATA_DIR), Path::new(DATA_DIR))
}

fn migrate(old: &Path, new: &Path) -> Option<String> {
    // A link means the move already happened; a folder under the new name
    // means there is nothing of Encore's to take over.
    let old_is_folder = std::fs::symlink_metadata(old).is_ok_and(|m| m.is_dir());
    if !old_is_folder || new.exists() {
        return None;
    }
    if let Err(e) = std::fs::rename(old, new) {
        return Some(format!(
            "could not move {} to {}: {}",
            old.display(),
            new.display(),
            e
        ));
    }
    // A relative target, so the link survives the partition being mounted
    // elsewhere.
    let target = new.file_name().map(Path::new).unwrap_or(new);
    Some(match std::os::unix::fs::symlink(target, old) {
        Ok(()) => format!(
            "moved {} to {} and linked the old path",
            old.display(),
            new.display()
        ),
        Err(e) => format!(
            "moved {} to {}, but could not link the old path: {}",
            old.display(),
            new.display(),
            e
        ),
    })
}

/// Where an uploaded binary waits for the next boot: the name this rootfs's
/// boot script promotes. On an Encore rootfs that is Encore's, reached through
/// the link [`migrate_data_dir`] leaves.
pub fn staged_binary_path() -> &'static str {
    if Path::new(JOYEUSE_SUPERVISOR).exists() {
        "/lsync/joyeuse/joyeuse_next"
    } else {
        "/lsync/encore/encore_next"
    }
}

/// A file or folder baked into the rootfs: Joyeuse's path, or the path an
/// Encore rootfs has the same thing at when only that one exists.
pub fn rootfs_path(joyeuse: &'static str, encore: &'static str) -> &'static str {
    if !Path::new(joyeuse).exists() && Path::new(encore).exists() {
        encore
    } else {
        joyeuse
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("joyeuse-legacy-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn moves_the_encore_folder_and_links_the_old_path() {
        let dir = scratch("move");
        let (old, new) = (dir.join("encore"), dir.join("joyeuse"));
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("config.toml"), "x").unwrap();

        assert!(migrate(&old, &new).unwrap().starts_with("moved"));
        let read = |dir: &Path| std::fs::read_to_string(dir.join("config.toml")).unwrap();
        assert_eq!(read(&new), "x");
        let old_meta = std::fs::symlink_metadata(&old).unwrap();
        assert!(old_meta.file_type().is_symlink());
        // The old path still reaches the files, as an Encore rootfs needs.
        assert_eq!(read(&old), "x");
        // And a second run leaves it alone.
        assert_eq!(migrate(&old, &new), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leaves_both_alone_when_joyeuse_already_has_a_folder() {
        let dir = scratch("both");
        let (old, new) = (dir.join("encore"), dir.join("joyeuse"));
        std::fs::create_dir(&old).unwrap();
        std::fs::create_dir(&new).unwrap();

        assert_eq!(migrate(&old, &new), None);
        assert!(std::fs::symlink_metadata(&old).unwrap().is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rootfs_paths_prefer_joyeuse_and_fall_back_only_to_what_exists() {
        let dir = scratch("rootfs");
        let joyeuse: &'static str = dir.join("joyeuse.pa").to_string_lossy().into_owned().leak();
        let encore: &'static str = dir.join("encore.pa").to_string_lossy().into_owned().leak();

        assert_eq!(rootfs_path(joyeuse, encore), joyeuse);
        std::fs::write(encore, "").unwrap();
        assert_eq!(rootfs_path(joyeuse, encore), encore);
        std::fs::write(joyeuse, "").unwrap();
        assert_eq!(rootfs_path(joyeuse, encore), joyeuse);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
