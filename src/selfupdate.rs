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
}
