#!/bin/bash
# Run in the tap. Only advance to a stable release with a verified macOS image.
set -euo pipefail
cd "$(dirname "$0")"
cask=Casks/rens.rb
repo=rvvg/rens
tag=$(gh api "repos/$repo/releases/latest" --jq .tag_name)
if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
	echo "Expected a release tag like v0.2.4, got $tag" >&2
	exit 1
fi
version=${tag#v}
current=$(sed -n 's/^  version "\(.*\)"$/\1/p' "$cask")
if [[ ! "$current" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
	echo "Cannot read the current version from $cask" >&2
	exit 1
fi
if [[ "$version" == "$current" && "${GITHUB_EVENT_NAME:-}" == schedule ]]; then
	echo "Rens $version is current"
	exit 0
fi
if [[ $(printf '%s\n' "$current" "$version" | sort -V | tail -1) != "$version" ]]; then
	echo "Refusing to downgrade Rens from $current to $version" >&2
	exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
dmg=Rens-$version-macos-arm64.dmg
gh release download "$tag" --repo "$repo" --dir "$work" --pattern "$dmg" --pattern SHA256SUMS
sum=$(awk -v file="$dmg" '$2 == file { print $1 }' "$work/SHA256SUMS")
if [[ ! "$sum" =~ ^[0-9a-f]{64}$ ]] || [[ $(shasum -a 256 "$work/$dmg" | cut -d' ' -f1) != "$sum" ]]; then
	echo "Missing or incorrect SHA-256 for $dmg" >&2
	exit 1
fi
if [[ "$version" == "$current" ]]; then
	if ! grep -Fxq "  sha256 \"$sum\"" "$cask"; then
		echo "The checksum for Rens $version changed. Check the release before updating the cask." >&2
		exit 1
	fi
	echo "Verified Rens $version against SHA256SUMS and the cask"
	exit 0
fi

sed -e "s/^  version .*/  version \"$version\"/" \
    -e "s/^  sha256 .*/  sha256 \"$sum\"/" "$cask" > "$work/rens.rb"
grep -Fxq "  sha256 \"$sum\"" "$work/rens.rb"
cp "$work/rens.rb" "$cask"
echo "Updated Rens to $version"
