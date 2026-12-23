//! The app icon for the window, the tray and the Start menu, desktop and pinned
//! taskbar shortcuts that launch this exe. The exe's own embedded icon (Explorer's
//! file view) stays the classic one. On Linux, the app's menu entry (its .desktop
//! file), where the desktop takes the icon from.
//!
//! The choice lives in `<data dir>/app_icon` as plain text, so `main` can read it
//! before the window opens.

use std::path::{Path, PathBuf};

pub struct Variant {
    pub id: &'static str,
    /// An ICO with entries from 16 to 256 px. Those up to 48 px are plain bitmaps with a mask
    /// and the larger ones PNGs: on some PCs the taskbar showed the small sizes with black
    /// patches, and a plain bitmap is the form every reader of icons handles.
    ico: &'static [u8],
}

macro_rules! variant {
    ($id:literal) => {
        Variant { id: $id, ico: include_bytes!(concat!("../assets/icon/variants/", $id, ".ico")) }
    };
}

pub const CLASSIC: &str = "classic";
pub const PNG: &[u8] = include_bytes!("../assets/icon/icon.png");

pub static ALL: &[Variant] = &[
    Variant { id: CLASSIC, ico: include_bytes!("../assets/icon/icon.ico") },
    variant!("official"),
    variant!("smilering"),
    variant!("gear"),
    variant!("wave"),
    variant!("vinyl"),
    variant!("lyrics"),
    variant!("duet"),
    variant!("kawarp"),
    variant!("fluent"),
];

pub fn get(id: &str) -> &'static Variant {
    ALL.iter().find(|v| v.id == id).unwrap_or(&ALL[0])
}

impl Variant {
    /// The smallest entry at least `size` px wide (else the largest), as it is in the ICO:
    /// a bitmap up to 48 px, a PNG above.
    pub fn entry(&self, size: u32) -> &'static [u8] {
        self.pick(size).1
    }

    fn pick(&self, size: u32) -> (u32, &'static [u8]) {
        let entries = ico_entries(self.ico);
        entries
            .iter()
            .filter(|(w, _)| *w >= size)
            .min_by_key(|(w, _)| *w)
            .or_else(|| entries.iter().max_by_key(|(w, _)| *w))
            .map_or((0, &[][..]), |e| *e)
    }

    /// The 256 px entry, which is a PNG.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn png(&self) -> &'static [u8] {
        self.entry(256)
    }

    /// The pixels of [`Variant::entry`], at the entry's own size.
    pub fn pixels(&self, size: u32) -> Option<image::RgbaImage> {
        let entry = self.entry(size);
        if entry.starts_with(PNG_MAGIC) {
            return Some(image::load_from_memory(entry).ok()?.into_rgba8());
        }
        // A bitmap: a 40-byte header, then rows of BGRA from the bottom up (the mask after
        // them only repeats where alpha is 0).
        let w = u32::from_le_bytes(entry.get(4..8)?.try_into().ok()?);
        let rows = entry.get(40..40 + (w * w * 4) as usize)?;
        Some(image::RgbaImage::from_fn(w, w, |x, y| {
            let i = (((w - 1 - y) * w + x) * 4) as usize;
            image::Rgba([rows[i + 2], rows[i + 1], rows[i], rows[i + 3]])
        }))
    }

    /// Pixels at `size` px, for the window and tray icons.
    pub fn rgba(&self, size: u32) -> Option<image::RgbaImage> {
        let img = self.pixels(size)?;
        Some(if img.width() == size { img } else { image::imageops::resize(&img, size, size, image::imageops::FilterType::Lanczos3) })
    }

    pub fn icon_data(&self) -> Option<egui::IconData> {
        let img = self.rgba(256)?;
        Some(egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() })
    }
}

/// How a PNG entry starts.
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// (width, bytes) of each entry. A width byte of 0 means 256.
fn ico_entries(ico: &'static [u8]) -> Vec<(u32, &'static [u8])> {
    let u16_at = |i: usize| ico.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32_at = |i: usize| ico.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let n = u16_at(4).unwrap_or(0);
    (0..n)
        .filter_map(|i| {
            let e = 6 + 16 * i;
            let w = match *ico.get(e)? {
                0 => 256,
                w => w as u32,
            };
            let (len, off) = (u32_at(e + 8)?, u32_at(e + 12)?);
            Some((w, ico.get(off..off + len)?))
        })
        .collect()
}

