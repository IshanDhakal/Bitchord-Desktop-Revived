use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};

// Older releases created unique part files with a writable NamedTempFile held
// continuously from creation through persist. They did not participate in flock.
// A kernel write lease excludes any open reader or writer, including old clients
// that never took an advisory lock. Filesystems without leases are left alone.
pub(super) fn clean_abandoned_parts(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().as_bytes().starts_with(b".appimage-part-")
            || !entry.file_type().is_ok_and(|t| t.is_file())
        {
            continue;
        }
        let path = entry.path();
        let Ok(file) = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        else {
            continue;
        };
        let Ok(meta) = file.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        // Use a normally ignored lease-break notification instead of SIGIO. The
        // descriptor holds the lease until unlink completes (or the check fails).
        let fd = file.as_raw_fd();
        // SAFETY: fd is live and both fcntl commands take integer arguments.
        let exclusive = unsafe {
            libc::fcntl(
                fd,
                linux_raw_sys::general::F_SETSIG as libc::c_int,
                libc::SIGURG,
            ) == 0
                && libc::fcntl(fd, libc::F_SETLEASE, libc::F_WRLCK) == 0
        };
        if exclusive
            && fs::symlink_metadata(&path)
                .is_ok_and(|m| (m.dev(), m.ino()) == (meta.dev(), meta.ino()))
        {
            let _ = fs::remove_file(path);
        }
    }
}

// Runtime paths go away on exit, even though the marker beside the binary remains
// available while it runs. An unpacked AppDir has no runtime environment.
pub(super) fn retry_target(
    exe: &Path,
    marked: bool,
    image: Option<PathBuf>,
    appdir: Option<PathBuf>,
) -> anyhow::Result<PathBuf> {
    let transient = |path: &Path| {
        path.components().any(|c| {
            let name = c.as_os_str().as_bytes();
            name.starts_with(b".mount_") || name.starts_with(b"appimage_extracted_")
        })
    };
    let runtime_dir = appdir.map(|dir| dir.canonicalize().unwrap_or(dir));
    if !marked
        || (!transient(exe)
            && !runtime_dir
                .as_deref()
                .is_some_and(|dir| exe.starts_with(dir)))
    {
        return Ok(exe.to_owned());
    }
    let path = image
        .filter(|p| p.is_absolute())
        .context("AppImage runtime didn't provide an absolute launch path")?;
    let path = path
        .canonicalize()
        .context("resolving the AppImage launch path")?;
    ensure!(
        !transient(&path)
            && !runtime_dir.as_deref().is_some_and(|d| path.starts_with(d))
            && path != exe,
        "AppImage launch path is inside the runtime directory"
    );
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: name is a live NUL-terminated path.
    ensure!(
        path.is_file()
            && unsafe {
                libc::faccessat(libc::AT_FDCWD, name.as_ptr(), libc::X_OK, libc::AT_EACCESS)
            } == 0,
        "AppImage launch path isn't an executable file"
    );
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn file_leases_available() -> bool {
        let path = std::env::temp_dir().join(format!(".appimage-lease-probe-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&path)
            .expect("create lease probe");
        let fd = file.as_raw_fd();
        // SAFETY: fd is live and F_SETLEASE takes an integer argument.
        let ok = unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::F_WRLCK) == 0 };
        let _ = std::fs::remove_file(&path);
        ok
    }

    #[test]
    fn only_abandoned_regular_parts_are_removed() {
        let leases = file_leases_available();
        let dir = tempfile::tempdir().unwrap();
        let active = tempfile::Builder::new()
            .prefix(".appimage-part-")
            .tempfile_in(dir.path())
            .unwrap();
        let abandoned = dir.path().join(".appimage-part-abandoned");
        let unrelated = dir.path().join("user-file");
        let link = dir.path().join(".appimage-part-link");
        fs::write(&abandoned, b"partial").unwrap();
        fs::write(&unrelated, b"keep").unwrap();
        symlink(&unrelated, &link).unwrap();
        clean_abandoned_parts(dir.path());
        // Preservation assertions run regardless of lease availability.
        assert!(active.path().exists());
        assert!(link.is_symlink());
        assert_eq!(fs::read(unrelated).unwrap(), b"keep");
        // Only the abandoned-file expectation depends on lease availability.
        if leases {
            assert!(!abandoned.exists());
        } else {
            assert!(abandoned.exists());
        }
    }

    struct Fixture {
        root: tempfile::TempDir,
        image: PathBuf,
        download: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let image = root.path().join("BitChord.AppImage");
            let download = root.path().join("download");
            fs::write(&image, b"old").unwrap();
            fs::write(&download, b"new").unwrap();
            fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
            Self {
                root,
                image,
                download,
            }
        }
    }

    #[test]
    fn mounted_retry_targets_even_a_read_only_image_and_keeps_unpacked_launches() {
        let f = Fixture::new();
        let appdir = f.root.path().join(".mount_BitChord");
        let mounted = appdir.join("usr/lib/bitchord/bitchord");
        fs::set_permissions(&f.image, fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(
            retry_target(&mounted, true, Some(f.image.clone()), Some(appdir)).unwrap(),
            f.image.canonicalize().unwrap(),
        );
        let unpacked = f
            .root
            .path()
            .join("squashfs-root/usr/lib/bitchord/bitchord");
        assert_eq!(retry_target(&unpacked, true, None, None).unwrap(), unpacked);
        let unrelated_runtime = f.root.path().join(".mount_OtherApp");
        assert_eq!(
            retry_target(
                &unpacked,
                true,
                Some(f.image.clone()),
                Some(unrelated_runtime)
            )
            .unwrap(),
            unpacked
        );
        assert_eq!(
            retry_target(&unpacked, false, Some(f.image.clone()), None).unwrap(),
            unpacked
        );
    }

    #[test]
    fn mounted_retry_rejects_missing_or_invalid_launch_paths() {
        let f = Fixture::new();
        let appdir = f.root.path().join(".mount_BitChord");
        let mounted = appdir.join("usr/lib/bitchord/bitchord");
        assert!(retry_target(&mounted, true, None, None).is_err());
        for invalid in [
            f.root.path().join("missing"),
            f.root.path().into(),
            f.download.clone(),
            "relative".into(),
        ] {
            assert!(retry_target(&mounted, true, Some(invalid), Some(appdir.clone())).is_err());
        }
    }
}
