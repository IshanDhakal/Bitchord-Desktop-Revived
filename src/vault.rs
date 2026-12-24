//! Secrets (the Google and Spotify sign-ins) in the OS credential store: Windows
//! Credential Manager, encrypted to the signed-in Windows user, on macOS the login
//! Keychain, or on Linux the Secret Service (GNOME Keyring, KWallet).
//!
//! A credential holds at most 2,560 bytes and a Google cookie is close to that, so a
//! secret is split over numbered entries: `name`, `name #2`, `name #3`, …
//! Linux without a Secret Service running, a Keychain or a Credential Manager that
//! refuses, and other systems keep the secret in a file only this user can read, in
//! the data folder.

use std::path::Path;

const SERVICE: &str = "bitchord";

#[cfg(windows)]
pub(crate) fn install_profile_dir() -> anyhow::Result<std::path::PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", SERVICE).ok_or_else(|| anyhow::anyhow!("no profile directory"))?;
    // On Windows ProjectDirs uses %AppData%\bitchord\data.
    Ok(dirs.data_dir().parent().expect("data directory has a parent").to_owned())
}

/// The installer calls this before launching the app, using its original user's token.
#[cfg(windows)]
pub(crate) fn reset_install_profile() -> anyhow::Result<()> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // Inno cannot recover the original token if Setup started already elevated.
    // Fail closed before touching either the profile or the credential store.
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: The token is queried into a correctly sized buffer and then closed.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let result = GetTokenInformation(token, TokenElevation, Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut size);
        let _ = CloseHandle(token);
        result?;
    }
    anyhow::ensure!(elevation.TokenIsElevated == 0, "profile reset requires an unelevated user");

    let files = match std::fs::remove_dir_all(install_profile_dir()?) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
    let credentials = clear_windows_credentials();
    files?;
    credentials?;
    Ok(())
}

#[cfg(windows)]
fn clear_windows_credentials() -> windows::core::Result<()> {
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW, CredEnumerateW, CredFree};
    use windows::core::PCWSTR;

    let mut count = 0;
    let mut entries = std::ptr::null_mut();
    let mut result = Ok(());
    // SAFETY: CredEnumerateW owns the array, its entries and their target strings
    // until CredFree. No pointer escapes this block.
    unsafe {
        let not_found = ERROR_NOT_FOUND.to_hresult();
        match CredEnumerateW(PCWSTR::null(), None, &mut count, &mut entries) {
            Err(e) if e.code() == not_found => return Ok(()),
            other => other?,
        }
        for i in 0..count as usize {
            // Wine can pack entries and their strings without alignment padding.
            let entry = (*entries.add(i)).read_unaligned();
            if entry.Type != CRED_TYPE_GENERIC {
                continue;
            }
            let mut target = Vec::new();
            loop {
                let unit = entry.TargetName.0.add(target.len()).read_unaligned();
                target.push(unit);
                if unit == 0 {
                    break;
                }
            }
            // keyring uses "user.service"; numbered parts change only "user".
            let name = String::from_utf16_lossy(&target[..target.len() - 1]);
            if !is_default_credential(&name) {
                continue;
            }
            if let Err(e) = CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) {
                if e.code() != not_found {
                    result = Err(e);
                }
            }
        }
        CredFree(entries.cast());
    }
    result
}

#[cfg(any(windows, test))]
fn is_default_credential(name: &str) -> bool {
    let Some((user, service)) = name.rsplit_once('.') else { return false };
    if !service.eq_ignore_ascii_case(SERVICE) {
        return false;
    }
    let base = if let Some((base, number)) = user.rsplit_once(" #") {
        if number.starts_with('0') || !number.bytes().all(|c| c.is_ascii_digit()) ||
            !number.parse::<usize>().is_ok_and(|n| n >= 2)
        {
            return false;
        }
        base
    } else {
        user
    };
    // Non-default usernames include a data path before the optional chunk suffix.
    ["google session", "spotify sp_dc", "discord token", "lastfm", "proxy"]
        .iter().any(|key| base.eq_ignore_ascii_case(key))
}