pub fn load(data_dir: &Path) -> &'static str {
    let id = std::fs::read_to_string(data_dir.join("app_icon")).unwrap_or_default();
    get(id.trim()).id
}

/// Show `v` on the window: its title bar (small icon) and taskbar button (big icon).
/// egui's icon command only sets the small one, so the taskbar kept the old icon.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn set_window_icon(v: &Variant) {
    #[cfg(windows)]
    window::set(v);
}

/// The main window's handle, from `main`.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn set_hwnd(hwnd: *mut std::ffi::c_void) {
    #[cfg(windows)]
    let _ = window::WINDOW.set(hwnd as usize);
}

#[cfg(windows)]
mod window {
    use std::sync::{Mutex, OnceLock};

    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconFromResourceEx, DestroyIcon, HICON, ICON_BIG, ICON_SMALL, LR_DEFAULTCOLOR, SM_CXICON, SM_CXSMICON, SendMessageW, WM_SETICON,
    };

    use super::Variant;

    pub static WINDOW: OnceLock<usize> = OnceLock::new();
    /// The icons set last (as raw handles), destroyed once replaced.
    static OURS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    pub fn set(v: &Variant) {
        let Some(&h) = WINDOW.get() else { return };
        let hwnd = HWND(h as *mut _);
        let mut made = Vec::new();
        // SAFETY: the handle is the app's own window; each icon is created here and
        // destroyed only after the window has switched away from it.
        unsafe {
            let dpi = GetDpiForWindow(hwnd);
            for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
                let px = GetSystemMetricsForDpi(metric, dpi).max(16);
                match CreateIconFromResourceEx(v.entry(px as u32), true, 0x0003_0000, px, px, LR_DEFAULTCOLOR) {
                    Ok(icon) => {
                        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
                        made.push(icon.0 as usize);
                    }
                    Err(e) => log::warn!("app icon {}: {e}", v.id),
                }
            }
            for old in std::mem::replace(&mut *OURS.lock().unwrap(), made) {
                let _ = DestroyIcon(HICON(old as *mut _));
            }
        }
    }
}

/// Create the Start menu shortcut and point every shortcut to this exe at the chosen
/// icon, in the background. The installer rewrites its shortcuts on each update, so
/// this also runs at launch.
pub fn sync_shortcuts(id: &'static str, data_dir: &Path) {
    let data_dir = data_dir.to_owned();
    std::thread::Builder::new()
        .name("app-icon".into())
        .spawn(move || match shortcuts::sync(get(id), &data_dir) {
            Ok(0) => log::debug!("app icon {id}: shortcuts already up to date"),
            Ok(n) => log::info!("app icon {id}: updated {n} shortcut(s)"),
            Err(e) => log::warn!("app icon {id}: couldn't update shortcuts: {e:#}"),
        })
        .ok();
}

/// The shortcuts' icon file. The installer puts the icons in `icons` beside the exe, where
/// every user can read them, and gives the shortcuts it makes the chosen one, so an update
/// keeps it: that one when it's there. Else (a portable copy) one next to the settings.
#[cfg_attr(not(windows), allow(dead_code))]
fn icon_file(v: &Variant, exe: &Path, data_dir: &Path) -> anyhow::Result<PathBuf> {
    let installed = exe.with_file_name("icons").join(format!("{}.ico", v.id));
    if std::fs::read(&installed).ok().as_deref() == Some(v.ico) {
        return Ok(installed);
    }
    let dir = data_dir.join("icons");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.ico", v.id));
    if std::fs::read(&path).ok().as_deref() != Some(v.ico) {
        std::fs::write(&path, v.ico)?;
    }
    Ok(path)
}

#[cfg(windows)]
mod shortcuts {
    use std::path::{Path, PathBuf};

    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{
        FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop, IShellLinkW, KF_FLAG_DEFAULT, SHCNE_ASSOCCHANGED, SHCNE_UPDATEITEM,
        SHCNF_IDLIST, SHCNF_PATHW, SHChangeNotify, SHGetKnownFolderPath, ShellLink,
    };
    use windows::core::{GUID, HSTRING, Interface, PCWSTR};

    use super::Variant;

