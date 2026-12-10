# Releasing SSHTUP

1. Bump `version` in `Cargo.toml`, move the "Unreleased" part of `CHANGELOG.md` under the new version, open a PR and merge it.
2. Tag the merge commit and push the tag: `git tag -a vX.Y.Z <commit> -m "Release X.Y.Z" && git push origin vX.Y.Z`.
   The `release` workflow builds every package, signs the checksums and publishes the GitHub release.
   If a job is cancelled because no runner was free (it happens with macOS), re-run the failed jobs.

## Update signing

The app's **Download and install** button only installs a release whose `SHA256SUMS.txt` is signed with the key
whose public half is in `src/update_key.pub`. The signed comment names the version (`sshtup vX.Y.Z`), so a signature
cannot be moved to another release.

### One-time setup

```sh
minisign -G -W -p src/update_key.pub -s ~/sshtup-update.key
```

- Commit `src/update_key.pub`. Until then it holds `PLACEHOLDER` and the app refuses to install anything.
- Add the **contents** of `~/sshtup-update.key` as the repository secret `MINISIGN_KEY` (Settings > Secrets and
  variables > Actions). Keep a copy of the key file in a password manager, then delete it from disk.
- `-W` makes a key without a password: the CI job has no way to type one, and the secret is the only copy anyway. The
  trade-off is that whoever can read the repository secret, or your backup, can sign releases.

### If the key is lost or leaked

Generate a new pair, put the new public key in `src/update_key.pub` and the new key in `MINISIGN_KEY`, and release.
People on older versions cannot update themselves any more (their app only trusts the old key): they install the new
version once by hand from the release page, and update by themselves after that.

### The first version with the updater

Versions before the one that introduced the updater have no button. Install that version by hand once.

### Where it works

macOS (the `.app`, installed anywhere the user can write, not straight from the `.dmg`) and the Linux AppImage.
Windows, `.deb` and `.tar.gz` installs keep the link to the release page.
After an update macOS asks for the login password once so SSHTUP can read its saved vault key again; answering
"Always Allow" is enough, and "Deny" just makes SSHTUP ask for the master password.
