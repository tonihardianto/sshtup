//! The safe parts of installing an update: checking what was downloaded against a signature we can trust.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// The public key whose private half signs the release checksums (see RELEASING.md).
pub const KEY: &str = include_str!("update_key.pub");

/// Whether `key` is a real key and not the placeholder that stands in until the maintainer adds one.
pub fn key_usable(key: &str) -> bool {
    let k = key.trim();
    !k.is_empty() && k != "PLACEHOLDER"
}

/// Checks that `sums` (the release's `SHA256SUMS.txt`) was signed with `key` for exactly this release `tag`
/// (like `v0.7.0`). The signed comment names the version, so a signature cannot be moved to another release.
pub fn verify_sums(sums: &str, sig: &str, tag: &str, key: &str) -> Result<(), String> {
    if !key_usable(key) {
        return Err("This build has no update key, so updates are not signed yet. Download the new version from the release page.".into());
    }
    let pk = minisign_verify::PublicKey::decode(key.trim()).map_err(|_| "The built-in update key is unreadable.".to_string())?;
    let sig = minisign_verify::Signature::decode(sig).map_err(|_| "The release signature is unreadable.".to_string())?;
    pk.verify(sums.as_bytes(), &sig, false).map_err(|_| "The release signature does not match. The update was not installed.".to_string())?;
    if sig.trusted_comment() != format!("sshtup {tag}") {
        return Err("The signature belongs to another version. The update was not installed.".into());
    }
    Ok(())
}

/// The hash on the line for `file` in `sha256sum` output (`<hash>  <file>` or `<hash> *<file>`).
pub fn hash_for(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, name) = l.split_once(char::is_whitespace)?;
        (name.trim_start().trim_start_matches('*') == file).then(|| hash.to_string())
    })
}

/// SHA-256 of a file, lowercase hex.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("Could not read the download: {e}"))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("Could not read the download: {e}"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The release file for this platform, if the app can replace itself here. `appimage` is whether the app runs
/// from an AppImage (a plain Linux install cannot be replaced without root).
pub fn asset_for(os: &str, arch: &str, appimage: bool) -> Option<&'static str> {
    match (os, arch, appimage) {
        ("macos", "aarch64", _) => Some("sshtup-macos-arm64.zip"),
        ("macos", "x86_64", _) => Some("sshtup-macos-x86_64.zip"),
        ("linux", "x86_64", true) => Some("sshtup-linux-x86_64.AppImage"),
        _ => None,
    }
}

/// The `.app` that holds the running executable, if it is somewhere the app can be replaced.
pub fn bundle_of(exe: &Path) -> Result<std::path::PathBuf, String> {
    const MOVE_IT: &str = "Move SSHTUP to the Applications folder and open it from there, then try again.";
    if exe.to_string_lossy().contains("AppTranslocation") {
        return Err(format!("SSHTUP is running from a temporary location. {MOVE_IT}"));
    }
    let bundle = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).ok_or("SSHTUP is not running from an app bundle, so it cannot replace itself.")?;
    let parent = bundle.parent().ok_or("SSHTUP is not running from an app bundle, so it cannot replace itself.")?;
    let probe = parent.join(format!(".sshtup-write-test-{}", std::process::id()));
    std::fs::File::create(&probe).map_err(|_| format!("SSHTUP cannot write to its own folder. {MOVE_IT}"))?;
    let _ = std::fs::remove_file(&probe);
    Ok(bundle.to_path_buf())
}

fn remove_any(p: &Path) {
    if p.is_dir() {
        let _ = std::fs::remove_dir_all(p);
    } else {
        let _ = std::fs::remove_file(p);
    }
}

/// Puts the finished `new` (a bundle or a single file, in the same folder) in the place of `current`.
/// The old one is kept as `<current>.old` until the new one is in place, and put back if that fails.
pub fn swap(current: &Path, new: &Path) -> Result<(), String> {
    if !new.exists() {
        return Err("The downloaded update is missing.".into());
    }
    let mut old = current.as_os_str().to_owned();
    old.push(".old");
    let old = std::path::PathBuf::from(old);
    remove_any(&old);
    std::fs::rename(current, &old).map_err(|e| format!("Could not move the old version aside: {e}"))?;
    if let Err(e) = std::fs::rename(new, current) {
        let _ = std::fs::rename(&old, current);
        return Err(format!("Could not put the new version in place: {e}"));
    }
    remove_any(&old);
    Ok(())
}

/// Whether `tag` is a higher version than the running build. An older signed release must never be installed.
pub fn should_install(tag: &str, current: &str) -> bool {
    crate::update::is_newer(tag, current)
}

