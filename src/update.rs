//! Automatic updates from GitHub releases.
//!
//! Installed and portable builds download the package for their platform and apply
//! it only when the user selects "Restart to update". Ordinary quit and restart
//! leave it pending. Dev builds never update themselves.
//!
//! Linux .deb, .rpm and Arch packages link to the new package, and Flatpak updates
//! through Flatpak. AppImages link to the new image for manual replacement,
//! or to the release page if it was published without an image for this system.
//!
//! A download is checked against the SHA-256 GitHub's API gives for it before it's
//! unpacked or run, as is one kept from an earlier check.
//!
//! Release notes (the release's Markdown body) are kept per version: the one a check
//! finds, and any other on request ([`Updater::notes`]), for the update dialog, the
//! card shown after updating and Settings.
//!
//! Dev hooks: `YTM_UPDATE_FORCE=1` treats any build as installed; `YTM_UPDATE_AS=<ver>`
//! pretends to be that version; `YTM_UPDATE_FLATPAK=1` (Linux) acts as a Flatpak;
//! `YTM_UPDATE_DRYRUN=1` logs the install command
//! instead of running it; `YTM_UPDATE_FEED=<url>` reads the latest release from there.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

#[cfg(target_os = "linux")]
mod appimage;

const LATEST: &str = "https://api.github.com/repos/LoserDenji/Bitchord-Desktop-Revived/releases/latest";
const ALL_RELEASES: &str = "https://api.github.com/repos/LoserDenji/Bitchord-Desktop-Revived/releases";
const BY_TAG: &str = "https://api.github.com/repos/LoserDenji/Bitchord-Desktop-Revived/releases/tags/v";
pub const RELEASES: &str = "https://github.com/LoserDenji/Bitchord-Desktop-Revived/releases";

/// Release notes by version: `None` while fetching or when there are none.
type Notes = Arc<Mutex<std::collections::HashMap<String, Option<String>>>>;

/// A package asset a release does not have yet: the release page is linked instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingAsset {
    AppImage,
    Rpm,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    /// A newer version is out, for a copy that can't install it itself (the .deb, the
    /// Arch package, a Flatpak, or an AppImage that needs manual updating). The
    /// URL points to the package or, if unavailable, to the release page.
    Available { version: String, url: String, missing: Option<MissingAsset> },
    Downloading { version: String, percent: u8 },
    /// `installer` is the setup exe, or for the portable build the new bitchord.exe.
    Ready { version: String, installer: PathBuf },
    Failed(String),
}

#[derive(Clone)]
pub struct Updater {
    state: Arc<Mutex<State>>,
    dir: PathBuf,
    wake: Arc<dyn Fn() + Send + Sync>,
    notes: Notes,
    /// The nightly channel, rather than stable.
    nightly: Arc<std::sync::atomic::AtomicBool>,
}

/// What a nightly's version has between the base version and its build number.
const NIGHTLY: &str = "-nightly.";

/// The version this was built as: the release workflow's (`YTM_VERSION`), which for a
/// nightly is the version it leads up to with its build number
/// (`2.0.3-nightly.20261203` from Cargo.toml's 2.0.2), or Cargo.toml's.
pub fn build_version() -> String {
    option_env!("YTM_VERSION").filter(|v| !v.is_empty()).unwrap_or(env!("CARGO_PKG_VERSION")).to_owned()
}

pub fn current_version() -> String {
    std::env::var("YTM_UPDATE_AS").unwrap_or_else(|_| build_version())
}

/// Whether `version` is a nightly build's.
pub fn is_nightly(version: &str) -> bool {
    version.contains(NIGHTLY)
}

/// Which update channel to use at launch: the saved one, unless this is a nightly build
/// launched right after a stable one (replacing a stable package with a nightly leaves
/// `update_channel` as `"stable"` from the old copy, which would offer a downgrade).
/// In a Flatpak, Flatpak picks the version, so it's whichever this build is.
pub fn launch_nightly(saved: Option<&str>, last_version: Option<&str>, current_version: &str, flatpak: bool) -> bool {
    let current_nightly = is_nightly(current_version);
    if flatpak {
        return current_nightly;
    }
    let Some(saved_nightly) = saved.map(|v| v == "nightly") else {
        return current_nightly;
    };
    if current_nightly && !saved_nightly && last_version.is_some_and(|v| !is_nightly(v)) {
        return true;
    }
    saved_nightly
}

/// Whether this copy was installed by the installer (which leaves its uninstaller
/// beside the exe, or on Linux `install.sh` its `install.txt`), or on macOS runs from
/// an app bundle that isn't the portable one, so it's safe to update in place.
pub fn installed() -> bool {
    if std::env::var_os("YTM_UPDATE_FORCE").is_some() {
        return true;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    if cfg!(target_os = "macos") {
        return bundle_of(&exe).is_some() && portable_dir().is_none();
    }
    let marker = if cfg!(windows) { "unins000.exe" } else { "install.txt" };
    exe.parent().is_some_and(|d| d.join(marker).exists())
}

/// Whether this copy was installed from the .deb, which marks it with `deb.txt` beside
/// the binary (/usr/lib/bitchord). Apt owns it, so it never replaces itself.
pub fn deb() -> bool {
    static DEB: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEB.get_or_init(|| {
        cfg!(target_os = "linux")
            && std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("deb.txt").exists())).unwrap_or(false)
    })
}

/// Whether this copy was installed from the Arch package, which marks it with
/// `pacman.txt` beside the binary. Pacman owns it, so like the .deb it never
/// replaces itself.
pub fn pacman() -> bool {
    static PACMAN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PACMAN.get_or_init(|| cfg!(target_os = "linux") && std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("pacman.txt").exists())).unwrap_or(false))
}

/// Whether this copy was installed from the .rpm, which marks it with `rpm.txt` beside
/// the binary. Dnf or zypper owns it, so like the .deb it never replaces itself.
pub fn rpm() -> bool {
    static RPM: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RPM.get_or_init(|| cfg!(target_os = "linux") && std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("rpm.txt").exists())).unwrap_or(false))
}

