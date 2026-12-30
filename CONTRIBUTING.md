# Contributing

Rens uses Gitflow. `main` holds released code and `develop` holds the next release.
Both branches accept changes only through a pull request with passing tests on macOS,
Windows and Linux. Merge with a merge commit.

| Branch | Starts from | Merges into |
| --- | --- | --- |
| `feature/<name>` | `develop` | `develop` |
| `release/<version>` | `develop`, without commits of its own | `main` |
| `hotfix/<version>` | `main` | `main`, then `main` into `develop` |

## Feature

```sh
git switch develop && git pull
git switch -c feature/<name>
# commit the change
git push -u origin HEAD
gh pr create --base develop --fill
```

## Access to the cluster

- Read the cluster only through the [`kube`](https://kube.rs) library: lists, details, events,
  logs, metrics and permissions. A user without `kubectl` must see everything.
- Use `kubectl` only for `attach`, `debug`, `drain`, `exec` and `port-forward`.
  The list is `VERBS` in `crates/core/src/cli.rs`. Debug builds and tests stop on any other command.
- A port-forward goes through `kube` (`crates/core/src/forward.rs`). It uses `kubectl` only when the role
  of the user does not have the verb `get` for `pods/portforward`.
- New objects from a text and the server-side apply go through `kube` (`crates/core/src/apply.rs`).
  The user sees the changes of an existing object before Rens applies them.
- Other changes also go through `kube`, for example a save in the editor, a deletion or a scale.
  A deletion names the `uid` of the object, and a save in the editor names its version.
  So Rens does not delete or overwrite the work of somebody else.

## Release

The release branch has no commits of its own. `main` then gets no change that `develop` does
not have, so `develop` only moves forward to the release commit, without a merge.

1. Set the new workspace version in `Cargo.toml` in the last feature branch of the release.
   Run `cargo check` to update `Cargo.lock`. Commit both files and merge the branch into `develop`.
2. Wait until the checks of `develop` pass. Then make the release branch from it and open a pull
   request to `main`. Its text becomes the release notes. Write one line for each change, and say
   what is different for the user. End the line with links to its commits and their authors.
   A bare list of commits or merges says too little.

   ```sh
   git switch develop && git pull
   git push origin develop:refs/heads/release/0.2.0
   gh pr create --base main --head release/0.2.0 --title "Release 0.2.0" --body "- A long annotation takes one line. A click opens it. ([04aaf8a](https://github.com/rvvg/rens/commit/04aaf8a) by @rvvg)"
   ```

   If the release needs a fix, merge the fix into `develop` and push `develop` to the release branch again.

3. Merge the pull request. GitHub Actions then tests `main` and builds the packages once. If all of
   that passes, it makes the tag `v0.2.0` and publishes the release with SHA-256 checksums.
   Do not push the tag yourself.

   If a build fails, there is no tag and no release. Fix the problem in `develop` and open the pull
   request again with the same version.

4. Move `develop` to the release commit. Only an administrator can push to `develop`, and only a
   commit with passing tests.

   ```sh
   git fetch origin
   git push origin origin/main:refs/heads/develop
   ```

   If `develop` has newer work, Git rejects the push. Do not force it: the next release brings
   `develop` up to date.

## Hotfix

1. Create the branch from `main`, for example `hotfix/0.2.1`. Commit the fix and the new version.
2. Open a pull request to `main` and merge it, as for a release.
3. Bring the hotfix into `develop`.

   ```sh
   gh pr create --base develop --head main --title "Merge 0.2.1 into develop" --body ""
   ```

   If this pull request has conflicts, create a branch from `develop`, merge `main` into
   it, and open the pull request from that branch.

## Homebrew

See [Publishing Rens on Homebrew](docs/homebrew.md) for the first publication,
automatic updates and the requirements for the official cask repository.

## macOS signature

All releases have the signature of one self-signed certificate, `assets/app/signing.crt`.
With the same signature, macOS sees a new version as the same app. Apple does not notarize Rens.

- The secrets `MACOS_CERTIFICATE` and `MACOS_CERTIFICATE_PASSWORD` hold the key. A release
  without them fails. Other builds then get an ad hoc signature.
- GitHub does not show the secrets again, so the owner must keep a copy of the key.
- A new key makes the next version a new app for macOS. Replace `assets/app/signing.crt` and
  the secrets, and put the new SHA-1 in `scripts/install-macos.sh`.
