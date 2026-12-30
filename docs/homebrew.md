# Publishing Rens on Homebrew

Rens ships as a native macOS app in a DMG for Apple Silicon.
[Homebrew packages this as a cask](https://docs.brew.sh/Adding-Software-to-Homebrew).
The [published cask](https://github.com/rvvg/homebrew-tap/blob/main/Casks/rens.rb)
installs the same app as the GitHub release. The tap is already live.
For routine releases, see [automatic updates](#automatic-updates).

## Publish the tap once

Use Git, Bash and GitHub CLI signed in with permission to create a public repository
under `rvvg` and push a workflow. Check the Git author name and email in this checkout.
From the root of Rens, run the following command for a local preview.

```sh
scripts/publish-homebrew.sh
```

The script prints the location of a new temporary Git repository. Inspect its
`git show` output. It includes the cask, updater, workflow, README and license.
The script checks the latest stable release so the initial version can be newer
than the copy in this source tree.

To create [the third-party tap](https://docs.brew.sh/How-to-Create-and-Maintain-a-Tap)
and push the initial commit, run this once.

```sh
scripts/publish-homebrew.sh --publish
```

This creates `rvvg/homebrew-tap`. If GitHub creates the repository but rejects
the push, resolve the reported error and run `git push -u origin main` from the
temporary repository printed by that run.

On a Mac with Apple Silicon and no existing Rens installation, check the published tap.

```sh
brew install --cask rvvg/tap/rens
brew style --cask rvvg/tap/rens
brew audit --cask rvvg/tap/rens
brew livecheck --cask rvvg/tap/rens
brew uninstall --cask rvvg/tap/rens
```

## Automatic updates

The tap runs [Update Rens](https://github.com/rvvg/homebrew-tap/actions/workflows/update.yml)
every six hours and on manual request. A manual run also verifies the current DMG
against the published checksum and the cask. GitHub Actions
needs permission to push to the tap's default branch with its built-in token.
The workflow reads public releases of Rens. It needs no signing keys or access
to write to the Rens repository.

```sh
gh workflow run update.yml --repo rvvg/homebrew-tap
```

The updater expects a tag like `v0.2.4`, a file named `Rens-0.2.4-macos-arm64.dmg`
and a matching entry in `SHA256SUMS`. It refuses downgrades and leaves published
versions unchanged. To change the cask layout or update logic, edit the live tap
and keep the bootstrap files in `homebrew/` in sync.

## Official Homebrew catalog

Before submitting to `Homebrew/homebrew-cask`, check the current
[Gatekeeper requirements](https://docs.brew.sh/Acceptable-Casks) and
[package acceptance policy](https://docs.brew.sh/Package-Acceptance-Policy).
The self-signed 0.2.4 release fails Gatekeeper. A future release needs a
Developer ID signature and Apple notarization. Update the certificate check in
the installer and release workflow as part of that change.

The upstream repository normally needs to be at least 30 days old. For a submission
by its owner, the usual thresholds are 90 forks, 90 watchers or 225 stars.
Check for previous Rens pull requests and follow the
[Homebrew contribution guide](https://docs.brew.sh/How-To-Open-a-Homebrew-Pull-Request).
Copy the current tap cask into `Casks/r/rens.rb` in the official checkout.
Use a clean test Mac without the third-party tap to avoid a name conflict.

```sh
HOMEBREW_NO_INSTALL_FROM_API=1 brew install --cask rens
brew uninstall --cask rens
brew style --cask rens
brew audit --new --cask rens
brew livecheck --cask rens
brew lgtm --online
```

Review the code and results before submitting. Use the commit title
`rens <version> (new cask)` and complete the PR template. A human contributor
must answer review comments directly.