    /// How many shortcuts were changed or created.
    pub fn sync(v: &Variant, data_dir: &Path) -> anyhow::Result<usize> {
        let exe = std::env::current_exe()?;
        let icon = if v.id == super::CLASSIC { exe.clone() } else { super::icon_file(v, &exe, data_dir)? };
        // SAFETY: COM on this thread only, for the shell link objects below.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_err() {
            anyhow::bail!("COM init: {hr:?}");
        }
        let mut changed = Vec::new();
        match start_menu(&exe, &icon) {
            Ok(Some(lnk)) => changed.push(lnk),
            Ok(None) => {}
            Err(e) => log::warn!("start menu shortcut: {e:#}"),
        }
        for lnk in shortcut_files() {
            match update(&lnk, &exe, &icon) {
                Ok(Update::Changed) => changed.push(lnk),
                Ok(Update::None) => {}
                // All-users shortcuts need admin rights; the rest still change.
                Ok(Update::Stuck(e)) => log::info!("app icon {}: couldn't change {} (an all-users shortcut needs admin rights): {e}", v.id, lnk.display()),
                Err(e) => log::debug!("{}: {e}", lnk.display()),
            }
        }
        if !changed.is_empty() {
            // SAFETY: plain notifications; the path strings outlive the calls.
            unsafe {
                for lnk in &changed {
                    let p = HSTRING::from(lnk.as_os_str());
                    SHChangeNotify(SHCNE_UPDATEITEM, SHCNF_PATHW, Some(p.as_ptr().cast()), None);
                }
                SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
            }
        }
        Ok(changed.len())
    }

    /// The per-user Start menu link, created when missing and repointed when stale.
    /// Returns the link when it had to be written.
    fn start_menu(exe: &Path, icon: &Path) -> anyhow::Result<Option<PathBuf>> {
        let Some(dir) = known_folder(&FOLDERID_Programs) else { return Ok(None) };
        let lnk = dir.join("BitChord.lnk");
        if lnk.exists() && !points_elsewhere(&lnk, exe) {
            // The link is ours: only the icon may need catching up with the theme.
            return Ok(matches!(update(&lnk, exe, icon)?, Update::Changed).then_some(lnk));
        }
        // SAFETY: COM calls on an object this function owns, with buffers it owns.
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(exe.as_os_str()))?;
            if let Some(dir) = exe.parent() {
                link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
            }
            link.SetDescription(&HSTRING::from("BitChord"))?;
            link.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0)?;
            let file: IPersistFile = link.cast()?;
            file.Save(&HSTRING::from(lnk.as_os_str()), true)?;
        }
        log::info!("start menu shortcut: created {}", lnk.display());
        Ok(Some(lnk))
    }

    fn points_elsewhere(lnk: &Path, exe: &Path) -> bool {
        // SAFETY: COM calls on an object this function owns, with buffers it owns.
        unsafe {
            let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return true };
            let Ok(file) = link.cast::<IPersistFile>() else { return true };
            if file.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).is_err() {
                return true;
            }
            let mut buf = [0u16; 1024];
            if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_err() {
                return true;
            }
            !same_file(&from_wide(&buf), exe)
        }
    }

    /// How the last look at a shortcut went, for the log that says which of them stuck.
    enum Update {
        /// Not a shortcut to this exe, or one that shows the icon already.
        None,
        Changed,
        /// A shortcut to this exe that couldn't be written.
        Stuck(windows::core::Error),
    }

    /// Set `lnk`'s icon if it launches `exe` and doesn't show `icon` yet.
    fn update(lnk: &Path, exe: &Path, icon: &Path) -> anyhow::Result<Update> {
        // SAFETY: COM calls on an object this function owns, with buffers it owns.
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let file: IPersistFile = link.cast()?;
            file.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ)?;
            let mut buf = [0u16; 1024];
            link.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
            if !same_file(&from_wide(&buf), exe) {
                return Ok(Update::None);
            }
            let mut index = 0;
            link.GetIconLocation(&mut buf, &mut index)?;
            let current = from_wide(&buf);
            // No icon of its own means the exe's, which is the classic one.
            let showing = if current.as_os_str().is_empty() { exe.to_owned() } else { current };
            if same_file(&showing, icon) && index == 0 {
                return Ok(Update::None);
            }
            let saved = link.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0).and_then(|()| file.Save(PCWSTR::null(), true));
            Ok(saved.map_or_else(Update::Stuck, |()| Update::Changed))
        }
    }

    fn shortcut_files() -> Vec<PathBuf> {
        let mut dirs: Vec<(PathBuf, usize)> = [FOLDERID_Programs, FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_PublicDesktop]
            .iter()
            .filter_map(known_folder)
            .map(|d| (d, 2))
            .collect();
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let pinned = PathBuf::from(appdata).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned");
            dirs.push((pinned.join("TaskBar"), 1));
            dirs.push((pinned.join("StartMenu"), 1));
        }
        // Dev hook: YTM_SHORTCUT_DIR also looks for shortcuts in that folder, so tests
        // can check this without touching real shortcuts.
        if let Some(d) = std::env::var_os("YTM_SHORTCUT_DIR") {
            dirs.push((PathBuf::from(d), 1));
        }
        let mut out = Vec::new();
        for (dir, depth) in dirs {
            collect(&dir, depth, &mut out);
        }
        out
    }

    fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth > 1 {
                    collect(&p, depth - 1, out);
                }
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                out.push(p);
            }
        }
    }

    fn known_folder(id: &GUID) -> Option<PathBuf> {
        // SAFETY: the returned string is copied, then freed with CoTaskMemFree.
        unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let path = PathBuf::from(p.to_string().ok()?);
            CoTaskMemFree(Some(p.0 as *const _));
            Some(path)
        }
    }

    fn from_wide(buf: &[u16]) -> PathBuf {
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        PathBuf::from(String::from_utf16_lossy(&buf[..n]))
    }

    fn same_file(a: &Path, b: &Path) -> bool {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        canon(a).to_string_lossy().eq_ignore_ascii_case(&canon(b).to_string_lossy())
    }
}

