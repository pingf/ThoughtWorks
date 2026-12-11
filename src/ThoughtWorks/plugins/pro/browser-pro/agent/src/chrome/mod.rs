//! Chrome discovery and launch.
pub mod bundled;

use crate::cdp::Cdp;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

pub const VIEWPORT: (u32, u32) = (1280, 800);

/// `browserPro.browser`: `bundled` (default) | `system` | absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Bundled,
    System,
    Custom(PathBuf),
}

impl Source {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim() {
            "" | "bundled" => Ok(Self::Bundled),
            "system" => Ok(Self::System),
            path => {
                let path = PathBuf::from(path);
                if !path.is_absolute() {
                    bail!("browserPro.browser must be \"bundled\", \"system\" or an absolute path");
                }
                Ok(Self::Custom(path))
            }
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Bundled => "bundled".into(),
            Self::System => "system".into(),
            Self::Custom(path) => path.display().to_string(),
        }
    }
}

/// Default install locations of Chrome-compatible browsers, most preferred first.
pub fn system_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(target_os = "macos")]
    {
        let apps = [
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            "Chromium.app/Contents/MacOS/Chromium",
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "Google Chrome Beta.app/Contents/MacOS/Google Chrome Beta",
            "Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
        ];
        let home = std::env::var_os("HOME").map(PathBuf::from);
        for app in apps {
            out.push(Path::new("/Applications").join(app));
            if let Some(home) = &home {
                out.push(home.join("Applications").join(app));
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let names = ["google-chrome-stable", "google-chrome", "chromium", "chromium-browser", "microsoft-edge"];
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path) {
                out.extend(names.iter().map(|name| dir.join(name)));
            }
        }
        out.extend(["/opt/google/chrome/chrome", "/snap/bin/chromium"].map(PathBuf::from));
    }
    #[cfg(windows)]
    {
        let suffixes = [
            r"Google\Chrome\Application\chrome.exe",
            r"Chromium\Application\chrome.exe",
            r"Microsoft\Edge\Application\msedge.exe",
        ];
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
            if let Some(base) = std::env::var_os(var) {
                out.extend(suffixes.iter().map(|s| PathBuf::from(&base).join(s)));
            }
        }
    }
    out
}

pub fn find_system() -> Result<PathBuf> {
    system_candidates()
        .into_iter()
        .find(|path| path.is_file())
        .context("no system Chrome found; install Google Chrome or switch browserPro.browser to \"bundled\"")
}

pub fn args(profile: &Path, pipe: bool) -> Vec<String> {
    let (width, height) = VIEWPORT;
    let mut args = vec![
        if pipe { "--remote-debugging-pipe".to_owned() } else { "--remote-debugging-port=0".to_owned() },
        format!("--user-data-dir={}", profile.display()),
        "--headless=new".into(),
        format!("--window-size={width},{height}"),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-background-networking".into(),
        "--disable-component-update".into(),
        "--disable-sync".into(),
        "--disable-features=Translate,MediaRouter".into(),
        "--hide-scrollbars".into(),
        "--mute-audio".into(),
    ];
    if cfg!(target_os = "macos") {
        args.push("--use-mock-keychain".into());
    }
    if cfg!(target_os = "linux") {
        args.push("--password-store=basic".into());
    }
    args.push("about:blank".into());
    args
}

pub struct Process {
    pub child: tokio::process::Child,
    pub cdp: Arc<Cdp>,
}

impl Process {
    pub async fn kill(mut self) {
        self.cdp.close();
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }
}

fn command(executable: &Path, profile: &Path, pipe: bool) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(executable);
    // stdin/stdout belong to the host protocol; Chrome must never touch them.
    command.args(args(profile, pipe)).stdin(Stdio::null()).stdout(Stdio::null()).kill_on_drop(true);
    // Chrome's own log is noisy; forward it to the plugin log only on request.
    if std::env::var_os("TW_BROWSER_PRO_CHROME_LOG").is_some() {
        command.stderr(Stdio::inherit());
    } else {
        command.stderr(Stdio::null());
    }
    command
}