/// Whether this copy runs from the AppImage, which marks it with `appimage.txt` beside
/// the binary inside it.
pub fn appimage() -> bool {
    static APPIMAGE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *APPIMAGE.get_or_init(|| cfg!(target_os = "linux") && std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("appimage.txt").exists())).unwrap_or(false))
}

/// Whether this copy runs as a Flatpak. Flatpak owns it, so like the .deb it never
/// replaces itself, and there's no package to download either: Flatpak updates it.
pub fn flatpak() -> bool {
    static FLATPAK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLATPAK.get_or_init(|| cfg!(target_os = "linux") && in_flatpak(Path::new("/.flatpak-info"), std::env::var_os("YTM_UPDATE_FLATPAK").is_some()))
}

/// Every Flatpak sandbox has `/.flatpak-info` (`info`), outside one nothing does.
/// `FLATPAK_ID` isn't asked: it's set in the sandbox too, but can be passed on to
/// programs started outside it. `pretend` is the dev hook.
fn in_flatpak(info: &Path, pretend: bool) -> bool {
    pretend || info.is_file()
}

/// Whether a package manager owns this copy (the .deb, the Arch package or a Flatpak),
/// or it's an AppImage: it only says a new version is out.
pub fn packaged() -> bool {
    flatpak() || deb() || pacman() || rpm() || appimage()
}

/// What to do with the new version, for a copy a package manager owns. A Flatpak
/// comes first: one made from the .deb or the Arch package keeps its marker.
pub fn package_step() -> &'static str {
    if flatpak() {
        "This copy updates through Flatpak: run flatpak update, or check your software store."
    } else if pacman() {
        "Download the new package and install it over this one with sudo pacman -U."
    } else if rpm() {
        tr!("window-package-rpm")
    } else if appimage() {
        tr!("window-package-appimage")
    } else {
        tr!("window-package-download")
    }
}

/// The `.app` bundle a binary is in (`bitchord.app/Contents/MacOS/bitchord`).
fn bundle_of(exe: &Path) -> Option<&Path> {
    exe.ancestors().nth(3).filter(|a| a.extension().is_some_and(|x| x == "app"))
}

/// A version as the .deb's file name has it: a nightly (`2.0.3-nightly.20261203`) as
/// `2.0.3+nightly.20261203`, the name copies before this change look for. Inside,
/// linux/deb.sh gives the package `2.0.3~nightly.20261203`, which dpkg puts before 2.0.3.
fn deb_version(version: &str) -> String {
    version.replacen(NIGHTLY, "+nightly.", 1)
}

/// The Arch package's file, as linux/arch.sh names it: a nightly
/// (`2.0.3-nightly.20261203`) as `2.0.3.nightly.20261203`, the name copies before this
/// change look for. Inside, its pkgver is `2.0.3nightly.20261203`, which pacman puts
/// before 2.0.3.
fn pacman_package(version: &str, arch: &str) -> String {
    format!("bitchord-{}-1-{arch}.pkg.tar.zst", version.replace('-', "."))
}

/// The .rpm's file, as linux/rpm.sh names it: a nightly (`2.0.4-nightly.20261216`) as
/// `2.0.4.nightly.20261216`, as the Arch package's. Inside, its version is
/// `2.0.4~nightly.20261216`, which rpm puts before 2.0.4.
fn rpm_package(version: &str, arch: &str) -> String {
    format!("bitchord-{}-1.{arch}.rpm", version.replace('-', "."))
}

/// The release asset this copy updates from. The release workflow names them all
/// after the app: on Windows a setup exe and a portable zip (x64, plus `-arm64` builds
/// cross-compiled on the x64 runner), on macOS a per-architecture dmg and portable
/// zip, and on Linux an installer tarball (installed by `install.sh`), a `-portable-`
/// one, a .deb, an .rpm and an Arch package; a copy a package manager owns instead points at
/// the new package, which installs over it. A release without this asset yet reads as
/// up to date except for supported AppImages and RPM packages, whose release can be
/// published even when their build failed.
fn asset_name(version: &str) -> String {
    let portable = portable_dir().is_some();
    let arch = std::env::consts::ARCH;
    if cfg!(target_os = "linux") && pacman() {
        return pacman_package(version, arch);
    }
    if cfg!(target_os = "linux") && rpm() {
        return rpm_package(version, arch);
    }
    if cfg!(target_os = "linux") && appimage() {
        return format!("bitchord-{version}-linux-{arch}.AppImage");
    }
    if cfg!(target_os = "linux") && deb() {
        let arch = if arch == "x86_64" { "amd64" } else if arch == "aarch64" { "arm64" } else { arch };
        return format!("bitchord_{}_{arch}.deb", deb_version(version));
    }
    if cfg!(target_os = "linux") {
        let kind = if portable { "portable-" } else { "" };
        return format!("bitchord-{kind}{version}-linux-{arch}.tar.gz");
    }
    // ARM64 Windows builds have their own assets; x64 keeps the original names.
    let (suffix, setup) = if cfg!(target_os = "macos") {
        (format!("-macos-{arch}"), "dmg")
    } else {
        (if cfg!(target_arch = "aarch64") { "-arm64" } else { "" }.to_owned(), "exe")
    };
    if portable { format!("bitchord-portable-{version}{suffix}.zip") } else { format!("bitchord-setup-{version}{suffix}.{setup}") }
}

fn release_page(tag: &str) -> String {
    let mut page = url::Url::parse(RELEASES).expect("valid release base URL");
    page.path_segments_mut().expect("GitHub URL supports path segments").extend(["tag", tag]);
    page.into()
}

enum ReleaseAsset<'a> {
    Notice(State),
    Download { asset: &'a serde_json::Value, url: &'a str },
}

