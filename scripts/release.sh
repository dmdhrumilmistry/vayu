#!/usr/bin/env bash
# Sets up the Android signing key once, then publishes a release. Run it on your
# own computer.
#
#   scripts/release.sh                set up what is missing, then release the
#                                     version in Cargo.toml from origin/main
#   scripts/release.sh --setup-only   only set up the signing key
#
# Needs git, a JDK (keytool) and the GitHub CLI, logged in as a repository admin.
#
# The key and its random password are kept in ~/.vayu-release (or
# $VAYU_RELEASE_DIR) and stored as repository secrets. Neither is printed or put
# on a command line. Back that directory up: without it you cannot ship updates.
set -euo pipefail
umask 077

setup_only=false
case "${1:-}" in
  "") ;;
  --setup-only) setup_only=true ;;
  -h | --help) sed -n '2,13s/^# \{0,1\}//p' "$0"; exit 0 ;;
  *) echo "Unknown option: $1 (see --help)" >&2; exit 1 ;;
esac

cd "$(dirname "$0")/.."
for tool in git gh keytool; do
  command -v "$tool" > /dev/null || { echo "$tool is not installed" >&2; exit 1; }
done
repo="${VAYU_REPO:-$(gh repo view --json nameWithOwner -q .nameWithOwner)}"
dir="${VAYU_RELEASE_DIR:-$HOME/.vayu-release}"

secrets="$(gh secret list --repo "$repo" | cut -f1)"
if [ -f "$dir/release.keystore" ] && [ -f "$dir/release.password" ]; then
  echo "Using the signing key in $dir"
  store=true
elif grep -qx ANDROID_KEYSTORE_BASE64 <<< "$secrets"; then
  echo "$repo already has a signing key, so it is left as it is."
  store=false
else
  signed="$(gh api --paginate "repos/$repo/releases?per_page=100" \
    --jq '.[] | select(any(.assets[]; .name == "vayu-android-arm64.apk")) | .tag_name')"
  if [ -n "$signed" ]; then
    echo "A release already has an APK, so a new key would break updates. Put the key that signed it in $dir: see 'Android signing key' in README.md." >&2
    exit 1
  fi
  mkdir -p "$dir"
  od -An -N24 -tx1 /dev/urandom | tr -d ' \n' > "$dir/release.password"
  rm -f "$dir/new.keystore"
  keytool -genkeypair -keystore "$dir/new.keystore" -storetype PKCS12 \
    -storepass:file "$dir/release.password" -alias vayu \
    -keyalg RSA -keysize 4096 -validity 10000 -dname CN=vayu
  mv "$dir/new.keystore" "$dir/release.keystore"
  echo "Made a new signing key in $dir. Back it up."
  store=true
fi
if [ "$store" = true ]; then
  # Checked first, so a wrong password never reaches the repository.
  keytool -list -keystore "$dir/release.keystore" -storepass:file "$dir/release.password" > /dev/null
  base64 < "$dir/release.keystore" | tr -d '\n' | gh secret set ANDROID_KEYSTORE_BASE64 --repo "$repo"
  tr -d '\n' < "$dir/release.password" | gh secret set ANDROID_KEYSTORE_PASSWORD --repo "$repo"
fi
if [ "$setup_only" = true ]; then exit 0; fi

git fetch --quiet origin main
version="$(git show origin/main:Cargo.toml | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1)"
tag="v$version"
if [ -n "$(git ls-remote --tags origin "refs/tags/$tag")" ]; then
  echo "$tag is already on GitHub. Raise the version on main first." >&2
  exit 1
fi
git push --quiet origin "origin/main^{commit}:refs/tags/$tag"
echo "Pushed $tag. The release appears at https://github.com/$repo/releases/tag/$tag when the build finishes."
