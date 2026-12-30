#!/bin/sh
# Prepare a new tap for inspection. Only --publish creates a public repository.
set -eu
case "${1:-}" in
	''|--publish) ;;
	*) echo "Usage: $0 [--publish]" >&2; exit 1 ;;
esac
cd "$(dirname "$0")/.."
if ! name=$(git config user.name) || ! email=$(git config user.email); then
	echo "Set git user.name and user.email for the initial tap commit." >&2
	exit 1
fi
tap=$(mktemp -d "${TMPDIR:-/tmp}/rens-tap.XXXXXX")
echo "Preparing the tap in $tap"
mkdir -p "$tap/Casks" "$tap/.github/workflows"
cp homebrew/Casks/rens.rb "$tap/Casks/"
cp homebrew/.github/workflows/update.yml "$tap/.github/workflows/"
cp homebrew/README.md homebrew/update.sh LICENSE "$tap/"
cd "$tap"
./update.sh
git init -q -b main
git add Casks/rens.rb .github/workflows/update.yml README.md update.sh LICENSE
git -c user.name="$name" -c user.email="$email" commit -m "Add the Rens cask for Apple Silicon"
if [ "${1:-}" = --publish ]; then
	gh repo create rvvg/homebrew-tap --public --source . --remote origin --push \
		--description "Homebrew tap for Rens" --homepage https://github.com/rvvg/rens
fi
