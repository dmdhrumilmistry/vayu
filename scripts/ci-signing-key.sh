#!/usr/bin/env bash
# Gets the Android signing key ready for .github/workflows/release.yml.
#
# With the ANDROID_KEYSTORE_* secrets set, it decodes them. Without them, and
# only while no release has an APK yet, it makes a new key and encrypts a copy
# with age to the SSH keys on https://github.com/<repository owner>.keys (or to
# the ANDROID_KEY_RECIPIENTS variable), so only the owner can open it. The
# workflow uploads that copy, and the README says how to save it. The password
# is never printed.
#
# Inputs (environment): KEYSTORE_BASE64, KEYSTORE_PASSWORD (secrets),
# ANDROID_KEY_RECIPIENTS (variable), REHEARSAL (true makes a key that is thrown
# away), GITHUB_REPOSITORY, GITHUB_REPOSITORY_OWNER, GH_TOKEN.
# Outputs: release.keystore and release.password in $RUNNER_TEMP; made=true|false
# in $GITHUB_OUTPUT; android-signing-key.tar.age in $RUNNER_TEMP when made=true.
set -euo pipefail
umask 077
: "${RUNNER_TEMP:?}" "${GITHUB_OUTPUT:?}" "${GITHUB_REPOSITORY:?}" "${GITHUB_REPOSITORY_OWNER:?}"

if [ -n "${KEYSTORE_BASE64:-}" ]; then
  if [ -z "${KEYSTORE_PASSWORD:-}" ]; then
    echo "::error::ANDROID_KEYSTORE_BASE64 is set but ANDROID_KEYSTORE_PASSWORD is not"
    exit 1
  fi
  printf '%s' "$KEYSTORE_BASE64" | base64 --decode > "$RUNNER_TEMP/release.keystore"
  printf '%s\n' "$KEYSTORE_PASSWORD" > "$RUNNER_TEMP/release.password"
  echo "made=false" >> "$GITHUB_OUTPUT"
  echo "Using the signing key from the repository secrets."
  exit 0
fi

# Android refuses an update signed with a different key, so a new key is only
# safe while nobody can have installed the app.
if [ "${REHEARSAL:-false}" != true ]; then
  signed="$(gh api --paginate "repos/$GITHUB_REPOSITORY/releases?per_page=100" \
    --jq '.[] | select(any(.assets[]; .name == "vayu-android-arm64.apk")) | .tag_name')"
  if [ -n "$signed" ]; then
    echo "::error::A release already has an APK (${signed//$'\n'/, }), so its signing key is needed. Save it as repository secrets: see 'Android signing key' in README.md."
    exit 1
  fi
fi

if [ -n "${ANDROID_KEY_RECIPIENTS:-}" ]; then
  found="$(printf '%s\n' "$ANDROID_KEY_RECIPIENTS" | tr ',' '\n')"
else
  found="$(curl -fsSL --retry 3 "https://github.com/$GITHUB_REPOSITORY_OWNER.keys")"
fi
recipients="$RUNNER_TEMP/recipients.txt"
printf '%s\n' "$found" | grep -E '^(ssh-ed25519|ssh-rsa) |^age1' > "$recipients" || true
if [ ! -s "$recipients" ]; then
  echo "::error::Nothing to encrypt a new signing key to. Add an ed25519 or RSA SSH key to the GitHub account of $GITHUB_REPOSITORY_OWNER, set the ANDROID_KEY_RECIPIENTS variable, or add the signing secrets: see 'Android signing key' in README.md."
  exit 1
fi
if ! command -v age > /dev/null; then
  sudo apt-get update -qq > /dev/null
  sudo apt-get install -y -qq age > /dev/null
fi

password="$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')"
echo "::add-mask::$password"
printf '%s\n' "$password" > "$RUNNER_TEMP/release.password"
unset password
keytool -genkeypair -keystore "$RUNNER_TEMP/release.keystore" -storetype PKCS12 \
  -storepass:file "$RUNNER_TEMP/release.password" -alias vayu \
  -keyalg RSA -keysize 4096 -validity 10000 -dname CN=vayu
tar -C "$RUNNER_TEMP" -cf - release.keystore release.password \
  | age -R "$recipients" -o "$RUNNER_TEMP/android-signing-key.tar.age"
echo "made=true" >> "$GITHUB_OUTPUT"
echo "Made a new signing key, with a copy encrypted for $GITHUB_REPOSITORY_OWNER."

if [ "${REHEARSAL:-false}" != true ] && [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  cat >> "$GITHUB_STEP_SUMMARY" <<END
### Save the new Android signing key

No release had an APK yet, so this run made the signing key. An encrypted copy is
in the **android-signing-key** artifact for 90 days. **Without it you cannot
release updates.** Save it before then, on your own computer and from a clone of
the repository. This needs age, a JDK and the GitHub CLI.

\`\`\`bash
gh run download ${GITHUB_RUN_ID:-RUN_ID} --repo $GITHUB_REPOSITORY -n android-signing-key
\`\`\`

\`\`\`bash
mkdir -p -m 700 ~/.vayu-release && age -d -i ~/.ssh/id_ed25519 android-signing-key.tar.age | tar -x -C ~/.vayu-release
\`\`\`

\`\`\`bash
scripts/release.sh --setup-only
\`\`\`

For an RSA key use \`-i ~/.ssh/id_rsa\`. The last command stores the key as
repository secrets, which every later release needs. Back up \`~/.vayu-release\`.
END
fi