#[cfg(unix)]
pub async fn launch(executable: &Path, profile: &Path) -> Result<Process> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    fn pipe() -> Result<(OwnedFd, OwnedFd)> {
        let mut fds = [0; 2];
        // SAFETY: `fds` is a valid two-element buffer.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        for fd in fds {
            // SAFETY: fd was just returned by pipe().
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        // SAFETY: both descriptors are open and exclusively owned here.
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }

    std::fs::create_dir_all(profile)?;
    let (child_in, to_chrome) = pipe()?;
    let (from_chrome, child_out) = pipe()?;
    let (child_in_fd, child_out_fd) = (child_in.as_raw_fd(), child_out.as_raw_fd());

    let mut command = command(executable, profile, true);
    // SAFETY: only async-signal-safe calls (fcntl, dup2) run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            // Move both ends above 4 first so the dup2 calls cannot clobber each other.
            let input = libc::fcntl(child_in_fd, libc::F_DUPFD, 10);
            let output = libc::fcntl(child_out_fd, libc::F_DUPFD, 10);
            if input < 0 || output < 0 || libc::dup2(input, 3) < 0 || libc::dup2(output, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::close(input);
            libc::close(output);
            Ok(())
        });
    }
    let child = command.spawn().with_context(|| format!("failed to start {}", executable.display()))?;
    drop((child_in, child_out));

    let (cdp, outgoing) = Cdp::new();
    crate::cdp::attach_pipe(cdp.clone(), outgoing, to_chrome, from_chrome)?;
    Ok(Process { child, cdp })
}

#[cfg(windows)]
pub async fn launch(executable: &Path, profile: &Path) -> Result<Process> {
    use std::time::{Duration, Instant};

    std::fs::create_dir_all(profile)?;
    let port_file = profile.join("DevToolsActivePort");
    let _ = std::fs::remove_file(&port_file);
    let mut child = command(executable, profile, false)
        .spawn()
        .with_context(|| format!("failed to start {}", executable.display()))?;
    let started = Instant::now();
    let url = loop {
        if let Ok(text) = std::fs::read_to_string(&port_file) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                break format!("ws://127.0.0.1:{}{}", port.trim(), path.trim());
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            bail!("Chrome exited during startup ({status})");
        }
        if started.elapsed() > Duration::from_secs(30) {
            let _ = child.start_kill();
            bail!("Chrome did not open its DevTools endpoint");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let (cdp, outgoing) = Cdp::new();
    crate::cdp::attach_websocket(cdp.clone(), outgoing, &url).await?;
    Ok(Process { child, cdp })
}

/// Profile directory per window: `$DATA/profiles/<window>`, sanitized.
pub fn profile_dir(data_dir: &Path, window: &str) -> PathBuf {
    let safe = window.len() <= 64
        && !window.is_empty()
        && window.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let name = if safe { window.to_owned() } else { format!("w-{}", &crate::device::fingerprint_of(window)[..16]) };
    data_dir.join("profiles").join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_browser_sources() {
        assert_eq!(Source::parse("").unwrap(), Source::Bundled);
        assert_eq!(Source::parse("bundled").unwrap(), Source::Bundled);
        assert_eq!(Source::parse(" system ").unwrap(), Source::System);
        let path = if cfg!(windows) { r"C:\Chrome\chrome.exe" } else { "/opt/chrome/chrome" };
        assert_eq!(Source::parse(path).unwrap(), Source::Custom(path.into()));
        assert!(Source::parse("chrome").is_err());
    }

    #[test]
    fn launches_with_a_pipe_and_a_window_profile() {
        let args = args(Path::new("/data/profiles/main"), true);
        assert_eq!(args[0], "--remote-debugging-pipe");
        assert!(args.contains(&"--user-data-dir=/data/profiles/main".to_owned()));
        assert!(!args.iter().any(|a| a.starts_with("--remote-debugging-port")));
    }

    #[test]
    fn sanitizes_profile_names() {
        let data = Path::new("/d");
        assert_eq!(profile_dir(data, "main"), Path::new("/d/profiles/main"));
        let odd = profile_dir(data, "../etc");
        assert!(odd.starts_with("/d/profiles") && odd.file_name().unwrap().to_str().unwrap().starts_with("w-"));
    }

    #[test]
    fn lists_system_candidates() {
        assert!(!system_candidates().is_empty() || cfg!(not(any(unix, windows))));
    }
}
