# Rens for Homebrew

[Rens](https://github.com/rvvg/rens) is a desktop client for Kubernetes.
This tap installs the macOS release for Apple Silicon.

## Install

If you installed Rens by hand, quit it and move the old app out of Applications first.
Your settings stay in `~/Library/Application Support/Rens`.

```sh
brew install --cask rvvg/tap/rens
```

The current release is self-signed. Apple has not notarized it.
Gatekeeper may block the first launch after installation or an upgrade.
Homebrew checks the SHA-256 of the DMG and leaves macOS security settings in place.

## Update or remove

Quit Rens first. Closing the app stops its terminals and port forwards.

```sh
brew update
brew upgrade --cask rvvg/tap/rens
```

To remove the app and keep your settings, run `brew uninstall --cask rvvg/tap/rens`.
To also remove its local data, preferences and login agent, use
`brew uninstall --cask --zap rvvg/tap/rens` instead. Neither command removes `~/.kube`.

## Maintaining the tap

The **Update Rens** workflow checks GitHub Releases every six hours. To pick up
a new release immediately, run it manually from Actions. It verifies the DMG
against the release's `SHA256SUMS` before committing a new version and checksum.
A manual run also verifies the DMG when the version is already current.
To review the change locally, run `./update.sh` with GitHub CLI installed and signed in,
then inspect `git diff`.