fn release_asset<'a>(release: &'a serde_json::Value, tag: &str, version: &str, want: &str, supported_image: bool, notify_only: bool) -> anyhow::Result<ReleaseAsset<'a>> {
    let Some(asset) = release["assets"].as_array().and_then(|a| a.iter().find(|x| x["name"] == want)) else {
        log::info!("update: release {tag} has no {want} yet");
        let missing = if supported_image {
            Some(MissingAsset::AppImage)
        } else if notify_only && want.ends_with(".rpm") {
            Some(MissingAsset::Rpm)
        } else {
            None
        };
        let state = match missing {
            Some(missing) => State::Available { version: version.to_owned(), url: release_page(tag), missing: Some(missing) },
            None => State::UpToDate,
        };
        return Ok(ReleaseAsset::Notice(state));
    };
    let url = asset["browser_download_url"].as_str().ok_or_else(|| anyhow::anyhow!("asset has no URL"))?;
    if supported_image || notify_only {
        log::info!("update: {version} is out");
        return Ok(ReleaseAsset::Notice(State::Available { version: version.to_owned(), url: url.to_owned(), missing: None }));
    }
    Ok(ReleaseAsset::Download { asset, url })
}

/// The portable build's folder: the download ships a `portable.txt` beside the exe
/// (on macOS inside the app bundle, where code signing allows it), which keeps
/// settings in `data` next to it (next to the bundle) and has updates replace it in place.
pub fn portable_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if let Some(app) = bundle_of(&exe) {
        // Opened without being moved out of quarantine, macOS runs the app from a
        // random read-only copy; there's no folder beside it to keep data in.
        if app.to_string_lossy().contains("/AppTranslocation/") {
            return None;
        }
        if !app.join("Contents/Resources/portable.txt").exists() {
            return None;
        }
        return app.parent().map(Path::to_path_buf);
    }
    let dir = exe.parent()?.to_path_buf();
    dir.join("portable.txt").exists().then_some(dir)
}

/// Remove the exe a portable update replaced (it was still running then).
pub fn clean_portable() {
    if portable_dir().is_some()
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = std::fs::remove_file(exe.with_extension("exe.old"));
    }
}

/// `a` is newer than `b` (dotted numeric versions, a leading "v" ignored). A nightly
/// (`2.0.3-nightly.20261203`) is named after the version it leads up to, so it's older
/// than that release and newer than any lower version; nightlies of a version go by
/// build. Nightlies before this were named after the release before them
/// (`2.0.2-nightly.20261202`, built after 2.0.2), so they count as before it now:
/// only copies from before this run them, and they go on to the newer names
/// (`2.0.3-nightly.*` is newer than them by the old order too).
pub fn newer(a: &str, b: &str) -> bool {
    let nums = |s: &str| s.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let parse = |v: &str| {
        let v = v.trim_start_matches('v');
        match v.split_once(NIGHTLY) {
            Some((base, build)) => (nums(base), Some(nums(build))),
            None => (nums(v), None),
        }
    };
    let cmp = |a: &[u64], b: &[u64]| {
        (0..a.len().max(b.len())).map(|i| a.get(i).copied().unwrap_or(0).cmp(&b.get(i).copied().unwrap_or(0))).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
    };
    let (a, b) = (parse(a), parse(b));
    match cmp(&a.0, &b.0) {
        Ordering::Equal => match (a.1, b.1) {
            (Some(x), Some(y)) => cmp(&x, &y).is_gt(),
            (None, Some(_)) => true,
            _ => false,
        },
        o => o.is_gt(),
    }
}

impl Updater {
    pub fn new(data_dir: &Path, nightly: bool, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self { state: Arc::new(Mutex::new(State::Idle)), dir: data_dir.join("updates"), wake: Arc::new(wake), notes: Default::default(), nightly: Arc::new(std::sync::atomic::AtomicBool::new(nightly)) }
    }

