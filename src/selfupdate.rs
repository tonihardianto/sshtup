//! The safe parts of installing an update: checking what was downloaded against a signature we can trust.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// The public key whose private half signs the release checksums (see RELEASING.md).
pub const KEY: &str = include_str!("update_key.pub");

/// Checks that `sums` (the release's `SHA256SUMS.txt`) was signed with `key` for exactly this release `tag`
/// (like `v0.7.0`). The signed comment names the version, so a signature cannot be moved to another release.
pub fn verify_sums(sums: &str, sig: &str, tag: &str, key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() || key == "PLACEHOLDER" {
        return Err("This build has no update key, so updates are not signed yet. Download the new version from the release page.".into());
    }
    let pk = minisign_verify::PublicKey::decode(key).map_err(|_| "The built-in update key is unreadable.".to_string())?;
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
}
