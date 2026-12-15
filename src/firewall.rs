//! Windows firewall, ported from Mochy Desktop: phones reach this computer on
//! the link ports, and Windows turns those calls away until the running exe
//! has an inbound allow rule for the network it's on. The computer still
//! reaches the phone, so the link looks half working and the phone always
//! shows the computer as offline.
//!
//! On launch the rule is checked (no admin needed) and, the first time for
//! this exe, put right with one elevation prompt. The link also says when a
//! phone answers this computer but never calls it, and then it's checked
//! again.

use std::path::PathBuf;
use std::sync::OnceLock;

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    /// An enabled inbound allow rule covers this exe on the network it's on, and nothing blocks it.
    Allowed,
    /// No rule for this exe, or none that covers the current network.
    Missing,
    /// An inbound block rule for this exe wins over any allow.
    Blocked,
    /// The check itself couldn't run.
    Unknown,
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    AlreadyAllowed,
    Fixed,
    /// Asked once already for this exe and the person said no, so launch doesn't ask again.
    NotAskedAgain,
    Declined,
    Failed,
}

/// Where the once-per-exe asking note lives: the app's data dir, set at launch.
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn init(data_dir: PathBuf) {
    let _ = DATA_DIR.set(data_dir);
}

// A PowerShell single-quoted literal, where the only special character is the quote itself.
#[cfg_attr(not(windows), allow(dead_code))]
fn ps_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Reads the exe's inbound rules and the current networks' categories, and prints allow, block or missing.
#[cfg_attr(not(windows), allow(dead_code))]
fn check_script(exe: &str) -> String {
    format!(
        "$p = {exe}; \
         $r = @(Get-NetFirewallApplicationFilter -Program $p -ErrorAction SilentlyContinue | Get-NetFirewallRule -ErrorAction SilentlyContinue | Where-Object {{ \"$($_.Direction)\" -eq 'Inbound' -and \"$($_.Enabled)\" -eq 'True' }}); \
         $cats = @(Get-NetConnectionProfile -ErrorAction SilentlyContinue | ForEach-Object {{ $c = \"$($_.NetworkCategory)\"; if ($c -eq 'DomainAuthenticated') {{ 'Domain' }} else {{ $c }} }}); \
         if (@($r | Where-Object {{ \"$($_.Action)\" -eq 'Block' }}).Count -gt 0) {{ 'block' }} \
         elseif (@($r | Where-Object {{ \"$($_.Action)\" -eq 'Allow' }} | Where-Object {{ $pr = \"$($_.Profile)\"; $pr -eq 'Any' -or $cats.Count -eq 0 -or @($cats | Where-Object {{ $pr -match $_ }}).Count -gt 0 }}).Count -gt 0) {{ 'allow' }} \
         else {{ 'missing' }}",
        exe = ps_literal(exe)
    )
}

/// Run elevated: drops every inbound rule for this exe (stale allows and the block
/// Windows made when its prompt was dismissed), then allows it from the local
/// network only, on whatever kind of network that is.
#[cfg_attr(not(windows), allow(dead_code))]
fn fix_script(exe: &str) -> String {
    format!(
        "$p = {exe}; \
         Get-NetFirewallApplicationFilter -Program $p -ErrorAction SilentlyContinue | Get-NetFirewallRule -ErrorAction SilentlyContinue | Where-Object {{ \"$($_.Direction)\" -eq 'Inbound' }} | Remove-NetFirewallRule -ErrorAction SilentlyContinue; \
         New-NetFirewallRule -DisplayName 'BitChord' -Description 'Lets your paired phones reach BitChord on this network.' -Direction Inbound -Action Allow -Program $p -Profile Any -RemoteAddress LocalSubnet | Out-Null",
        exe = ps_literal(exe)
    )
}