#[cfg(test)]
#[test]
fn reset_matches_only_default_credential_targets() {
    for target in ["google session.bitchord", "spotify sp_dc #2.BITCHORD", "discord token #15.bitchord", "lastfm.bitchord", "proxy.bitchord"] {
        assert!(is_default_credential(target), "{target}");
    }
    for target in [
        r"google session (C:\BitChord\data).bitchord",
        r"spotify sp_dc (D:\alt.profile #2) #3.bitchord",
        "proxy #1.bitchord", "proxy #02.bitchord", "proxy #x.bitchord",
        "unrelated.bitchord", "lastfm.ytm-rs",
    ] {
        assert!(!is_default_credential(target), "{target}");
    }
}

/// The credential names for `name`, scoped to the data folder when it isn't the
/// default one (`YTM_DATA_DIR` dev profiles, tests), so those never share or touch
/// the real sign-ins.
fn key(name: &str, data_dir: &Path) -> String {
    let default = directories::ProjectDirs::from("", "", "bitchord").map(|d| d.data_dir().to_path_buf());
    if default.as_deref() == Some(data_dir) {
        name.to_owned()
    } else {
        format!("{name} ({})", data_dir.display())
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod store {
    /// Credential Manager's limit on one secret. Secrets written in parts are read back
    /// by this size everywhere, so those saved in parts by earlier versions still load.
    const CHUNK: usize = 2560;
    /// How much of a secret one entry holds when written. The Keychain and the Secret
    /// Service have no such limit, and on macOS every entry asks for access on its own
    /// (after each update, since the app is signed ad hoc), so there the whole secret
    /// goes in one entry: one prompt instead of one per part.
    #[cfg(windows)]
    const WRITE_CHUNK: usize = CHUNK;
    #[cfg(not(windows))]
    const WRITE_CHUNK: usize = usize::MAX;
    /// One store operation at a time: writes and deletes from several threads at once
    /// can be lost (stale parts were left behind in testing).
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(test)]
    pub fn tests_entry(key: &str, part: usize) -> keyring::Entry {
        entry(key, part).unwrap()
    }

    fn entry(key: &str, part: usize) -> keyring::Result<keyring::Entry> {
        entry_in(super::SERVICE, key, part)
    }

    fn entry_in(service: &str, key: &str, part: usize) -> keyring::Result<keyring::Entry> {
        let user = if part == 0 { key.to_owned() } else { format!("{key} #{}", part + 1) };
        keyring::Entry::new(service, &user)
    }

    pub fn get(key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for part in 0.. {
            match entry(key, part)?.get_secret() {
                Ok(bytes) => {
                    let full = bytes.len() == CHUNK;
                    out.extend(bytes);
                    if !full {
                        break;
                    }
                }
                Err(keyring::Error::NoEntry) if part == 0 => return Ok(None),
                Err(keyring::Error::NoEntry) => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Some(out))
    }

    pub fn set(key: &str, secret: &[u8]) -> anyhow::Result<()> {
        let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // A secret of an exact multiple of CHUNK ends with an empty part, so reading knows
        // where it stops. Written whole (WRITE_CHUNK), one of exactly CHUNK bytes makes the
        // reader look for a second part, which isn't there: `delete_from` below removes
        // any an earlier version left.
        let mut parts: Vec<&[u8]> = secret.chunks(WRITE_CHUNK).collect();
        if (WRITE_CHUNK == CHUNK && secret.len().is_multiple_of(CHUNK)) || secret.is_empty() {
            parts.push(&[]);
        }
        for (i, part) in parts.iter().enumerate() {
            entry(key, i)?.set_secret(part)?;
        }
        delete_from(key, parts.len())
    }

    pub fn delete(key: &str) -> anyhow::Result<()> {
        let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        delete_from(key, 0)
    }

    /// Delete parts `first..` (left over from a longer secret).
    fn delete_from(key: &str, first: usize) -> anyhow::Result<()> {
        for part in first.. {
            match entry(key, part)?.delete_credential() {
                Ok(()) => {}
                Err(keyring::Error::NoEntry) => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

mod file {
    use std::path::{Path, PathBuf};

    /// What the file holds. Its mode keeps other users out where files have one; on
    /// Windows they don't, so there it's encrypted to the signed-in Windows user, as the
    /// Credential Manager's entries are: another account or another PC can't read it.
    #[cfg(not(windows))]
    fn seal(secret: &[u8]) -> anyhow::Result<Vec<u8>> {
        Ok(secret.to_vec())
    }

    #[cfg(not(windows))]
    fn unseal(sealed: Vec<u8>) -> anyhow::Result<Vec<u8>> {
        Ok(sealed)
    }

    #[cfg(windows)]
    fn seal(secret: &[u8]) -> anyhow::Result<Vec<u8>> {
        protect(secret, true)
    }

    #[cfg(windows)]
    fn unseal(sealed: Vec<u8>) -> anyhow::Result<Vec<u8>> {
        protect(&sealed, false)
    }

    /// Encrypt (or decrypt) with the Windows user's own key. Never asks anything.
    #[cfg(windows)]
    fn protect(data: &[u8], encrypt: bool) -> anyhow::Result<Vec<u8>> {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};
        let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(data.len())?, pbData: data.as_ptr().cast_mut() };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: `input` points at `data` for the length of the call and is only read.
        // `output` is Windows' own allocation, copied out and freed once here.
        unsafe {
            if encrypt {
                CryptProtectData(&input, windows::core::PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)?;
            } else {
                CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)?;
            }
            if output.pbData.is_null() {
                return Ok(Vec::new());
            }
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(Some(HLOCAL(output.pbData.cast())));
            Ok(bytes)
        }
    }

    /// No store here: the secret is a file named after its key, in the data folder.
    fn path(key: &str, dir: &Path) -> PathBuf {
        let safe: String = key.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        dir.join(format!("{safe}.secret"))
    }

    pub fn get(key: &str, dir: &Path) -> anyhow::Result<Option<Vec<u8>>> {
        match std::fs::read(path(key, dir)) {
            Ok(b) => Ok(Some(unseal(b)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn set(key: &str, dir: &Path, secret: &[u8]) -> anyhow::Result<()> {
        use std::io::Write;
        let sealed = seal(secret)?;
        // Beside it and renamed over it: the sign-in is saved again with every cookie
        // Google sends, and a crash in the middle of writing it in place left an empty
        // or half file, which loads as signed out.
        let path = path(key, dir);
        let tmp = path.with_extension("secret.tmp");
        let _one = one_at_a_time(dir)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let saved = options
            .open(&tmp)
            .and_then(|mut f| {
                f.write_all(&sealed)?;
                f.sync_all()
            })
            .and_then(|()| std::fs::rename(&tmp, &path));
        if saved.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        Ok(saved?)
    }

    pub fn delete(key: &str, dir: &Path) -> anyhow::Result<()> {
        // No folder: no secret in it to delete (opening it for the lock is how that shows).
        let _one = match one_at_a_time(dir) {
            Ok(one) => one,
            Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => return Ok(()),
            Err(e) => return Err(e),
        };
        // And one a crash left half saved beside it. Both go, whichever fails.
        let gone = |p: PathBuf| match std::fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
        let file = gone(path(key, dir));
        let half = gone(path(key, dir).with_extension("secret.tmp"));
        Ok(file.and(half)?)
    }

    /// One save or delete at a time, in this process and across processes: the mutex
    /// serializes threads, and the folder lock (`flock_dir`) the processes. Two saves
    /// would write the same companion file beside the secret, and interleaved the
    /// first rename takes it and the second's rename finds nothing (`ENOENT`) — a
    /// failed save although its write landed; a delete could likewise take the
    /// companion from under a save. Two BitChord processes can both be alive (the
    /// single-instance takeover gives up and lets the second start), so the mutex
    /// alone doesn't cover it.
    #[cfg(unix)]
    fn one_at_a_time(dir: &Path) -> anyhow::Result<OneAtATime> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let one = ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(OneAtATime { _one: one, _folder: flock_dir(dir)? })
    }

    #[cfg(unix)]
    struct OneAtATime {
        _one: std::sync::MutexGuard<'static, ()>,
        _folder: FolderLock,
    }

    /// Windows has no flock: a named mutex named to the data folder stands in for it,
    /// so two BitChord processes — the single-instance takeover lets both live —
    /// take their turns instead of sharing the `.tmp` companion file (one's rename
    /// can take it from under the other's write: a stored secret half written, a
    /// save reporting success, the other's rename failing `NotFound`). The mutex is
    /// `Local\` — this user's session, the files being theirs — and dies with the
    /// handle, so a crash mid-save can't leave the next launch locked out (no lock
    /// file left among the secrets either).
    #[cfg(not(unix))]
    fn one_at_a_time(dir: &Path) -> anyhow::Result<OneAtATime> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let one = ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(OneAtATime { _one: one, _mutex: NamedMutex::acquire(dir)? })
    }

    #[cfg(not(unix))]
    struct OneAtATime {
        _one: std::sync::MutexGuard<'static, ()>,
        _mutex: NamedMutex,
    }

    /// A named Windows mutex held for its life: `CreateMutexW` by a name keyed to the
    /// data folder, waited for like every other holder, released and closed on drop.
    #[cfg(not(unix))]
    struct NamedMutex(*mut std::ffi::c_void);

    #[cfg(not(unix))]
    impl NamedMutex {
        fn acquire(dir: &Path) -> anyhow::Result<Self> {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            Path::hash(dir, &mut h);
            // `Local\` is the current session's namespace: the secrets are the
            // signed-in user's, not the machine's.
            let name: Vec<u16> = format!("Local\\bitchord vault {}", h.finish()).encode_utf16().chain([0]).collect();
            // SAFETY: Win32 — the handle is created here, the name outlives the call.
            let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
            anyhow::ensure!(!handle.is_null(), "CreateMutexW failed: {}", std::io::Error::last_os_error());
            // SAFETY: Win32 — the handle is valid and owned from here until drop.
            // WAIT_ABANDONED (0x80) grants it too: the last owner crashed, and its
            // half-written companion is cleaned up by a delete, as a flock released by
            // the crash would be.
            let waited = unsafe { WaitForSingleObject(handle, u32::MAX) };
            if waited != 0 && waited != 0x80 {
                let e = std::io::Error::last_os_error();
                unsafe { CloseHandle(handle) };
                anyhow::bail!("waiting for the vault's lock failed: {e}");
            }
            Ok(NamedMutex(handle))
        }
    }

    #[cfg(not(unix))]
    impl Drop for NamedMutex {
        fn drop(&mut self) {
            // SAFETY: Win32 — the handle is ours and valid until now; a release
            // before close is what returns the mutex to the next waiter.
            unsafe {
                ReleaseMutex(self.0);
                CloseHandle(self.0);
            }
        }
    }

    #[cfg(not(unix))]
    #[allow(non_snake_case)]
    unsafe extern "system" {
        fn CreateMutexW(attributes: *const std::ffi::c_void, initial_owner: i32, name: *const u16) -> *mut std::ffi::c_void;
        fn WaitForSingleObject(handle: *mut std::ffi::c_void, millis: u32) -> u32;
        fn ReleaseMutex(handle: *mut std::ffi::c_void) -> i32;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }

    /// The data folder, flocked for the duration of a save or delete. Flocking the
    /// folder itself needs no lock file left among the secrets, and the lock dies
    /// with the fd — process exit included, so a crash mid-save can't leave the
    /// next launch locked out.
    #[cfg(unix)]
    pub(super) fn flock_dir(dir: &Path) -> anyhow::Result<FolderLock> {
        use std::os::unix::io::AsRawFd;
        let dir = std::fs::File::open(dir)?;
        loop {
            // SAFETY: `dir` owns the fd for the whole call, and flock only reads it.
            if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(FolderLock { _file: dir });
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(err.into());
            }
        }
    }

    /// The flocked folder: dropping it closes the fd, which releases the lock.
    #[cfg(unix)]
    pub(super) struct FolderLock {
        _file: std::fs::File,
    }
}

/// The store: Windows Credential Manager, the Keychain on macOS or the Secret Service
/// on Linux when it takes the secret, otherwise the file in `dir`.
mod either {
    use std::path::Path;

    /// Tests leave the desktop's keyring alone unless asked (`YTM_TEST_KEYRING=1`): a
    /// locked one doesn't refuse, it waits on its unlock prompt, and the test run with it.
    /// The Credential Manager never asks anything, so on Windows they use it.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    pub fn use_store() -> bool {
        !cfg!(test) || cfg!(windows) || std::env::var_os("YTM_TEST_KEYRING").is_some()
    }

    pub fn get(key: &str, dir: &Path) -> anyhow::Result<Option<Vec<u8>>> {
        // The file first: `set` removes it whenever the store takes a save, so one that's
        // there holds a save the store refused, newer than what the store kept (Google's
        // rotated cookies, while the keyring had a hiccup). The next save that reaches the
        // store moves it back there; doing that here could race a save and undo it.
        let in_file = super::file::get(key, dir);
        if let Ok(Some(s)) = in_file {
            return Ok(Some(s));
        }
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if use_store() {
            match super::store::get(key) {
                Ok(Some(s)) => return Ok(Some(s)),
                Ok(None) => {}
                Err(e) => log::debug!("credential store unavailable: {e:#}"),
            }
        }
        in_file
    }

    pub fn set(key: &str, dir: &Path, secret: &[u8]) -> anyhow::Result<()> {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if use_store() {
            match super::store::set(key, secret) {
                // Saved in the keyring: drop any copy an earlier run left in a file.
                Ok(()) => return super::file::delete(key, dir),
                Err(e) => log::info!("no credential store, keeping {key:?} in a file: {e:#}"),
            }
        }
        super::file::set(key, dir, secret)
    }

    pub fn delete(key: &str, dir: &Path) -> anyhow::Result<()> {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if use_store()
            && let Err(e) = super::store::delete(key)
        {
            log::debug!("credential store unavailable: {e:#}");
        }
        super::file::delete(key, dir)
    }
}

use either as backend;

/// The secret saved under `name`, if any.
pub fn get(name: &str, data_dir: &Path) -> Option<Vec<u8>> {
    backend::get(&key(name, data_dir), data_dir).unwrap_or_else(|e| {
        log::warn!("couldn't read {name} from the credential store: {e:#}");
        None
    })
}

pub fn set(name: &str, data_dir: &Path, secret: &[u8]) -> anyhow::Result<()> {
    backend::set(&key(name, data_dir), data_dir, secret)
}

pub fn delete(name: &str, data_dir: &Path) {
    if let Err(e) = backend::delete(&key(name, data_dir), data_dir) {
        log::warn!("couldn't delete {name} from the credential store: {e:#}");
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn round_trip_across_chunks() {
        let key = &format!("bitchord vault test {}", std::process::id());
        for len in [0, 10, 2560, 2561, 6000, 100] {
            let secret: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            super::store::set(key, &secret).unwrap();
            assert_eq!(super::store::get(key).unwrap().unwrap(), secret, "{len} bytes");
        }
        super::store::delete(key).unwrap();
        assert!(super::store::get(key).unwrap().is_none());
    }
}

#[cfg(all(test, windows))]
mod stress {
    #[test]
    #[ignore]
    fn parallel_stress() {
        let pid = std::process::id();
        let handles: Vec<_> = (0..4)
            .map(|t| {
                std::thread::spawn(move || {
                    for round in 0..15 {
                        let key = format!("bitchord stress {pid} {t}");
                        super::store::set(&key, &vec![7u8; 6000]).unwrap();
                        super::store::set(&key, &[7u8; 100]).unwrap();
                        assert_eq!(super::store::get(&key).unwrap().unwrap().len(), 100, "round {round}");
                        super::store::delete(&key).unwrap();
                        for part in 0..3 {
                            assert!(matches!(super::store::tests_entry(&key, part).get_secret(), Err(keyring::Error::NoEntry)), "thread {t} round {round} part {part} left");
                        }
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod unix_tests {
    #[test]
    fn round_trip_in_keyring_or_file() {
        let dir = std::env::temp_dir().join(format!("bitchord-vault-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for len in [0, 10, 2560, 2561, 6000, 100] {
            let secret: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            super::set("test", &dir, &secret).unwrap();
            assert_eq!(super::get("test", &dir).unwrap(), secret, "{len} bytes");
        }
        let in_keyring = super::either::use_store() && super::store::get(&super::key("test", &dir)).ok().flatten().is_some();
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).collect();
        // Exactly one copy: in the keyring, or in an owner-only file.
        if in_keyring {
            assert!(files.is_empty(), "keyring secret also left in a file");
        } else {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        eprintln!("stored in {}", if in_keyring { "the credential store" } else { "a file" });
        super::delete("test", &dir);
        assert!(super::get("test", &dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Saving over a secret in a file replaces the file whole: what's there stays as it
    /// was until the new one is complete, so a crash mid-save can't leave half of it.
    #[test]
    fn a_file_secret_is_replaced_whole() {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("bitchord-vault-file-test-{}", std::process::id()));
        // A leftover from a crashed run would fail the file-counting below: start clean.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        super::file::set("test", &dir, b"old session").unwrap();
        let file = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        // Open as a load would be when the save comes in.
        let mut before = std::fs::File::open(&file).unwrap();
        super::file::set("test", &dir, b"new session, longer").unwrap();
        let mut seen = String::new();
        before.read_to_string(&mut seen).unwrap();
        assert_eq!(seen, "old session", "the file was rewritten in place");
        assert_eq!(super::file::get("test", &dir).unwrap().unwrap(), b"new session, longer");
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files, std::slice::from_ref(&file), "only the secret's file is left");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        // Deleting takes a half-saved one beside it too: a crash's leftover can't outlive the sign-out.
        std::fs::write(dir.join("test.secret.tmp"), b"half").unwrap();
        super::file::delete("test", &dir).unwrap();
        assert!(super::file::get("test", &dir).unwrap().is_none());
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none(), "the half-saved file is left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A second holder of the folder lock waits for the first: per open file
    /// description, so it stands in for another BitChord process saving at the same
    /// moment, which must not rename the same companion file out from under the first.
    #[test]
    fn the_folder_lock_waits_for_the_holder() {
        use std::sync::mpsc;
        let dir = std::env::temp_dir().join(format!("bitchord-vault-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let held = super::file::flock_dir(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        let waiting_dir = dir.clone();
        let waiter = std::thread::spawn(move || {
            let _lock = super::file::flock_dir(&waiting_dir).unwrap();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "second lock taken while the first was held");
        drop(held);
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("second lock never taken");
        waiter.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save the keyring refused went to a file, and the keyring kept the one before.
    /// The file's is the one that loads, and once the keyring takes a save again the file
    /// goes. In the desktop's keyring, so only when asked: `YTM_TEST_KEYRING=1 cargo test vault`
    #[test]
    fn a_save_the_keyring_refused_wins_over_its_older_copy() {
        if !super::either::use_store() {
            eprintln!("YTM_TEST_KEYRING not set: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("bitchord-vault-refused-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = &super::key("test", &dir);
        if super::store::set(key, b"old session").is_err() {
            eprintln!("no credential store here, skipped");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        super::file::set(key, &dir, b"rotated session").unwrap();
        assert_eq!(super::get("test", &dir).unwrap(), b"rotated session", "the keyring's older copy loaded");
        super::set("test", &dir, b"next session").unwrap();
        assert_eq!(super::store::get(key).unwrap().unwrap(), b"next session");
        assert!(super::file::get(key, &dir).unwrap().is_none(), "the file stayed after the keyring took a save");
        assert_eq!(super::get("test", &dir).unwrap(), b"next session");
        super::delete("test", &dir);
        assert!(super::get("test", &dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A secret an earlier version saved in parts still loads, and the next save puts it
    /// in one entry and removes the old parts. In the desktop's keyring, so only when asked:
    /// `YTM_TEST_KEYRING=1 cargo test vault`
    #[test]
    fn parts_from_earlier_versions() {
        if !super::either::use_store() {
            eprintln!("YTM_TEST_KEYRING not set: skipped");
            return;
        }
        let key = &format!("bitchord vault parts test {}", std::process::id());
        let old: Vec<u8> = (0..2660).map(|i| (i % 251) as u8).collect();
        let (first, second) = old.split_at(2560);
        let part = |i| super::store::tests_entry(key, i);
        if part(0).set_secret(first).is_err() {
            eprintln!("no credential store here, skipped");
            return;
        }
        part(1).set_secret(second).unwrap();
        assert_eq!(super::store::get(key).unwrap().unwrap(), old);
        let new = vec![7u8; 3000];
        super::store::set(key, &new).unwrap();
        assert_eq!(super::store::get(key).unwrap().unwrap(), new);
        assert!(matches!(part(1).get_secret(), Err(keyring::Error::NoEntry)), "old second part left");
        super::store::delete(key).unwrap();
        assert!(super::store::get(key).unwrap().is_none());
    }
}
