//! Shell selection (`core/src/shell/select.ts`).

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use parking_lot::Mutex;

struct Meta {
    deny: bool,
    login: bool,
    ps: bool,
}

fn meta(file: &str) -> Option<Meta> {
    Some(match name(file).as_str() {
        "bash" | "dash" | "ksh" | "sh" | "zsh" => Meta { deny: false, login: true, ps: false },
        "fish" => Meta { deny: true, login: true, ps: false },
        "nu" => Meta { deny: true, login: false, ps: false },
        "powershell" | "pwsh" => Meta { deny: false, login: false, ps: true },
        _ => return None,
    })
}

/// `ShellSelect.name`: lowercase basename (win32: parsed name without extension). A Windows machine names its shell
/// the Windows way (`C:\…\pwsh.exe`) whatever this server runs on, so a path with a drive, a backslash or `.exe`
/// parses win32-style on any OS (2.4.3, #66912): WSL's `…/powershell.exe` is PowerShell.
pub fn name(file: &str) -> String {
    if cfg!(windows) || windows_style(file) {
        let normalized = crate::file_access::windows_path(file).replace('\\', "/");
        let base = normalized.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
        return match base.rfind('.') {
            Some(i) if i > 0 => base[..i].to_lowercase(),
            _ => base.to_lowercase(),
        };
    }
    Path::new(file).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// `/^[A-Za-z]:[\\/]|\\|\.exe$/i`
fn windows_style(file: &str) -> bool {
    let b = file.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
        || file.contains('\\')
        || file.len() >= 4 && file.get(file.len() - 4..).is_some_and(|ext| ext.eq_ignore_ascii_case(".exe"))
}

pub fn login(file: &str) -> bool {
    meta(file).is_some_and(|m| m.login)
}

pub fn ps(file: &str) -> bool {
    meta(file).is_some_and(|m| m.ps)
}

fn compatible(file: &str) -> bool {
    !meta(file).is_some_and(|m| m.deny)
}

/// `ShellSelect.args(file, command)`.
pub fn args(file: &str, command: &str) -> Vec<String> {
    let n = name(file);
    if n == "cmd" {
        return vec!["/c".into(), command.into()];
    }
    if ps(file) {
        return vec!["-NoLogo".into(), "-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), command.into()];
    }
    // zsh aborts the whole line on an unmatched glob; pass it through literally as bash does.
    if n == "zsh" {
        return vec!["+o".into(), "nomatch".into(), "-c".into(), command.into()];
    }
    vec!["-c".into(), command.into()]
}

fn find(name: &str, bin: Option<&Path>) -> Option<String> {
    crate::util::which(name, bin).map(|p| p.to_string_lossy().into_owned())
}

fn gitbash(bin: Option<&Path>) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let git = find("git", bin)?;
    let file = PathBuf::from(git).join("..").join("..").join("bin").join("bash.exe");
    std::fs::metadata(&file).ok().filter(|m| m.len() > 0).map(|_| file.to_string_lossy().into_owned())
}

fn full(file: &str, bin: Option<&Path>) -> String {
    if !cfg!(windows) {
        return file.to_string();
    }
    let shell = crate::file_access::windows_path(file);
    let has_dir = shell.contains('/') || shell.contains('\\');
    if has_dir {
        if shell.starts_with('/') && name(&shell) == "bash" {
            return gitbash(bin).unwrap_or(shell);
        }
        return shell;
    }
    if name(&shell) == "bash" {
        return gitbash(bin).or_else(|| find(&shell, bin)).unwrap_or(shell);
    }
    find(&shell, bin).unwrap_or(shell)
}

fn executable(file: &str, bin: Option<&Path>) -> Option<String> {
    let shell = full(file, bin);
    if Path::new(&crate::file_access::windows_path(&shell)).is_absolute() {
        // Check the alias first: stat fails with EACCES for it.
        if crate::util::is_app_execution_alias(Path::new(&shell)) {
            return Some(shell);
        }
        return std::fs::metadata(&shell).ok().filter(|m| m.is_file()).map(|_| shell);
    }
    find(&shell, bin)
}

fn fallback(bin: Option<&Path>) -> String {
    if cfg!(target_os = "macos") {
        return "/bin/zsh".into();
    }
    find("bash", bin).unwrap_or_else(|| "/bin/sh".into())
}

fn win(bin: Option<&Path>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in [
        find("pwsh", bin),
        find("powershell", bin),
        gitbash(bin),
        Some(std::env::var("COMSPEC").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "cmd.exe".into())),
    ]
    .into_iter()
    .flatten()
    {
        let f = full(&item, bin);
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

fn select(file: Option<&str>, compat: bool, bin: Option<&Path>) -> String {
    if let Some(file) = file.filter(|f| !f.is_empty()) {
        if !compat || compatible(file) {
            if let Some(shell) = executable(file, bin) {
                return shell;
            }
        }
    }
    if cfg!(windows) {
        return win(bin).into_iter().next().unwrap_or_else(|| fallback(bin));
    }
    fallback(bin)
}

/// A default shell found before, with what it was found from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cached {
    bin: Option<PathBuf>,
    /// `SHELL` when it was found.
    shell: Option<String>,
    /// `COMSPEC` when it was found (Windows only).
    comspec: Option<String>,
    value: String,
}

/// One cached default per priority: `config`, then `compat`.
type Cache = Mutex<[Option<Cached>; 2]>;

static CACHE: LazyLock<Cache> = LazyLock::new(|| Mutex::new([None, None]));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Config,
    Compat,
}