/// `s` as one word for `sh -c`.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Saves `url` to `dest`. Gives up above `cap` bytes or when the connection stalls; nothing is left behind on an error.
pub fn download(url: &str, dest: &Path, cap: u64) -> Result<(), String> {
    let res = (|| {
        let agent = ureq::Agent::new_with_config(ureq::Agent::config_builder().timeout_global(None).timeout_recv_body(Some(std::time::Duration::from_secs(30))).timeout_connect(Some(std::time::Duration::from_secs(15))).http_status_as_error(false).build());
        let mut resp = agent.get(url).header("User-Agent", "sshtup-update").call().map_err(|_| "Could not reach GitHub. Check your connection.".to_string())?;
        if !resp.status().is_success() {
            return Err(format!("GitHub answered with status {}.", resp.status().as_u16()));
        }
        let mut out = std::fs::File::create(dest).map_err(|e| format!("Could not save the download: {e}"))?;
        let n = std::io::copy(&mut resp.body_mut().as_reader().take(cap + 1), &mut out).map_err(|_| "The download was interrupted.".to_string())?;
        if n > cap {
            return Err("The download is larger than expected, so it was stopped.".into());
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    res
}

/// Whether this install can replace itself: a known file for this platform, and a place that may be written.
pub fn can_install() -> bool {
    let appimage = std::env::var_os("APPIMAGE").is_some();
    if !key_usable(KEY) || asset_for(std::env::consts::OS, std::env::consts::ARCH, appimage).is_none() {
        return false;
    }
    if cfg!(target_os = "macos") {
        std::env::current_exe().ok().is_some_and(|e| bundle_of(&e).is_ok())
    } else {
        true
    }
}

/// What is replaced, and the shell command that starts it again.
pub fn target() -> Result<(std::path::PathBuf, String), String> {
    if cfg!(target_os = "macos") {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let b = bundle_of(&exe)?;
        let cmd = format!("sleep 1; open -n {}", sh_quote(&b.to_string_lossy()));
        Ok((b, cmd))
    } else {
        let p = std::path::PathBuf::from(std::env::var_os("APPIMAGE").ok_or("This install cannot replace itself.")?);
        let cmd = format!("sleep 1; {}", sh_quote(&p.to_string_lossy()));
        Ok((p, cmd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh key pair, and a signature of `sums` made with it. Returns (public key text, signature text).
    fn sign(sums: &str, comment: &str) -> (String, String) {
        let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let sig = minisign::sign(Some(&kp.pk), &kp.sk, sums.as_bytes(), Some(comment), None).unwrap();
        (kp.pk.to_box().unwrap().to_string(), sig.to_string())
    }

    const SUMS: &str = "aaaa  sshtup-macos-arm64.zip\nbbbb *sshtup-linux-x86_64.AppImage\n";

    #[test]
    fn good_signature_passes() {
        let (pk, sig) = sign(SUMS, "sshtup v0.7.0");
        assert_eq!(verify_sums(SUMS, &sig, "v0.7.0", &pk), Ok(()));
    }

    #[test]
    fn tampered_sums_are_rejected() {
        let (pk, sig) = sign(SUMS, "sshtup v0.7.0");
        let bad = SUMS.replace("aaaa", "aaab");
        assert!(verify_sums(&bad, &sig, "v0.7.0", &pk).is_err());
    }

    #[test]
    fn wrong_key_is_rejected() {
        let (_, sig) = sign(SUMS, "sshtup v0.7.0");
        let (other_pk, _) = sign(SUMS, "sshtup v0.7.0");
        assert!(verify_sums(SUMS, &sig, "v0.7.0", &other_pk).is_err());
    }

    #[test]
    fn signature_for_another_version_is_rejected() {
        let (pk, sig) = sign(SUMS, "sshtup v0.6.0");
        let err = verify_sums(SUMS, &sig, "v0.7.0", &pk).unwrap_err();
        assert!(err.contains("another version"), "{err}");
    }

    #[test]
    fn placeholder_key_is_refused() {
        let (_, sig) = sign(SUMS, "sshtup v0.7.0");
        let err = verify_sums(SUMS, &sig, "v0.7.0", "PLACEHOLDER\n").unwrap_err();
        assert!(err.contains("not signed"), "{err}");
    }

    #[test]
    fn the_built_in_key_is_a_readable_minisign_key() {
        // either the placeholder (no key yet) or a key that really parses; a half-pasted key must not slip through
        if key_usable(KEY) {
            assert!(minisign_verify::PublicKey::decode(KEY.trim()).is_ok());
        }
    }

    #[test]
    fn only_a_real_key_is_usable() {
        assert!(!key_usable("PLACEHOLDER\n"));
        assert!(!key_usable("  "));
        assert!(key_usable("untrusted comment: minisign public key 1\nRWQ...\n"));
    }

    #[test]
    fn hash_for_finds_the_line() {
        assert_eq!(hash_for(SUMS, "sshtup-macos-arm64.zip").as_deref(), Some("aaaa"));
        assert_eq!(hash_for(SUMS, "sshtup-linux-x86_64.AppImage").as_deref(), Some("bbbb"));
        assert_eq!(hash_for(SUMS, "missing"), None);
    }

    #[test]
    fn sha256_file_matches_known_value() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("abc");
        std::fs::write(&f, "abc").unwrap();
        assert_eq!(sha256_file(&f).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn asset_names_per_platform() {
        assert_eq!(asset_for("macos", "aarch64", false), Some("sshtup-macos-arm64.zip"));
        assert_eq!(asset_for("macos", "x86_64", false), Some("sshtup-macos-x86_64.zip"));
        assert_eq!(asset_for("linux", "x86_64", true), Some("sshtup-linux-x86_64.AppImage"));
        assert_eq!(asset_for("linux", "x86_64", false), None);
        assert_eq!(asset_for("windows", "x86_64", false), None);
    }

    #[test]
    fn bundle_is_found_from_the_exe() {
        let dir = tempfile::tempdir().unwrap();
        let macos = dir.path().join("SSHTUP.app/Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        assert_eq!(bundle_of(&macos.join("sshtup")).unwrap(), dir.path().join("SSHTUP.app"));
    }

    #[test]
    fn a_bare_binary_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(bundle_of(&dir.path().join("sshtup")).is_err());
    }

    #[test]
    fn translocated_app_is_refused() {
        let err = bundle_of(Path::new("/private/var/folders/x/AppTranslocation/ABC/d/SSHTUP.app/Contents/MacOS/sshtup")).unwrap_err();
        assert!(err.contains("Applications"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn read_only_folder_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let macos = dir.path().join("SSHTUP.app/Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let res = bundle_of(&macos.join("sshtup"));
        // root can write anywhere, so only check the refusal when the folder really is read-only for us
        let read_only = std::fs::File::create(dir.path().join("probe")).is_err();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        if read_only {
            assert!(res.unwrap_err().contains("Applications"));
        }
    }

    fn dir_with(path: &Path, marker: &str) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("marker"), marker).unwrap();
    }

    #[test]
    fn swap_replaces_and_cleans_up() {
        let d = tempfile::tempdir().unwrap();
        let (cur, new) = (d.path().join("SSHTUP.app"), d.path().join(".new.app"));
        dir_with(&cur, "old");
        dir_with(&new, "new");
        swap(&cur, &new).unwrap();
        assert_eq!(std::fs::read_to_string(cur.join("marker")).unwrap(), "new");
        assert!(!new.exists());
        assert!(!d.path().join("SSHTUP.app.old").exists());
    }

    #[test]
    fn swap_keeps_the_old_one_when_the_new_one_is_missing() {
        let d = tempfile::tempdir().unwrap();
        let cur = d.path().join("SSHTUP.app");
        dir_with(&cur, "old");
        assert!(swap(&cur, &d.path().join("nope.app")).is_err());
        assert_eq!(std::fs::read_to_string(cur.join("marker")).unwrap(), "old");
    }

    #[test]
    fn swap_works_for_a_single_file() {
        let d = tempfile::tempdir().unwrap();
        let (cur, new) = (d.path().join("sshtup.AppImage"), d.path().join(".new"));
        std::fs::write(&cur, "old").unwrap();
        std::fs::write(&new, "new").unwrap();
        swap(&cur, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&cur).unwrap(), "new");
        assert!(!d.path().join("sshtup.AppImage.old").exists());
    }

    #[test]
    fn a_leftover_from_a_crashed_update_does_not_block_the_next_one() {
        let d = tempfile::tempdir().unwrap();
        let (cur, new) = (d.path().join("SSHTUP.app"), d.path().join(".new.app"));
        dir_with(&cur, "old");
        dir_with(&new, "new");
        dir_with(&d.path().join("SSHTUP.app.old"), "stale");
        swap(&cur, &new).unwrap();
        assert_eq!(std::fs::read_to_string(cur.join("marker")).unwrap(), "new");
    }

    /// Serves `body` once on a local port and returns the address.
    fn serve(body: Vec<u8>) -> String {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut c, _)) = l.accept() {
                let mut req = [0u8; 1024];
                let _ = c.read(&mut req);
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = c.write_all(&body);
            }
        });
        format!("http://{addr}/f")
    }

    #[test]
    fn download_writes_the_whole_body() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("f");
        download(&serve(b"hello".to_vec()), &dest, 1024).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
    }

    #[test]
    fn download_aborts_above_the_cap_and_leaves_nothing() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("f");
        assert!(download(&serve(vec![7u8; 2048]), &dest, 1024).is_err());
        assert!(!dest.exists());
    }

    #[test]
    fn an_older_or_equal_release_is_not_installed() {
        assert!(should_install("v0.7.0", "0.6.0"));
        assert!(!should_install("v0.6.0", "0.6.0"));
        assert!(!should_install("v0.5.0", "0.6.0"));
        assert!(!should_install("nightly", "0.6.0"));
    }

    #[test]
    fn shell_quoting_survives_quotes() {
        assert_eq!(sh_quote("/Applications/SSHTUP.app"), "'/Applications/SSHTUP.app'");
        assert_eq!(sh_quote("/a b/it's.app"), "'/a b/it'\\''s.app'");
    }
}
