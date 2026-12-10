//! "Check for updates": asks GitHub for the latest release and compares its version with this build's.
//! Only runs when the user presses the button; nothing is sent besides a plain GET.

use std::sync::{Arc, Mutex};
use std::time::Duration;

const API_URL: &str = "https://api.github.com/repos/tonihardianto/sshtup/releases/latest";

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    /// `can_install`: this install may replace itself (see `selfupdate::can_install`).
    Available { version: String, url: String, can_install: bool },
    Installing(Step),
    ReadyToRestart,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Downloading,
    Verifying,
    Installing,
}

#[derive(Clone)]
pub struct Checker {
    state: Arc<Mutex<State>>,
}

impl Default for Checker {
    fn default() -> Self {
        Self { state: Arc::new(Mutex::new(State::Idle)) }
    }
}

impl Checker {
    pub fn state(&self) -> State {
        self.state.lock().map(|s| s.clone()).unwrap_or(State::Idle)
    }

    fn set(&self, ctx: &eframe::egui::Context, s: State) {
        if let Ok(mut st) = self.state.lock() {
            *st = s;
        }
        ctx.request_repaint();
    }

    /// Downloads, checks and installs the release that `Available` names, in the background.
    pub fn install(&self, ctx: &eframe::egui::Context) {
        let tag = {
            let Ok(mut s) = self.state.lock() else { return };
            let State::Available { version, can_install: true, .. } = &*s else { return };
            let tag = format!("v{version}");
            *s = State::Installing(Step::Verifying);
            tag
        };
        let (me, ctx) = (self.clone(), ctx.clone());
        std::thread::spawn(move || {
            let step = |st: Step| me.set(&ctx, State::Installing(st));
            let next = match run_install(&tag, &step) {
                Ok(()) => State::ReadyToRestart,
                Err(e) => State::Failed(e),
            };
            me.set(&ctx, next);
        });
    }

    /// Starts the new version and closes this one.
    pub fn restart(&self, ctx: &eframe::egui::Context) {
        if let Ok((_, cmd)) = crate::selfupdate::target() {
            let _ = std::process::Command::new("sh").arg("-c").arg(cmd).spawn();
        }
        ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
    }

    /// Starts a check in the background; does nothing if one is already running.
    pub fn start(&self, ctx: &eframe::egui::Context) {
        {
            let Ok(mut s) = self.state.lock() else { return };
            if *s == State::Checking {
                return;
            }
            *s = State::Checking;
        }
        let state = self.state.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = fetch_latest().map(|(tag, url)| {
                if is_newer(&tag, env!("CARGO_PKG_VERSION")) {
                    State::Available { version: tag.trim_start_matches('v').to_string(), url, can_install: crate::selfupdate::can_install() }
                } else {
                    State::UpToDate
                }
            });
            if let Ok(mut s) = state.lock() {
                *s = result.unwrap_or_else(State::Failed);
            }
            ctx.request_repaint();
        });
    }
}

const RELEASES: &str = "https://github.com/tonihardianto/sshtup/releases/download";
const PACKAGE_CAP: u64 = 200 * 1024 * 1024;

fn fetch_text(url: &str) -> Result<String, String> {
    let agent = ureq::Agent::new_with_config(ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).http_status_as_error(false).build());
    let mut resp = agent.get(url).header("User-Agent", "sshtup-update").call().map_err(|_| "Could not reach GitHub. Check your connection.".to_string())?;
    if !resp.status().is_success() {
        return Err("This release has no signed checksums, so it was not installed.".into());
    }
    resp.body_mut().read_to_string().map_err(|_| "The answer from GitHub was unreadable.".to_string())
}

