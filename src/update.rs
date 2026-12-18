//! "Check for updates": asks GitHub for the latest release and compares its version with this build's.
//! Runs once when the app starts and when the user presses the button; nothing is sent besides a plain GET.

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
            use crate::selfupdate as su;
            let step = |st: Step| me.set(&ctx, State::Installing(st));
            let next = match su::target().and_then(|(current, _)| run_install(RELEASES, &tag, su::KEY, &current, env!("CARGO_PKG_VERSION"), &step)) {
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
            // demo: SSHTUP_DEMO_UPDATE=9.9.9 pretends that release exists
            let latest = match std::env::var("SSHTUP_DEMO_UPDATE") { Ok(v) => Ok((format!("v{v}"), "https://github.com/tonihardianto/sshtup/releases".to_string())), Err(_) => fetch_latest() };
            let result = latest.map(|(tag, url)| {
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
/// `releases` is where the release files live, `key` the public key they must be signed with, `current` the app to
/// replace and `running` the version that is running now.
fn run_install(releases: &str, tag: &str, key: &str, current: &std::path::Path, running: &str, step: &dyn Fn(Step)) -> Result<(), String> {
    use crate::selfupdate as su;
    let base = format!("{releases}/{tag}");
    let sums = fetch_text(&format!("{base}/SHA256SUMS.txt"))?;
    let sig = fetch_text(&format!("{base}/SHA256SUMS.txt.minisig"))?;
    su::verify_sums(&sums, &sig, tag, key)?;
    if !su::should_install(tag, running) {
        return Err("That release is not newer than this version, so it was not installed.".into());
    }
    let asset = su::asset_for(std::env::consts::OS, std::env::consts::ARCH, std::env::var_os("APPIMAGE").is_some()).ok_or("This install cannot replace itself.")?;
    let want = su::hash_for(&sums, asset).ok_or("The signed checksums do not list this package.")?;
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
        su::swap(current, &new)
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

    /// A tiny HTTP server for the release files: path -> body. Serves until the test ends.
    #[cfg(target_os = "macos")]
    fn serve_release(files: std::collections::HashMap<String, Vec<u8>>) -> String {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(mut c) = c else { continue };
                let mut req = [0u8; 2048];
                let n = c.read(&mut req).unwrap_or(0);
                let line = String::from_utf8_lossy(&req[..n]).lines().next().unwrap_or("").to_string();
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                match files.get(&path) {
                    Some(b) => {
                        let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len());
                        let _ = c.write_all(b);
                    }
                    None => {
                        let _ = write!(c, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            }
        });
        format!("http://{addr}")
    }

    /// A release at `v9.9.0` on a local server, signed with a fresh key. `tamper` changes the zip after it was signed for.
    /// Returns (base url, public key, the app to be replaced, its temp dir).
    #[cfg(target_os = "macos")]
    fn local_release(tamper: bool, comment: &str) -> (String, String, std::path::PathBuf, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mk = |root: &std::path::Path, marker: &str| {
            let app = root.join("SSHTUP.app/Contents/MacOS");
            std::fs::create_dir_all(&app).unwrap();
            std::fs::write(app.join("sshtup"), marker).unwrap();
        };
        let src = dir.path().join("src");
        mk(&src, "NEW");
        let asset = crate::selfupdate::asset_for(std::env::consts::OS, std::env::consts::ARCH, false).unwrap();
        let zip = dir.path().join(asset);
        assert!(std::process::Command::new("ditto").args(["-c", "-k", "--keepParent"]).arg(src.join("SSHTUP.app")).arg(&zip).status().unwrap().success());
        let mut bytes = std::fs::read(&zip).unwrap();
        let sums = format!("{}  {asset}\n", crate::selfupdate::sha256_file(&zip).unwrap());
        if tamper {
            *bytes.last_mut().unwrap() ^= 1;
        }
        let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let sig = minisign::sign(Some(&kp.pk), &kp.sk, sums.as_bytes(), Some(comment), None).unwrap().to_string();
        let mut files = std::collections::HashMap::new();
        files.insert("/v9.9.0/SHA256SUMS.txt".to_string(), sums.into_bytes());
        files.insert("/v9.9.0/SHA256SUMS.txt.minisig".to_string(), sig.into_bytes());
        files.insert(format!("/v9.9.0/{asset}"), bytes);
        let installed = dir.path().join("Applications");
        mk(&installed, "OLD");
        (serve_release(files), kp.pk.to_box().unwrap().to_string(), installed.join("SSHTUP.app"), dir)
    }

    #[cfg(target_os = "macos")]
    fn installed_marker(app: &std::path::Path) -> String {
        std::fs::read_to_string(app.join("Contents/MacOS/sshtup")).unwrap()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_signed_release_replaces_the_app() {
        let (base, key, app, dir) = local_release(false, "sshtup v9.9.0");
        run_install(&base, "v9.9.0", &key, &app, "0.6.0", &|_| {}).unwrap();
        assert_eq!(installed_marker(&app), "NEW");
        let left: Vec<_> = std::fs::read_dir(dir.path().join("Applications")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("SSHTUP.app")], "no work folder or .old left behind");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_tampered_package_leaves_the_app_alone() {
        let (base, key, app, _dir) = local_release(true, "sshtup v9.9.0");
        let err = run_install(&base, "v9.9.0", &key, &app, "0.6.0", &|_| {}).unwrap_err();
        assert!(err.contains("signed checksum"), "{err}");
        assert_eq!(installed_marker(&app), "OLD");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_signature_made_for_another_version_leaves_the_app_alone() {
        let (base, key, app, _dir) = local_release(false, "sshtup v9.8.0");
        assert!(run_install(&base, "v9.9.0", &key, &app, "0.6.0", &|_| {}).is_err());
        assert_eq!(installed_marker(&app), "OLD");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_release_that_is_not_newer_is_not_installed() {
        let (base, key, app, _dir) = local_release(false, "sshtup v9.9.0");
        let err = run_install(&base, "v9.9.0", &key, &app, "9.9.0", &|_| {}).unwrap_err();
        assert!(err.contains("not newer"), "{err}");
        assert_eq!(installed_marker(&app), "OLD");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_wrong_key_leaves_the_app_alone() {
        let (base, _key, app, _dir) = local_release(false, "sshtup v9.9.0");
        let other = minisign::KeyPair::generate_unencrypted_keypair().unwrap().pk.to_box().unwrap().to_string();
        assert!(run_install(&base, "v9.9.0", &other, &app, "0.6.0", &|_| {}).is_err());
        assert_eq!(installed_marker(&app), "OLD");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn steps_are_reported_in_order() {
        let (base, key, app, _dir) = local_release(false, "sshtup v9.9.0");
        let seen = std::sync::Mutex::new(vec![]);
        run_install(&base, "v9.9.0", &key, &app, "0.6.0", &|s| seen.lock().unwrap().push(s)).unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![Step::Downloading, Step::Verifying, Step::Installing]);
    }
}