// PowerShell's -EncodedCommand takes the script as base64 of utf-16le, which sidesteps every quoting layer.
#[cfg_attr(not(windows), allow(dead_code))]
fn encode_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64(&bytes)
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn powershell() -> Command {
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass"]).creation_flags(CREATE_NO_WINDOW);
        cmd
    }

    fn exe() -> Option<String> {
        let path = std::env::current_exe().ok()?;
        let path = path.canonicalize().unwrap_or(path);
        // Canonicalize gives \\?\C:\..., which the firewall's program filter doesn't match.
        let s = path.to_string_lossy().into_owned();
        Some(s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s))
    }

    pub(crate) fn status() -> Status {
        let Some(exe) = exe() else { return Status::Unknown };
        let out = powershell().args(["-EncodedCommand", &encode_command(&check_script(&exe))]).output();
        match out {
            Ok(o) => match String::from_utf8_lossy(&o.stdout).trim() {
                "allow" => Status::Allowed,
                "block" => Status::Blocked,
                "missing" => Status::Missing,
                _ => Status::Unknown,
            },
            Err(_) => Status::Unknown,
        }
    }

    // One UAC prompt; false when it was declined or the rule still isn't there.
    fn repair() -> Result<(), Outcome> {
        let exe = exe().ok_or(Outcome::Failed)?;
        let inner = encode_command(&fix_script(&exe));
        let outer = format!(
            "try {{ Start-Process -FilePath 'powershell.exe' -Verb RunAs -WindowStyle Hidden -Wait -ArgumentList '-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-EncodedCommand','{inner}'; exit 0 }} catch {{ exit 5 }}"
        );
        let ran = powershell().args(["-EncodedCommand", &encode_command(&outer)]).status().map_err(|_| Outcome::Failed)?;
        if ran.code() == Some(5) {
            return Err(Outcome::Declined);
        }
        if status() == Status::Allowed {
            Ok(())
        } else {
            Err(Outcome::Failed)
        }
    }

    // Which exes the person was already asked about, so launch only ever asks once for each.
    fn asked_file() -> PathBuf {
        DATA_DIR.get().cloned().unwrap_or_else(std::env::temp_dir).join("firewall-asked.txt")
    }

    fn was_asked(exe: &str) -> bool {
        std::fs::read_to_string(asked_file()).map(|s| s.lines().any(|l| l.eq_ignore_ascii_case(exe))).unwrap_or(false)
    }

    fn mark_asked(exe: &str) {
        let mut text = std::fs::read_to_string(asked_file()).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(exe);
        text.push('\n');
        let _ = std::fs::write(asked_file(), text);
    }

    // At launch the person is asked at most once per exe; when the link saw a phone
    // that can't get through, asked again (still at most once per run, which the
    // link makes sure of).
    pub(crate) fn ensure(problem_seen: bool) -> Outcome {
        let current = status();
        log::info!("[link] firewall {current:?}{}", if problem_seen { " (a phone couldn't reach this computer)" } else { "" });
        if current == Status::Allowed {
            return Outcome::AlreadyAllowed;
        }
        // A check that couldn't run is a problem, not all-clear: saying
        // "already allowed" here would leave a phone that can't get through
        // met with silence.
        if current == Status::Unknown {
            return Outcome::Failed;
        }
        let Some(exe) = exe() else { return Outcome::Failed };
        if !problem_seen && was_asked(&exe) {
            return Outcome::NotAskedAgain;
        }
        mark_asked(&exe);
        let outcome = match repair() {
            Ok(()) => Outcome::Fixed,
            Err(o) => o,
        };
        log::info!("[link] firewall repair: {outcome:?}");
        outcome
    }
}

#[cfg(windows)]
pub(crate) use imp::ensure;

// Elsewhere there's no firewall prompt to get past.
#[cfg(not(windows))]
pub(crate) fn ensure(_problem_seen: bool) -> Outcome {
    Outcome::AlreadyAllowed
}

/// What to tell the person, if anything.
pub(crate) fn message(outcome: Outcome, problem_seen: bool) -> Option<&'static str> {
    match outcome {
        Outcome::Fixed => Some("Windows Firewall now lets your phone reach BitChord on this network."),
        Outcome::Declined if problem_seen => Some("Your phone can't reach BitChord because Windows Firewall is blocking it. Allow BitChord when Windows asks, or add an inbound rule for it."),
        Outcome::Failed if problem_seen => Some("Your phone can't reach BitChord. Check that Windows Firewall allows BitChord on this network."),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        // What PowerShell expects for "dir": utf-16le, then base64.
        assert_eq!(encode_command("dir"), "ZABpAHIA");
    }

    #[test]
    fn exe_paths_are_quoted_for_powershell() {
        assert_eq!(ps_literal(r"D:\Games\BitChord.exe"), r"'D:\Games\BitChord.exe'");
        assert_eq!(ps_literal(r"C:\Users\O'Neil\BitChord.exe"), r"'C:\Users\O''Neil\BitChord.exe'");
        let check = check_script(r"C:\Users\O'Neil\BitChord.exe");
        assert!(check.starts_with(r"$p = 'C:\Users\O''Neil\BitChord.exe';"));
        let fix = fix_script(r"D:\Games\BitChord.exe");
        assert!(fix.contains("-RemoteAddress LocalSubnet") && fix.contains("-Profile Any") && fix.contains("Remove-NetFirewallRule"));
    }

    #[test]
    fn only_real_problems_are_mentioned() {
        assert!(message(Outcome::AlreadyAllowed, true).is_none());
        assert!(message(Outcome::NotAskedAgain, false).is_none());
        assert!(message(Outcome::Declined, false).is_none());
        assert!(message(Outcome::Declined, true).is_some());
        assert!(message(Outcome::Fixed, false).is_some());
    }
}