    /// Switch channel. What was found or downloaded for the other one is dropped; a
    /// check under way starts over on the new channel when it ends.
    pub fn set_nightly(&self, nightly: bool) {
        if self.nightly.swap(nightly, std::sync::atomic::Ordering::Relaxed) == nightly {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if !matches!(*state, State::Checking | State::Downloading { .. }) {
            *state = State::Idle;
        }
        drop(state);
        (self.wake)();
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    fn set(&self, s: State) {
        *self.state.lock().unwrap() = s;
        (self.wake)();
    }

    /// Release notes (Markdown) for `version`, fetched in the background the first time
    /// they're asked for; `None` until they arrive, or if the release has none.
    pub fn notes(&self, version: &str) -> Option<String> {
        let version = version.trim_start_matches('v').to_owned();
        {
            let mut notes = self.notes.lock().unwrap();
            if let Some(n) = notes.get(&version) {
                return n.clone();
            }
            notes.insert(version.clone(), None);
        }
        let this = self.clone();
        std::thread::spawn(move || {
            let fetch = async {
                let http = client()?;
                let release: serde_json::Value = http.get(format!("{BY_TAG}{version}")).send().await?.error_for_status()?.json().await?;
                anyhow::Ok(release["body"].as_str().map(str::to_owned))
            };
            let body = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt.block_on(fetch).unwrap_or_else(|e| {
                    log::warn!("update: notes for {version}: {e:#}");
                    None
                }),
                Err(_) => None,
            };
            if body.is_some() {
                this.notes.lock().unwrap().insert(version.clone(), body);
                (this.wake)();
            }
        });
        None
    }

    /// Check for a newer release and download it, in the background.
    pub fn check(&self) {
        if matches!(self.state(), State::Checking | State::Downloading { .. } | State::Ready { .. }) {
            return;
        }
        self.set(State::Checking);
        let this = self.clone();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => return this.set(State::Failed(e.to_string())),
            };
            loop {
                let nightly = this.nightly.load(std::sync::atomic::Ordering::Relaxed);
                let result = rt.block_on(this.run(nightly));
                // The channel changed while this ran: check again on the new one.
                if this.nightly.load(std::sync::atomic::Ordering::Relaxed) != nightly {
                    continue;
                }
                match result {
                    Ok(s) => this.set(s),
                    Err(e) => {
                        log::warn!("update check failed: {e:#}");
                        this.set(State::Failed(format!("{e:#}")));
                    }
                }
                break;
            }
        });
    }

    /// The release to update to from what the feed returned: a single release, or the
    /// list of them, from which the newest stable one, or on the nightly channel the newest
    /// stable or nightly one. Other prereleases (test builds) are never picked.
    fn pick_release(feed: serde_json::Value, nightly: bool) -> Option<serde_json::Value> {
        let serde_json::Value::Array(list) = feed else { return Some(feed) };
        let tag = |r: &serde_json::Value| r["tag_name"].as_str().unwrap_or_default().to_owned();
        list.into_iter()
            .filter(|r| !r["draft"].as_bool().unwrap_or(false))
            .filter(|r| if r["prerelease"].as_bool().unwrap_or(false) { nightly && is_nightly(&tag(r)) } else { true })
            .reduce(|best, r| if newer(&tag(&r), &tag(&best)) { r } else { best })
    }

    /// Whether `tag` is the one to install over `current`: newer, or on the stable channel,
    /// the stable release in place of a nightly build.
    fn wanted(tag: &str, current: &str, nightly: bool) -> bool {
        newer(tag, current) || (!nightly && is_nightly(current) && !is_nightly(tag) && !tag.is_empty() && tag.trim_start_matches('v') != current)
    }

    async fn run(&self, nightly: bool) -> anyhow::Result<State> {
        #[cfg(target_os = "linux")]
        appimage::clean_abandoned_parts(&self.dir);
        let http = client()?;
        // Nightlies are prereleases, which the latest release never is: they're in the list.
        let feed = std::env::var("YTM_UPDATE_FEED").unwrap_or_else(|_| if nightly { format!("{ALL_RELEASES}?per_page=30") } else { LATEST.to_owned() });
        let feed: serde_json::Value = http.get(feed).send().await?.error_for_status()?.json().await?;
        let release = Self::pick_release(feed, nightly).ok_or_else(|| anyhow::anyhow!("no releases found"))?;
        let tag = release["tag_name"].as_str().unwrap_or_default();
        if let Some(body) = release["body"].as_str() {
            self.notes.lock().unwrap().insert(tag.trim_start_matches('v').to_owned(), Some(body.to_owned()));
        }
        let current = current_version();
        if !Self::wanted(tag, &current, nightly) {
            log::info!("update: {current} is current (latest {tag}, {} channel)", if nightly { "nightly" } else { "stable" });
            return Ok(State::UpToDate);
        }
        let version = tag.trim_start_matches('v').to_owned();
        // A Flatpak downloads nothing, so it doesn't wait for an asset (and there's none
        // for every architecture it may run on): the link is to the release's page.
        if flatpak() {
            log::info!("update: {version} is out");
            return Ok(State::Available { url: release_page(tag), version, missing: None });
        }
        let portable = portable_dir().is_some();
        let want = asset_name(&version);
        let is_image = appimage() && !pacman();
        // The .rpm never replaces itself either: only the package notice, like the .deb.
        let notify_only = deb() || pacman() || rpm() || is_image;
        let supported_image = is_image && cfg!(target_arch = "x86_64");
        let (asset, url) = match release_asset(&release, tag, &version, &want, supported_image, notify_only)? {
            ReleaseAsset::Notice(state) => return Ok(state),
            ReleaseAsset::Download { asset, url } => (asset, url),
        };
        let sum = asset_sha256(asset)
            .ok_or_else(|| anyhow::anyhow!("release {tag} gives no supported SHA-256 for {want}"))?;
        let size = asset["size"].as_u64().unwrap_or(0);
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(&want);
        let cached_size = std::fs::metadata(&path).ok().map(|m| m.len());
        if cached_size != Some(size) || size == 0 {
            log::info!("update: downloading {version} ({size} bytes)");
            self.set(State::Downloading { version: version.clone(), percent: 0 });
            let mut resp = http.get(url).send().await?.error_for_status()?;
            // Stream to a file beside, then rename, so a half-written file is never taken as ready.
            let part = path.with_extension("part");
            let file = std::fs::File::create(&part)?;
            let mut file = std::io::BufWriter::new(file);
            let (mut got, mut shown) = (0u64, 0u8);
            while let Some(chunk) = resp.chunk().await? {
                std::io::Write::write_all(&mut file, &chunk)?;
                got += chunk.len() as u64;
                let percent = (got * 100).checked_div(size).map_or(0, |p| p.min(100) as u8);
                if percent != shown {
                    shown = percent;
                    self.set(State::Downloading { version: version.clone(), percent });
                }
            }
            std::io::Write::flush(&mut file)?;
            drop(file);
            if size > 0 && got != size {
                let _ = std::fs::remove_file(&part);
                anyhow::bail!("download incomplete ({got} of {size} bytes)");
            }
            std::fs::rename(&part, &path)?;
        }
        // Against the hash GitHub's API gives for the asset, a download kept from an
        // earlier check too: the right size doesn't say the file is the release's.
        let got = file_sha256(&path)?;
        if got != sum {
            let _ = std::fs::remove_file(&path);
            anyhow::bail!("{want}'s SHA-256 is {got}, not {sum}");
        }
        // Old downloads are no longer needed.
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p != path && !e.file_name().to_string_lossy().starts_with(".appimage-part-") {
                    let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
                }
            }
        }
        let unpacked = self.dir.join(format!("bitchord-{version}"));
        let ready = if cfg!(target_os = "macos") {
            // The macOS release ships a dmg (installed copies and portable ones alike).
            open_dmg(&path, &unpacked)?
        } else if portable || cfg!(unix) {
            unzip_exe(&path, &unpacked)?
        } else {
            path
        };
        log::info!("update: {version} ready at {}", ready.display());
        Ok(State::Ready { version, installer: ready })
    }

    /// Run the downloaded installer silently once this process has exited, then
    /// (if `relaunch`) start the updated app.
    pub fn install(&self, relaunch: bool) {
        let State::Ready { installer, .. } = self.state() else { return };
        let exe = std::env::current_exe().unwrap_or_default();
        #[cfg(target_os = "macos")]
        if let (Some(new), Some(app)) = (bundle_of(&installer), bundle_of(&exe)) {
            return replace_bundle(new, app, relaunch);
        }
        #[cfg(unix)]
        replace_binary(&installer, &exe, relaunch);
        #[cfg(windows)]
        self.run_installer(&installer, &exe, relaunch);
    }

    #[cfg(windows)]
    fn run_installer(&self, installer: &Path, exe: &Path, relaunch: bool) {
        if portable_dir().is_some() {
            return swap_exe(installer, exe, relaunch);
        }
        // Update the copy that's running: an all-users install lives under Program Files
        // (and the installer will ask for admin rights); otherwise it's per-user.
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
        let scope = if program_files.is_some_and(|p| exe.starts_with(p)) { "/ALLUSERS" } else { "/CURRENTUSER" };
        // Give this process time to save and fully exit before the installer replaces
        // it: under /VERYSILENT the installer's Restart Manager closes whatever is
        // still holding files, and one caught mid-save leaves app.ron half-written
        // (which reads at the next launch as settings wiped). Five beats of slack.
        let script = |setup: &str, app: &str| {
            let mut script = format!(
                "ping -n 6 127.0.0.1 >NUL & \"{setup}\" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART {scope}"
            );
            if relaunch {
                script += &format!(" && start \"\" \"{app}\" {}", crate::deeplink::RELAUNCH_FLAG);
            }
            script
        };
        if std::env::var_os("YTM_UPDATE_DRYRUN").is_some() {
            log::info!("update (dry run): cmd /C {}", script(&installer.to_string_lossy(), &exe.to_string_lossy()));
            return;
        }
        // A running setup executable cannot be deleted by the profile reset.
        if let Err(e) = launch_staged_installer(installer, exe, script("%BITCHORD_UPDATE_SETUP%", "%BITCHORD_UPDATE_APP%")) {
            log::warn!("update: couldn't start the installer: {e:#}");
        }
    }
}