/// The whole update. Nothing on disk changes before the signature and the package hash have both been checked.
fn run_install(tag: &str, step: &dyn Fn(Step)) -> Result<(), String> {
    use crate::selfupdate as su;
    let base = format!("{RELEASES}/{tag}");
    let sums = fetch_text(&format!("{base}/SHA256SUMS.txt"))?;
    let sig = fetch_text(&format!("{base}/SHA256SUMS.txt.minisig"))?;
    su::verify_sums(&sums, &sig, tag, su::KEY)?;
    if !su::should_install(tag, env!("CARGO_PKG_VERSION")) {
        return Err("That release is not newer than this version, so it was not installed.".into());
    }
    let asset = su::asset_for(std::env::consts::OS, std::env::consts::ARCH, std::env::var_os("APPIMAGE").is_some()).ok_or("This install cannot replace itself.")?;
    let want = su::hash_for(&sums, asset).ok_or("The signed checksums do not list this package.")?;
    let (current, _) = su::target()?;
    let work = current.parent().ok_or("SSHTUP has no folder to install into.")?.join(".sshtup-update");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| format!("Could not prepare the update: {e}"))?;
    let res = (|| {
        step(Step::Downloading);
        let pkg = work.join(asset);
        su::download(&format!("{base}/{asset}"), &pkg, PACKAGE_CAP)?;
        step(Step::Verifying);
        if su::sha256_file(&pkg)? != want {
            return Err("The download does not match the signed checksum, so it was not installed.".to_string());
        }
        step(Step::Installing);
        let new = if cfg!(target_os = "macos") {
            let out = work.join("out");
            let ok = std::process::Command::new("ditto").arg("-x").arg("-k").arg(&pkg).arg(&out).status().is_ok_and(|s| s.success());
            if !ok || !out.join("SSHTUP.app").is_dir() {
                return Err("The update could not be unpacked.".to_string());
            }
            out.join("SSHTUP.app")
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&pkg, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
            }
            pkg
        };
        su::swap(&current, &new)
    })();
    let _ = std::fs::remove_dir_all(&work);
    res
}

fn fetch_latest() -> Result<(String, String), String> {
    let agent = ureq::Agent::new_with_config(ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(10))).http_status_as_error(false).build());
    let mut resp = agent
        .get(API_URL)
        .header("User-Agent", "sshtup-update-check")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|_| "Could not reach GitHub. Check your connection.".to_string())?;
    if resp.status().as_u16() == 404 {
        return Err("No release has been published yet.".into());
    }
    if !resp.status().is_success() {
        return Err(format!("GitHub answered with status {}.", resp.status().as_u16()));
    }
    let body = resp.body_mut().read_to_string().map_err(|_| "The answer from GitHub was unreadable.".to_string())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|_| "The answer from GitHub was unreadable.".to_string())?;
    let tag = v.get("tag_name").and_then(|t| t.as_str()).ok_or("The release has no version tag.")?.to_string();
    let url = v.get("html_url").and_then(|t| t.as_str()).unwrap_or("https://github.com/tonihardianto/sshtup/releases/latest").to_string();
    Ok((tag, url))
}

/// `1.2.3`, `v1.2.3` or `1.2.3-beta` as numbers; missing parts count as 0.
fn parse(v: &str) -> Option<[u64; 3]> {
    let core = v.trim().trim_start_matches(['v', 'V']).split(['-', '+']).next()?;
    let mut out = [0u64; 3];
    for (i, part) in core.split('.').enumerate() {
        if i >= 3 {
            break;
        }
        out[i] = part.parse().ok()?;
    }
    Some(out)
}

/// Whether `latest` is a higher version than `current`. An unreadable tag never counts as newer.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse(latest), parse(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_higher_version_is_newer() {
        assert!(is_newer("v0.3.0", "0.2.1"));
        assert!(is_newer("0.2.2", "0.2.1"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(is_newer("v0.10.0", "0.9.0"));
    }

    #[test]
    fn the_same_or_a_lower_version_is_not() {
        assert!(!is_newer("v0.2.1", "0.2.1"));
        assert!(!is_newer("0.2.0", "0.2.1"));
        assert!(!is_newer("0.1.9", "0.2.0"));
    }

    #[test]
    fn short_and_suffixed_tags_are_read() {
        assert!(is_newer("v1.1", "1.0.5"));
        assert!(is_newer("1.2.0-beta.1", "1.1.0"));
        assert!(!is_newer("nightly", "0.2.1"));
    }
}
