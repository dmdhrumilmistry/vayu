#!/bin/sh
# Installs the latest vayu release for this machine.
#
#   curl -fsSL https://raw.githubusercontent.com/dmdhrumilmistry/vayu/main/install.sh | sh
#
# Environment:
#   VAYU_VERSION      release tag to install (default: latest)
#   VAYU_INSTALL_DIR  where to put the binary (default: ~/.local/bin)
#   VAYU_BASE_URL     download from this URL instead of GitHub releases (mirrors)

set -eu

REPO="dmdhrumilmistry/vayu"

fail() {
    echo "vayu install: $1" >&2
    exit 1
}

fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl --proto '=https' --tlsv1.2 -fsSL -o "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then
        wget --https-only -q -O "$2" "$1"
    else
        fail "curl or wget is required"
    fi
}

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    else
        fail "sha256sum or shasum is required to verify the download"
    fi
}

# Everything runs inside a function so a truncated download cannot execute half a script.
main() {
    case "$(uname -s)" in
        Linux) os="unknown-linux-musl" ;;
        Darwin) os="apple-darwin" ;;
        *) fail "unsupported system $(uname -s); build from source with: cargo install --git https://github.com/$REPO" ;;
    esac
    case "$(uname -m)" in
        x86_64 | amd64) arch="x86_64" ;;
        aarch64 | arm64) arch="aarch64" ;;
        *) fail "unsupported architecture $(uname -m); build from source with: cargo install --git https://github.com/$REPO" ;;
    esac

    version="${VAYU_VERSION:-latest}"
    install_dir="${VAYU_INSTALL_DIR:-$HOME/.local/bin}"
    asset="vayu-$arch-$os.tar.gz"
    if [ "$version" = "latest" ]; then
        base="https://github.com/$REPO/releases/latest/download"
    else
        base="https://github.com/$REPO/releases/download/$version"
    fi
    base="${VAYU_BASE_URL:-$base}"

    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT

    echo "Downloading $asset ($version)..."
    fetch "$base/$asset" "$tmp/$asset" || fail "could not download $base/$asset"
    fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" || fail "could not download checksums"

    expected="$(awk -v name="$asset" '$2 == name || $2 == "*" name { print $1 }' "$tmp/SHA256SUMS")"
    [ -n "$expected" ] || fail "no checksum published for $asset"
    actual="$(sha256 "$tmp/$asset")"
    [ "$expected" = "$actual" ] || fail "checksum mismatch for $asset; refusing to install"

    tar -xzf "$tmp/$asset" -C "$tmp"
    mkdir -p "$install_dir"
    mv "$tmp/vayu" "$install_dir/vayu"
    chmod 755 "$install_dir/vayu"

    echo "Installed $("$install_dir/vayu" --version) to $install_dir/vayu"
    case ":$PATH:" in
        *":$install_dir:"*) ;;
        *) echo "Add $install_dir to your PATH to run it as 'vayu'." ;;
    esac
}

main "$@"