#[cfg(windows)]
fn launch_staged_installer(installer: &Path, exe: &Path, mut script: String) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;

    let temp = std::path::absolute(std::env::temp_dir())?;
    match crate::vault::install_profile_dir()?.canonicalize() {
        Ok(profile) => {
            let temp_path = temp.canonicalize()?;
            anyhow::ensure!(!temp_path.ancestors().any(|dir| dir.to_string_lossy().eq_ignore_ascii_case(&profile.to_string_lossy())),
                "temporary directory is inside the profile being reset");
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let stage = tempfile::Builder::new().prefix("bitchord-update-").tempdir_in(&temp)?;
    let setup = stage.path().join("setup.exe");
    std::fs::copy(installer, &setup)?;
    // The detached command owns the copy once it starts; remove it on either setup exit path.
    script += r#" & del "%BITCHORD_UPDATE_SETUP%" & rd "%BITCHORD_UPDATE_STAGE%""#;
    log::info!("update: installing {}", setup.display());
    detached_cmd().arg("/D").arg("/V:OFF").arg("/C").raw_arg(script)
        .current_dir(temp).env("BITCHORD_UPDATE_SETUP", setup).env("BITCHORD_UPDATE_APP", exe)
        .env("BITCHORD_UPDATE_STAGE", stage.path()).spawn()?;
    let _ = stage.keep();
    Ok(())
}

/// The portable update: Windows lets a running exe be renamed, so move this one aside
/// and put the new one in its place (the next launch deletes the old one).
#[cfg(windows)]
fn swap_exe(new: &Path, exe: &Path, relaunch: bool) {
    let old = exe.with_extension("exe.old");
    if std::env::var_os("YTM_UPDATE_DRYRUN").is_some() {
        log::info!("update (dry run): {} aside to {}, {} in its place", exe.display(), old.display(), new.display());
        return;
    }
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        return log::warn!("update: couldn't move {} aside: {e}", exe.display());
    }
    if let Err(e) = std::fs::copy(new, exe) {
        log::warn!("update: couldn't copy the new version: {e}");
        let _ = std::fs::rename(&old, exe);
        return;
    }
    log::info!("update: replaced {}", exe.display());
    if relaunch {
        // Once this process has saved and exited.
        run_detached(&format!("ping -n 3 127.0.0.1 >NUL & start \"\" \"{}\" {}", exe.display(), crate::deeplink::RELAUNCH_FLAG));
    }
}

/// Linux: rename the new binary over this one. The running process keeps its copy
/// open until it exits; the next launch runs the new one.
#[cfg(unix)]
fn replace_binary(new: &Path, exe: &Path, relaunch: bool) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = exe.with_file_name(".bitchord.new");
    if std::env::var_os("YTM_UPDATE_DRYRUN").is_some() {
        log::info!("update (dry run): {} over {}", new.display(), exe.display());
        return;
    }
    let done = std::fs::copy(new, &tmp)
        .and_then(|_| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)))
        .and_then(|_| std::fs::rename(&tmp, exe));
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp);
        return log::warn!("update: couldn't replace {}: {e}", exe.display());
    }
    log::info!("update: replaced {}", exe.display());
    if relaunch {
        // Once this process has saved and exited.
        let quoted = exe.display().to_string().replace('\'', r"'\''");
        run_detached(&format!("sleep 2; exec '{quoted}'"));
    }
}