/// `exists(file, bin)`: whether a shell found before is still there.
fn exists(file: &str, bin: Option<&Path>) -> bool {
    if Path::new(&crate::file_access::windows_path(file)).is_absolute() {
        return crate::util::is_app_execution_alias(Path::new(file)) || std::fs::metadata(file).is_ok_and(|m| m.is_file());
    }
    find(file, bin).is_some()
}

/// `ShellSelect.resolve({priority}, configShell, options, bin)`.
///
/// The default shell is cached, and the cached one is used only while `SHELL` and (on Windows) `COMSPEC` are what they
/// were and its file still exists (2.7.0, #75515, #75525, #75526): changing either, or removing the shell, drops the
/// cached path without probing `PATH` and Git on Windows for every command.
pub fn resolve(priority: Priority, config_shell: Option<&str>, bin: Option<&Path>) -> String {
    if let Some(shell) = config_shell.filter(|s| !s.is_empty()) {
        return select(Some(shell), priority == Priority::Compat, bin);
    }
    let shell = std::env::var("SHELL").ok();
    let comspec = if cfg!(windows) { std::env::var("COMSPEC").ok() } else { None };
    resolve_default(&CACHE, priority, bin, shell, comspec)
}

/// [`resolve`] without a configured shell, from the given `SHELL` and `COMSPEC`.
fn resolve_default(cache: &Cache, priority: Priority, bin: Option<&Path>, shell: Option<String>, comspec: Option<String>) -> String {
    let compat = priority == Priority::Compat;
    let slot = if compat { 1 } else { 0 };
    let key = bin.map(Path::to_path_buf);
    let cached = cache.lock()[slot].clone();
    if let Some(cached) = cached
        && cached.bin == key
        && cached.shell == shell
        && cached.comspec == comspec
        && exists(&cached.value, bin)
    {
        return cached.value;
    }
    let value = select(shell.as_deref(), compat, bin);
    cache.lock()[slot] = Some(Cached { bin: key, shell, comspec, value: value.clone() });
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_args() {
        assert_eq!(name("/usr/bin/Bash"), "bash");
        assert!(ps("/usr/bin/pwsh"));
        assert!(login("/bin/zsh"));
        assert_eq!(args("/bin/bash", "ls"), vec!["-c", "ls"]);
        assert_eq!(args("/usr/bin/fish", "ls"), vec!["-c", "ls"]);
        assert_eq!(args("/bin/zsh", "echo hi"), vec!["+o", "nomatch", "-c", "echo hi"]);
        assert_eq!(args("pwsh", "ls"), vec!["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "ls"]);
        assert_eq!(args("cmd", "dir"), vec!["/c", "dir"]);
    }

    /// shell.test.ts "normalizes shell names" (2.4.3, #66912): a Windows machine's shell path reads the same on any
    /// server.
    #[test]
    fn windows_shell_paths_read_the_same_on_any_os() {
        assert_eq!(name("C:/tools/NU.EXE"), "nu");
        assert_eq!(name("C:/tools/PWSH.EXE"), "pwsh");
        assert_eq!(name("C:\\Program Files\\PowerShell\\7\\pwsh.exe"), "pwsh");
        assert_eq!(name("powershell.exe"), "powershell");
        assert_eq!(name("/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"), "powershell");
        for shell in ["pwsh", "powershell", "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"] {
            assert_eq!(args(shell, "Write-Output hi"), vec!["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "Write-Output hi"]);
        }
    }

    /// A file a default shell can be: any regular file with a name no rule excludes.
    fn shell_file(dir: &Path, name: &str) -> String {
        let file = dir.join(name);
        std::fs::write(&file, "").unwrap();
        file.to_string_lossy().into_owned()
    }

    /// shell.test.ts (2.7.0, #75515): the cached default follows `SHELL`. Upstream's tests no longer reset the cache
    /// between cases, and neither can anything else.
    #[test]
    fn the_cached_default_shell_follows_shell() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (shell_file(dir.path(), "one-shell"), shell_file(dir.path(), "two-shell"));
        let cache: Cache = Mutex::new([None, None]);
        for priority in [Priority::Config, Priority::Compat] {
            let resolve = |shell: &str| resolve_default(&cache, priority, None, Some(shell.to_string()), None);
            assert_eq!(resolve(&one), one);
            assert_eq!(resolve(&one), one);
            // 2.6.7 kept answering with the first shell until the process restarted.
            assert_eq!(resolve(&two), two);
            assert_eq!(resolve(&one), one);
        }
        // Each priority keeps its own.
        let cached = cache.lock().clone();
        assert_eq!(cached[0].as_ref().map(|c| c.value.clone()), Some(one.clone()));
        assert_eq!(cached[1].as_ref().map(|c| c.shell.clone()), Some(Some(one)));
    }

    /// 2.7.0 (#75526): a cached shell that was removed is dropped. What is found instead is cached in its place, for
    /// as long as `SHELL` stays what it is.
    #[test]
    fn a_removed_shell_drops_the_cached_path() {
        let dir = tempfile::tempdir().unwrap();
        let shell = shell_file(dir.path(), "gone-shell");
        let cache: Cache = Mutex::new([None, None]);
        let resolve = || resolve_default(&cache, Priority::Config, None, Some(shell.clone()), None);
        assert_eq!(resolve(), shell);
        std::fs::remove_file(&shell).unwrap();
        let fallback = resolve();
        assert_ne!(fallback, shell);
        assert_eq!(fallback, select(None, false, None));
        std::fs::write(&shell, "").unwrap();
        assert_eq!(resolve(), fallback);
        // Another `SHELL` looks again, and so does going back to the first.
        let other = shell_file(dir.path(), "other-shell");
        assert_eq!(resolve_default(&cache, Priority::Config, None, Some(other.clone()), None), other);
        assert_eq!(resolve(), shell);
    }

    /// 2.7.0 (#75525): the cached default is also keyed by `COMSPEC` (read on Windows only) and by the bin
    /// directory, so a change of either looks again.
    #[test]
    fn the_cached_default_shell_is_keyed_by_comspec_and_bin() {
        let dir = tempfile::tempdir().unwrap();
        let shell = shell_file(dir.path(), "kept-shell");
        let cache: Cache = Mutex::new([None, None]);
        let resolve = |comspec: Option<&str>, bin: Option<&Path>| {
            resolve_default(&cache, Priority::Config, bin, Some(shell.clone()), comspec.map(String::from))
        };
        let stored = || cache.lock()[0].clone().unwrap();
        assert_eq!(resolve(Some("C:\\Windows\\system32\\cmd.exe"), None), shell);
        assert_eq!(stored().comspec.as_deref(), Some("C:\\Windows\\system32\\cmd.exe"));
        // A hit leaves the entry as it was.
        let before = stored();
        assert_eq!(resolve(Some("C:\\Windows\\system32\\cmd.exe"), None), shell);
        assert_eq!(stored(), before);
        assert_eq!(resolve(Some("D:\\tools\\cmd.exe"), None), shell);
        assert_eq!(stored().comspec.as_deref(), Some("D:\\tools\\cmd.exe"));
        assert_eq!(resolve(Some("D:\\tools\\cmd.exe"), Some(dir.path())), shell);
        assert_eq!(stored().bin.as_deref(), Some(dir.path()));
        // A relative cached value exists while it is found on the search path.
        assert!(!exists("no-such-shell-anywhere", None));
        assert!(exists(&shell, None));
    }

    #[test]
    fn compat_rejects_fish() {
        let chosen = select(Some("/usr/bin/fish"), true, None);
        assert_ne!(name(&chosen), "fish");
        if cfg!(unix) {
            assert_eq!(select(Some("/bin/sh"), true, None), "/bin/sh");
        }
    }
}