#[cfg(target_os = "linux")]
mod shortcuts {
    pub use super::desktop::sync;
}

#[cfg(not(any(windows, target_os = "linux")))]
mod shortcuts {
    pub fn sync(_: &super::Variant, _: &std::path::Path) -> anyhow::Result<usize> {
        Ok(0)
    }
}

/// Linux: GNOME and KDE show the icon of the app's .desktop file, not the window's
/// (a Wayland window has none), so the chosen icon goes there (#146): into the user's
/// own bitchord.desktop, install.sh's, or else a copy of the system's (the .deb's, the
/// .rpm's, the Arch package's) that goes again for Classic. Only an entry that launches
/// this exe.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod desktop {
    use std::path::{Path, PathBuf};

    use super::Variant;

    const FILE: &str = "bitchord.desktop";
    /// The icon the entry comes with: the theme's bitchord, the classic one.
    const CLASSIC_ICON: &str = "bitchord";
    /// Marks a copy of the system's entry as ours, so Classic removes it again.
    const COPY: &str = "X-bitchord-Icon-Copy=true";

    /// How many entries were changed (0 or 1).
    pub fn sync(v: &Variant, data_dir: &Path) -> anyhow::Result<usize> {
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
        let Some(data_home) = data_home else { return Ok(0) };
        let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let system: Vec<PathBuf> = dirs.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("applications")).collect();
        let icon = if v.id == super::CLASSIC { None } else { Some(icon_png(v, data_dir)?) };
        let apps = data_home.join("applications");
        let changed = sync_at(icon.as_deref(), &apps, &system, &std::env::current_exe()?)?;
        if changed {
            // GLib finds the `bitchord://` handler in the MIME cache of the entry's own
            // folder, and a copy here hides the system's entry along with its cache line.
            let _ = std::process::Command::new("update-desktop-database").arg("-q").arg(&apps).status();
        }
        Ok(changed as usize)
    }

    /// The icon as a PNG next to the settings, a file per icon so the desktop doesn't
    /// show one it has cached.
    fn icon_png(v: &Variant, data_dir: &Path) -> anyhow::Result<PathBuf> {
        let dir = data_dir.join("icons");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.png", v.id));
        let png = v.png();
        if std::fs::read(&path).ok().as_deref() != Some(png) {
            std::fs::write(&path, png)?;
        }
        Ok(path)
    }

    /// Give the user's entry in `user_dir` the `icon` (`None`: classic). Whether it changed.
    fn sync_at(icon: Option<&Path>, user_dir: &Path, system_dirs: &[PathBuf], exe: &Path) -> anyhow::Result<bool> {
        let user = user_dir.join(FILE);
        let own = std::fs::read_to_string(&user).ok();
        let system = system_dirs.iter().find_map(|d| std::fs::read_to_string(d.join(FILE)).ok());
        let value = icon.map_or_else(|| CLASSIC_ICON.to_owned(), |p| p.display().to_string());
        let new = if let Some(f) = own.as_deref().filter(|f| !is_copy(f)) {
            // install.sh's (or one the user made): the icon changes in place.
            if !launches(f, exe) {
                return Ok(false);
            }
            with_icon(f, &value, false)
        } else if let Some(s) = system.as_deref().filter(|s| icon.is_some() && launches(s, exe)) {
            // Made afresh from the system's each time, so it keeps up with the package's.
            with_icon(s, &value, true)
        } else if own.as_deref().is_some_and(|f| launches(f, exe)) {
            // Our copy, no longer needed: the system's entry has the classic icon.
            std::fs::remove_file(&user)?;
            return Ok(true);
        } else {
            return Ok(false);
        };
        if own.as_deref() == Some(new.as_str()) {
            return Ok(false);
        }
        std::fs::create_dir_all(user_dir)?;
        // Whole or not at all: the desktop watches this folder.
        let tmp = user_dir.join(format!(".{FILE}.tmp"));
        std::fs::write(&tmp, &new)?;
        std::fs::rename(&tmp, &user)?;
        Ok(true)
    }

    fn is_copy(desktop: &str) -> bool {
        main_group(desktop).any(|l| l.trim() == COPY)
    }

    /// The lines of the [Desktop Entry] group (the others are its actions).
    fn main_group(desktop: &str) -> impl Iterator<Item = &str> {
        desktop.lines().skip_while(|l| l.trim() != "[Desktop Entry]").skip(1).take_while(|l| !l.trim_start().starts_with('['))
    }

    fn key_is(line: &str, key: &str) -> bool {
        line.split_once('=').is_some_and(|(k, _)| k.trim() == key)
    }

    /// Whether the entry's Exec runs `exe` (found on PATH when it's a bare name).
    fn launches(desktop: &str, exe: &Path) -> bool {
        let Some(exec) = main_group(desktop).find(|l| key_is(l, "Exec")).and_then(|l| l.split_once('=')).map(|(_, v)| v.trim()) else {
            return false;
        };
        let program = match exec.strip_prefix('"') {
            Some(rest) => rest.split('"').next().unwrap_or(""),
            None => exec.split_whitespace().next().unwrap_or(""),
        };
        let path = Path::new(program);
        let found = if path.is_absolute() || program.contains('/') {
            Some(path.to_owned())
        } else {
            std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(program)).find(|p| p.is_file()))
        };
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        found.is_some_and(|f| canon(&f) == canon(exe))
    }

    /// The entry with Icon= set to `icon` in its main group, marked as our copy or not.
    fn with_icon(desktop: &str, icon: &str, copy: bool) -> String {
        let has_icon = main_group(desktop).any(|l| key_is(l, "Icon"));
        let mut out: Vec<String> = Vec::new();
        let mut in_main = false;
        let place = |out: &mut Vec<String>| {
            out.push(format!("Icon={icon}"));
            if copy {
                out.push(COPY.to_owned());
            }
        };
        for line in desktop.lines() {
            let t = line.trim();
            if t.starts_with('[') {
                in_main = t == "[Desktop Entry]";
                out.push(line.to_owned());
                if in_main && !has_icon {
                    place(&mut out);
                }
            } else if in_main && t == COPY {
                // Placed again with the icon, if at all.
            } else if in_main && key_is(line, "Icon") {
                place(&mut out);
            } else {
                out.push(line.to_owned());
            }
        }
        let mut s = out.join("\n");
        s.push('\n');
        s
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const ENTRY: &str = "[Desktop Entry]\nType=Application\nName=BitChord\nExec=EXE\nIcon=bitchord\nStartupWMClass=bitchord\nMimeType=x-scheme-handler/bitchord;\n\n[Desktop Action x]\nIcon=other\n";

        fn scratch(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("bitchord-desktop-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn entry(exe: &Path) -> String {
            ENTRY.replace("EXE", &format!("\"{}\" %u", exe.display()))
        }

        fn icon_line(f: &str) -> String {
            main_group(f).find(|l| key_is(l, "Icon")).unwrap().to_owned()
        }

        #[test]
        fn only_the_main_groups_icon_changes() {
            let f = with_icon(ENTRY, "/d/icons/wave.png", true);
            assert_eq!(icon_line(&f), "Icon=/d/icons/wave.png");
            assert!(is_copy(&f) && f.ends_with("[Desktop Action x]\nIcon=other\n"));
            // Back again: as it was.
            assert_eq!(with_icon(&f, "bitchord", false), ENTRY);
            assert_eq!(icon_line(&with_icon("[Desktop Entry]\nName=x\n", "a.png", false)), "Icon=a.png");
        }

        #[test]
        fn install_sh_entry_changes_in_place() {
            let dir = scratch("own");
            let (user, exe) = (dir.join("user"), std::env::current_exe().unwrap());
            std::fs::create_dir_all(&user).unwrap();
            std::fs::write(user.join(FILE), entry(&exe)).unwrap();
            let icon = dir.join("wave.png");
            assert!(sync_at(Some(&icon), &user, &[], &exe).unwrap());
            let f = std::fs::read_to_string(user.join(FILE)).unwrap();
            assert_eq!(icon_line(&f), format!("Icon={}", icon.display()));
            assert!(!is_copy(&f));
            assert!(!sync_at(Some(&icon), &user, &[], &exe).unwrap());
            // Classic puts the theme's icon back, and the entry stays.
            assert!(sync_at(None, &user, &[], &exe).unwrap());
            assert_eq!(std::fs::read_to_string(user.join(FILE)).unwrap(), entry(&exe));
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn a_package_entry_gets_a_copy_until_classic() {
            let dir = scratch("copy");
            let (user, system, exe) = (dir.join("user"), dir.join("system"), std::env::current_exe().unwrap());
            std::fs::create_dir_all(&system).unwrap();
            std::fs::write(system.join(FILE), entry(&exe)).unwrap();
            let icon = dir.join("vinyl.png");
            let dirs = [dir.join("none"), system.clone()];
            assert!(sync_at(Some(&icon), &user, &dirs, &exe).unwrap());
            let f = std::fs::read_to_string(user.join(FILE)).unwrap();
            assert!(is_copy(&f) && icon_line(&f) == format!("Icon={}", icon.display()));
            assert!(!sync_at(Some(&icon), &user, &dirs, &exe).unwrap());
            assert!(sync_at(None, &user, &dirs, &exe).unwrap());
            assert!(!user.join(FILE).exists());
            assert!(!sync_at(None, &user, &dirs, &exe).unwrap());
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn another_copy_of_the_apps_entry_is_left_alone() {
            let dir = scratch("other");
            let (user, system, exe) = (dir.join("user"), dir.join("system"), std::env::current_exe().unwrap());
            let other = dir.join("bitchord");
            std::fs::write(&other, b"not this exe").unwrap();
            for d in [&user, &system] {
                std::fs::create_dir_all(d).unwrap();
            }
            std::fs::write(system.join(FILE), entry(&other)).unwrap();
            let icon = dir.join("wave.png");
            // No entry of its own made for a package that runs another copy...
            assert!(!sync_at(Some(&icon), &user, std::slice::from_ref(&system), &exe).unwrap());
            assert!(!user.join(FILE).exists());
            // ...and neither another copy's entry nor its icon copy touched.
            std::fs::write(user.join(FILE), with_icon(&entry(&other), "/x.png", true)).unwrap();
            assert!(!sync_at(None, &user, std::slice::from_ref(&system), &exe).unwrap());
            assert!(user.join(FILE).exists());
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_has_every_size() {
        for v in ALL {
            let sizes: Vec<u32> = ico_entries(v.ico).iter().map(|(w, _)| *w).collect();
            assert!(sizes.contains(&16) && sizes.contains(&32) && sizes.contains(&256), "{}: {sizes:?}", v.id);
            for size in [16, 24, 32, 56, 256] {
                let img = v.rgba(size).unwrap_or_else(|| panic!("{} doesn't decode at {size}", v.id));
                assert_eq!(img.dimensions(), (size, size), "{}", v.id);
            }
        }
    }

    #[test]
    fn picks_the_smallest_entry_that_fits() {
        let v = get("gear");
        let w = |size| v.pixels(size).unwrap().width();
        assert_eq!(w(16), 16);
        assert_eq!(w(50), 64);
        assert_eq!(w(300), 256);
        assert_eq!(get("nonsense").id, CLASSIC);
    }

    #[test]
    fn the_installer_knows_every_icon() {
        let ids: Vec<_> = ALL.iter().filter(|v| v.id != CLASSIC).map(|v| v.id).collect();
        let list = format!("IconVariants = ',{},';", ids.join(","));
        assert!(include_str!("../installer/bitchord.iss").contains(&list), "installer/bitchord.iss should have {list}");
    }

    #[test]
    fn shortcuts_use_the_installers_icon_when_it_is_the_same() {
        let dir = std::env::temp_dir().join(format!("bitchord-appicon-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (app, data) = (dir.join("app"), dir.join("data"));
        let (exe, v) = (app.join("bitchord.exe"), get("wave"));
        // A portable copy: one in the data folder.
        assert_eq!(icon_file(v, &exe, &data).unwrap(), data.join("icons").join("wave.ico"));
        // The installer's, once it's there.
        let installed = app.join("icons").join("wave.ico");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, v.ico).unwrap();
        assert_eq!(icon_file(v, &exe, &data).unwrap(), installed);
        // Not one from another version of the icon.
        std::fs::write(&installed, b"older").unwrap();
        assert_eq!(icon_file(v, &exe, &data).unwrap(), data.join("icons").join("wave.ico"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn small_entries_are_bitmaps_with_a_mask_and_large_ones_pngs() {
        for v in ALL {
            for (w, entry) in ico_entries(v.ico) {
                if w > 48 {
                    assert!(entry.starts_with(PNG_MAGIC), "{} {w}", v.id);
                    continue;
                }
                let at = |i: usize| u32::from_le_bytes(entry[i..i + 4].try_into().unwrap());
                // A 40-byte header, both bitmaps' heights in one, 1 plane of 32 bits, not compressed.
                assert_eq!((at(0), at(4), at(8), at(12), at(16)), (40, w, 2 * w, 1 | (32 << 16), 0), "{} {w}", v.id);
                let (colors, stride) = ((w * w * 4) as usize, w.div_ceil(32) as usize * 4);
                let mask = &entry[40 + colors..];
                assert_eq!(mask.len(), stride * w as usize, "{} {w}", v.id);
                let img = v.pixels(w).unwrap();
                assert_eq!(img.dimensions(), (w, w), "{}", v.id);
                // Rows from the bottom up, each padded to 32 bits; a set bit is a transparent pixel.
                for (y, row) in mask.chunks_exact(stride).rev().enumerate() {
                    for x in 0..stride * 8 {
                        let clear = (x as u32) < w && img.get_pixel(x as u32, y as u32)[3] == 0;
                        assert_eq!(row[x / 8] & (0x80 >> (x % 8)) != 0, clear, "{} {w} ({x}, {y})", v.id);
                    }
                }
            }
            for size in [16, 20, 24, 32, 48, 64, 256] {
                let img = v.rgba(size).unwrap_or_else(|| panic!("{} doesn't decode at {size}", v.id));
                assert_eq!(img.dimensions(), (size, size), "{}", v.id);
            }
            assert!(v.png().starts_with(PNG_MAGIC), "{}", v.id);
        }
    }

    /// The red icons carry no pure-red pixel anymore, in any entry or in what the tray is
    /// given: where a small icon came out with black patches, they followed such pixels.
    /// (The fork's icons keep their black marks; only the pure red was #FF0000.)
    #[test]
    fn the_red_icons_have_no_pure_red() {
        for v in ["official", "smilering"].map(get) {
            for (w, _) in ico_entries(v.ico) {
                let img = v.pixels(w).unwrap();
                assert_eq!(img.width(), w, "{}", v.id);
                assert!(img.pixels().all(|p| p[0] != 255 || p[1] >= 1 || p[2] >= 1), "{} {w}", v.id);
            }
            assert!(v.rgba(32).unwrap().pixels().all(|p| p[0] != 255 || p[1] >= 1 || p[2] >= 1), "{} tray", v.id);
        }
    }
}