/// macOS: put the new app bundle where this one is, so its Info.plist and icon update
/// too. A running app's bundle can be moved; this process keeps running from the old
/// one until it exits.
#[cfg(target_os = "macos")]
fn replace_bundle(new: &Path, app: &Path, relaunch: bool) {
    let parent = app.parent().unwrap_or(Path::new("/"));
    let (tmp, old) = (parent.join(".bitchord.app.new"), parent.join(".bitchord.app.old"));
    if std::env::var_os("YTM_UPDATE_DRYRUN").is_some() {
        log::info!("update (dry run): {} in place of {}", new.display(), app.display());
        return;
    }
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::remove_dir_all(&old);
    // ditto copies a bundle whole: symlinks, permissions, signature.
    let copied = std::process::Command::new("ditto").arg(new).arg(&tmp).status().is_ok_and(|s| s.success());
    if !copied {
        let _ = std::fs::remove_dir_all(&tmp);
        return log::warn!("update: couldn't copy {} beside {}", new.display(), app.display());
    }
    if let Err(e) = std::fs::rename(app, &old) {
        let _ = std::fs::remove_dir_all(&tmp);
        return log::warn!("update: couldn't move {} aside: {e}", app.display());
    }
    if let Err(e) = std::fs::rename(&tmp, app) {
        let _ = std::fs::rename(&old, app);
        let _ = std::fs::remove_dir_all(&tmp);
        return log::warn!("update: couldn't put the new version in place: {e}");
    }
    let _ = std::fs::remove_dir_all(&old);
    log::info!("update: replaced {}", app.display());
    if relaunch {
        // Once this process has saved and exited.
        let quoted = app.display().to_string().replace('\'', r"'\''");
        run_detached(&format!("sleep 2; open '{quoted}'"));
    }
}

/// macOS: the app from a downloaded installer disk image, copied out into `dir`.
fn open_dmg(dmg: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let _ = std::fs::remove_dir_all(dir);
    let mnt = dir.join("mnt");
    std::fs::create_dir_all(&mnt)?;
    let attached = std::process::Command::new("hdiutil").args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-quiet", "-mountpoint"]).arg(&mnt).arg(dmg).status()?;
    anyhow::ensure!(attached.success(), "couldn't open {}", dmg.display());
    let copied = std::process::Command::new("ditto").arg(mnt.join("bitchord.app")).arg(dir.join("bitchord.app")).status();
    let _ = std::process::Command::new("hdiutil").args(["detach", "-quiet"]).arg(&mnt).status();
    let exe = dir.join("bitchord.app/Contents/MacOS/bitchord");
    anyhow::ensure!(copied.is_ok_and(|s| s.success()) && exe.exists(), "couldn't copy the app out of {}", dmg.display());
    Ok(exe)
}

/// The new binary from a downloaded update (the portable zip, or on Linux the tarball),
/// unpacked into `dir` with tar (on Windows, its own). Both downloads keep everything
/// one folder down (`BitChord\` in the zip, `bitchord-<version>-linux-x86_64/` in the
/// tarball), so the binary is looked for at the top level and one level in.
fn unzip_exe(zip: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    #[cfg(windows)]
    let mut cmd = {
        let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        std::process::Command::new(system.join(r"System32\tar.exe"))
    };
    #[cfg(not(windows))]
    let mut cmd = std::process::Command::new("tar");
    cmd.arg("-xf").arg(zip).arg("-C").arg(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let status = cmd.status()?;
    // The binary at the top level of the unpacked download, or inside its single folder.
    #[cfg(windows)]
    let exe = std::fs::read_dir(dir)?
        .flatten()
        .map(|e| if e.path().is_dir() { e.path().join("bitchord.exe") } else { e.path() })
        .find(|p| p.is_file() && p.file_name().is_some_and(|n| n == "bitchord.exe"))
        .unwrap_or_else(|| dir.join("bitchord.exe"));
    // On macOS the tarball would carry the app bundle; the release's downloads are
    // tarballs on Linux and zips on Windows, so this branch sees `bitchord` binaries.
    #[cfg(not(windows))]
    let exe = std::fs::read_dir(dir)?
        .flatten()
        .flat_map(|e| [e.path().join("bitchord"), e.path().join("bitchord.app/Contents/MacOS/bitchord")])
        .find(|p| p.is_file())
        .unwrap_or_else(|| dir.join("bitchord"));
    anyhow::ensure!(status.success() && exe.exists(), "couldn't unpack {}", zip.display());
    Ok(exe)
}

/// Run a cmd script detached and windowless, so it outlives this process.
#[cfg(windows)]
fn detached_cmd() -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let mut cmd = std::process::Command::new("cmd");
    cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    cmd
}

/// Relaunch the actual target after eframe has released its storage and event loop.
pub fn relaunch(args: &[std::ffi::OsString]) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    let exe = appimage::retry_target(&exe, appimage(), std::env::var_os("APPIMAGE").map(PathBuf::from), std::env::var_os("APPDIR").map(PathBuf::from))?;
    launch(&exe, args)?;
    Ok(())
}

fn launch(exe: &Path, args: &[std::ffi::OsString]) -> std::io::Result<()> {
    let mut command = std::process::Command::new(exe);
    command.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // exec closes the single-instance listener and lock before the new main runs.
        Err(command.exec())
    }
    #[cfg(windows)]
    {
        command.arg(format!("--wait-for-restart-parent={}", std::process::id())).spawn()?;
        Ok(())
    }
}

#[cfg(windows)]
pub fn wait_for_restart_parent() {
    use windows::Win32::{Foundation::CloseHandle, System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, INFINITE}};
    let pid = std::env::args_os().skip(1).rev().find_map(|arg| arg.to_str()?.strip_prefix("--wait-for-restart-parent=")?.parse::<u32>().ok());
    if let Some(pid) = pid.filter(|&pid| pid != std::process::id()) {
        // A parent that has already exited has also released its named pipe.
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                WaitForSingleObject(handle, INFINITE);
                let _ = CloseHandle(handle);
            }
        }
    }
}

fn run_detached(script: &str) -> bool {
    #[cfg(windows)]
    let child = {
        use std::os::windows::process::CommandExt;
        detached_cmd().arg("/C").raw_arg(script).spawn()
    };
    #[cfg(unix)]
    let child = {
        use std::os::unix::process::CommandExt;
        // Its own process group, so it isn't taken down with this one.
        std::process::Command::new("sh").arg("-c").arg(script).process_group(0).spawn()
    };
    match child {
        Ok(_) => true,
        Err(e) => {
            log::warn!("update: couldn't run the update: {e}");
            false
        }
    }
}

/// A release asset's SHA-256 as GitHub's API gives it (`"digest": "sha256:<hex>"`), in
/// lowercase hex.
pub(crate) fn asset_sha256(asset: &serde_json::Value) -> Option<String> {
    asset["digest"].as_str()?.strip_prefix("sha256:").map(str::to_ascii_lowercase)
}

fn file_sha256(path: &Path) -> std::io::Result<String> {
    reader_sha256(&mut std::fs::File::open(path)?)
}

fn reader_sha256(input: &mut impl std::io::Read) -> std::io::Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(input, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn client() -> anyhow::Result<reqwest::Client> {
    Ok(crate::proxy::apply(reqwest::Client::builder()).user_agent(concat!("bitchord/", env!("CARGO_PKG_VERSION"))).connect_timeout(std::time::Duration::from_secs(10)).read_timeout(std::time::Duration::from_secs(30)).build()?)
}

#[cfg(test)]
mod tests {
    use super::{asset_sha256, deb_version, file_sha256, in_flatpak, launch_nightly, newer, pacman_package, rpm_package};

    #[test]
    fn appimage_release_without_asset_notifies_both_modes_and_recovers() {
        use super::{MissingAsset, RELEASES, ReleaseAsset, State, release_asset};
        use serde_json::json;

        let tag = "v3.0.0";
        let version = "3.0.0";
        let asset = "bitchord-3.0.0-linux-x86_64.AppImage";
        let missing = json!({"assets": [{"name": "other-package"}]});
        let url = format!("{RELEASES}/download/{tag}/{asset}");
        let uploaded = json!({"assets": [{"name": asset, "browser_download_url": url}]});
        for notify_only in [false, true] {
            let ReleaseAsset::Notice(state) =
                release_asset(&missing, tag, version, asset, true, notify_only).unwrap()
            else { panic!("expected a notice") };
            assert_eq!(state, State::Available {
                version: version.into(), url: format!("{RELEASES}/tag/{tag}"), missing: Some(MissingAsset::AppImage),
            });
            match release_asset(&uploaded, tag, version, asset, true, notify_only).unwrap() {
                ReleaseAsset::Notice(State::Available { url: link, missing: None, .. }) => assert_eq!(link, url),
                _ => panic!("expected the newly uploaded asset"),
            }
        }
    }

    #[test]
    fn rpm_release_without_asset_notifies_with_the_release_page_and_recovers() {
        use super::{MissingAsset, RELEASES, ReleaseAsset, State, release_asset};
        use serde_json::json;

        let tag = "v3.0.0";
        let version = "3.0.0";
        let asset = "bitchord-3.0.0-1.x86_64.rpm";
        let missing = json!({"assets": [{"name": "other-package"}]});
        let url = format!("{RELEASES}/download/{tag}/{asset}");
        let uploaded = json!({"assets": [{"name": asset, "browser_download_url": url}]});
        let ReleaseAsset::Notice(state) = release_asset(&missing, tag, version, asset, false, true).unwrap() else {
            panic!("expected a notice");
        };
        assert_eq!(state, State::Available {
            version: version.into(), url: format!("{RELEASES}/tag/{tag}"), missing: Some(MissingAsset::Rpm),
        });
        match release_asset(&uploaded, tag, version, asset, false, true).unwrap() {
            ReleaseAsset::Notice(State::Available { url: link, missing: None, .. }) => assert_eq!(link, url),
            _ => panic!("expected the uploaded RPM"),
        }
    }

    #[test]
    fn absent_assets_keep_the_existing_behavior_for_other_packages_and_architectures() {
        use super::{ReleaseAsset, State, release_asset};
        let release = serde_json::json!({"assets": []});
        for asset in ["bitchord-setup-3.0.0.exe", "bitchord_3.0.0_amd64.deb", "bitchord-3.0.0-linux-aarch64.AppImage"] {
            for notify_only in [false, true] {
                assert!(matches!(
                    release_asset(&release, "v3.0.0", "3.0.0", asset, false, notify_only).unwrap(),
                    ReleaseAsset::Notice(State::UpToDate)
                ));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn retry_launcher_forwards_arguments_and_reports_spawn_failure() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::path::Path;

        let original = [OsString::from("--show"), OsString::from("bitchord://jam/a'b $c"), OsString::from_vec(vec![0xff])];
        let args = crate::renderer::retry_args(original.into_iter(), crate::renderer::Renderer::OpenGl);
        const CHILD: &str = "BITCHORD_TEST_EXEC_ARGS";
        if std::env::var_os(CHILD).is_some() {
            let mut printf_args = vec![OsString::from("%s\\0")];
            printf_args.extend(args);
            panic!("exec failed: {:?}", super::launch(Path::new("/usr/bin/printf"), &printf_args));
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "update::tests::retry_launcher_forwards_arguments_and_reports_spawn_failure", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(output.status.success());
        let mut expected = b"--show\0bitchord://jam/a'b $c\0\xff\0".to_vec();
        expected.extend_from_slice(crate::renderer::RETRY_OPENGL.as_bytes());
        expected.push(0);
        assert!(output.stdout.ends_with(&expected));

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-target");
        assert_eq!(super::launch(&missing, &args).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn a_download_is_checked_against_the_assets_hash() {
        use serde_json::json;
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(asset_sha256(&json!({ "digest": format!("sha256:{}", abc.to_uppercase()) })).as_deref(), Some(abc));
        // Releases from before GitHub hashed assets, and another kind of hash.
        assert_eq!(asset_sha256(&json!({ "digest": null })), None);
        assert_eq!(asset_sha256(&json!({ "digest": "sha512:00" })), None);
        let file = std::env::temp_dir().join(format!("bitchord-update-sum-{}", std::process::id()));
        std::fs::write(&file, "abc").unwrap();
        assert_eq!(file_sha256(&file).unwrap(), abc);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn a_flatpak_is_known_by_its_info_file() {
        let dir = std::env::temp_dir().join(format!("bitchord-flatpak-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let info = dir.join(".flatpak-info");
        assert!(!in_flatpak(&info, false));
        assert!(in_flatpak(&info, true));
        std::fs::write(&info, "[Application]\n").unwrap();
        assert!(in_flatpak(&info, false));
        // A folder by that name isn't the file.
        std::fs::remove_file(&info).unwrap();
        std::fs::create_dir(&info).unwrap();
        assert!(!in_flatpak(&info, false));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn version_order() {
        assert!(newer("v0.2.8", "0.2.7"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("1.0", "0.99.99"));
        assert!(!newer("v0.2.7", "0.2.7"));
        assert!(!newer("v0.2.6", "0.2.7"));
        assert!(!newer("", "0.2.7"));
    }

    #[test]
    fn nightly_order() {
        // Before the version it leads up to, after the one before.
        assert!(newer("v2.0.3-nightly.20261203", "v2.0.2"));
        assert!(!newer("v2.0.2", "v2.0.3-nightly.20261203"));
        assert!(newer("v2.0.3", "v2.0.3-nightly.20261203"));
        assert!(!newer("v2.0.3-nightly.20261203", "v2.0.3"));
        // By build, then a second build the same day.
        assert!(newer("v2.0.3-nightly.20261204", "v2.0.3-nightly.20261203"));
        assert!(newer("v2.0.3-nightly.20261203.2", "v2.0.3-nightly.20261203"));
        assert!(newer("v2.0.3-nightly.20261204", "v2.0.3-nightly.20261203.2"));
        // The old naming (after 2.0.2) counts as before 2.0.2 now, and before any newly named one.
        assert!(newer("v2.0.3-nightly.20261203", "v2.0.2-nightly.20261203"));
        assert!(newer("v2.0.2", "v2.0.2-nightly.20261203"));
        // A higher version's nightly is newer, whatever the dates.
        assert!(newer("v2.1.0-nightly.20261201", "v2.0.3-nightly.20261230"));
        assert!(newer("v2.1.0-nightly.20261201", "v2.0.3"));
    }

    #[test]
    fn launch_channel_after_manual_nightly_install() {
        // Fresh installs follow the build's own channel.
        assert!(!launch_nightly(None, None, "0.4.1", false));
        assert!(launch_nightly(None, None, "0.4.2-nightly.20261209", false));

        // Replacing a stable package with a nightly: the old copy saved "stable", so stay on nightly.
        assert!(launch_nightly(Some("stable"), Some("0.4.1"), "0.4.2-nightly.20261209", false));

        // Explicitly switching from nightly back to stable in Settings stays stable across relaunch.
        assert!(!launch_nightly(Some("stable"), Some("0.4.2-nightly.20261209"), "0.4.2-nightly.20261209", false));

        // Explicitly switching from stable to nightly in Settings stays nightly across relaunch.
        assert!(launch_nightly(Some("nightly"), Some("0.4.1"), "0.4.1", false));

        // A nightly user updated to a stable release stays on nightly for the next nightly.
        assert!(launch_nightly(Some("nightly"), Some("0.4.1-nightly.20261128"), "0.4.1", false));

        // Flatpak always follows the installed build.
        assert!(!launch_nightly(Some("nightly"), Some("0.4.1"), "0.4.1", true));
        assert!(launch_nightly(Some("stable"), Some("0.4.2-nightly.20261209"), "0.4.2-nightly.20261209", true));
    }

    #[test]
    fn package_names() {
        assert_eq!(deb_version("2.0.2"), "2.0.2");
        assert_eq!(deb_version("2.0.3-nightly.20261203"), "2.0.3+nightly.20261203");
        assert_eq!(pacman_package("2.0.2", "x86_64"), "bitchord-2.0.2-1-x86_64.pkg.tar.zst");
        assert_eq!(pacman_package("2.0.3-nightly.20261203", "x86_64"), "bitchord-2.0.3.nightly.20261203-1-x86_64.pkg.tar.zst");
        assert_eq!(pacman_package("2.0.3-nightly.20261203.2", "x86_64"), "bitchord-2.0.3.nightly.20261203.2-1-x86_64.pkg.tar.zst");
        assert_eq!(rpm_package("2.0.4", "x86_64"), "bitchord-2.0.4-1.x86_64.rpm");
        assert_eq!(rpm_package("2.0.4-nightly.20261216", "x86_64"), "bitchord-2.0.4.nightly.20261216-1.x86_64.rpm");
        assert_eq!(rpm_package("2.0.4-nightly.20261216.2", "x86_64"), "bitchord-2.0.4.nightly.20261216.2-1.x86_64.rpm");
    }

    #[test]
    fn channels() {
        use super::{Updater, is_nightly};
        use serde_json::json;
        let r = |tag: &str, pre: bool| json!({ "tag_name": tag, "prerelease": pre, "draft": false });
        let list = json!([r("test-wayland-tray-1", true), r("v2.0.3-nightly.20261203", true), r("v2.0.2", false), r("v2.0.1", false)]);
        let tag = |nightly| Updater::pick_release(list.clone(), nightly).unwrap()["tag_name"].as_str().unwrap().to_owned();
        assert_eq!(tag(false), "v2.0.2");
        assert_eq!(tag(true), "v2.0.3-nightly.20261203");
        // A stable release after the nightly wins on the nightly channel too.
        let list = json!([r("v2.0.3", false), r("v2.0.3-nightly.20261203", true)]);
        assert_eq!(Updater::pick_release(list, true).unwrap()["tag_name"], "v2.0.3");
        // Back on stable from a nightly: the stable release, though older.
        assert!(Updater::wanted("v2.0.2", "2.0.3-nightly.20261203", false));
        assert!(!Updater::wanted("v2.0.2", "2.0.3-nightly.20261203", true));
        assert!(!Updater::wanted("v2.0.2", "2.0.2", false));
        assert!(Updater::wanted("v2.0.3-nightly.20261204", "2.0.3-nightly.20261203", true));
        assert!(is_nightly("2.0.3-nightly.20261203"));
        assert!(!is_nightly("2.0.2"));
    }
}
