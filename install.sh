#!/usr/bin/env bash
# All-in-one installer for the 12 literature-* skills, precompiled Rust runtime/z2o,
# and bundled PP-OCRv6 OCR/layout/table runtime (when included in the release bundle)
# from CNB or GitHub Releases.
# No local compilation and no first-run OCR download prompts required.
#
# Usage: ./install.sh [skills-root] [version-tag]
set -euo pipefail

# Accept the two legacy trailing arguments for existing installer callers.
if [ "$#" -gt 4 ]; then
  echo "Usage: ./install.sh [skills-root] [version-tag]" >&2
  exit 2
fi

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
SKILLS_ROOT="${1:-${SKILLS_ROOT:-${Z2O_SKILLS_ROOT:-}}}"
if [ -z "$SKILLS_ROOT" ]; then
  if [ -f "$SCRIPT_DIR/rust/Cargo.toml" ]; then
    echo "Refusing to install into the source repository root ($SCRIPT_DIR). Pass [skills-root] or set SKILLS_ROOT=/path/to/skills." >&2
    exit 1
  fi
  SKILLS_ROOT="$SCRIPT_DIR"
fi

VERSION="${2:-${Z2O_VERSION:-}}"
REPO="${Z2O_REPO:-lyingTree/zotero-to-obsidian-skills}"

OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS:$ARCH" in
  Linux:x86_64|Linux:amd64)
    TARGET="x86_64-unknown-linux-gnu"
    ;;
  Linux:aarch64|Linux:arm64)
    TARGET="aarch64-unknown-linux-gnu"
    ;;
  Darwin:arm64|Darwin:aarch64)
    TARGET="aarch64-apple-darwin"
    ;;
  *)
    echo "Unsupported OS/architecture: $OS / $ARCH" >&2
    exit 1
    ;;
esac

RELEASE_ROOT="https://github.com/${REPO}/releases"
if [[ "$REPO" == 'lyingTree/zotero-to-obsidian-skills' ]]; then
  region="${Z2O_NETWORK_REGION:-}"
  if [[ -z "$region" ]]; then
    trace="$(curl --disable --noproxy '*' -fsS --connect-timeout 2 --max-time 3 https://www.cloudflare.com/cdn-cgi/trace 2>/dev/null)" || trace=''
    region="$(printf '%s\n' "$trace" | awk -F= '$1=="loc" && $2 ~ /^[A-Z][A-Z]$/ {print $2; exit}')"
  fi
  if [[ "$region" == [Cc][Nn] ]]; then
    RELEASE_ROOT="https://cnb.cool/${REPO}/-/releases"
  fi
fi

if [ -z "$VERSION" ] && [ -f "$SCRIPT_DIR/VERSION" ]; then
  VERSION="$(tr -d '[:space:]' < "$SCRIPT_DIR/VERSION")"
fi
if [ -z "$VERSION" ]; then
  if [[ "$RELEASE_ROOT" == https://cnb.cool/* ]]; then
    latest_url="$(curl --disable --noproxy '*' -fsSI --connect-timeout 10 --max-time 20 -o /dev/null -w '%{redirect_url}' "https://cnb.cool/${REPO}/-/badge/release.link")" || latest_url=''
    if [[ "$latest_url" =~ ^"$RELEASE_ROOT"/tag/(v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?)$ ]]; then
      VERSION="${BASH_REMATCH[1]}"
    fi
  else
    VERSION="$(curl -fsSL -H "User-Agent: z2o-installer" "https://api.github.com/repos/${REPO}/releases/latest" \
      | grep -o '"tag_name"[[:space:]]*:[[:space:]]*"[^"]*"' | head -n 1 \
      | sed 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)"/\1/')" || VERSION=''
  fi
fi
if [ -n "$VERSION" ] && [[ "$VERSION" != v* ]]; then
  VERSION="v$VERSION"
fi
if [ -z "$VERSION" ]; then
  echo "Could not determine release version tag from VERSION file or ${RELEASE_ROOT}." >&2
  exit 1
fi

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum < "$1" | awk '{print $1}' | tr -d '\r'
  else
    shasum -a 256 < "$1" | awk '{print $1}' | tr -d '\r'
  fi
}

ARCHIVE="z2o-skills-${TARGET}.tar.gz"
BASE_URL="${RELEASE_ROOT}/download/${VERSION}"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "==> Downloading ${ARCHIVE} and SHA256SUMS.txt from ${BASE_URL} ..."
curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"
curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

EXPECTED_SHA="$(awk -v name="$ARCHIVE" '$2 == name || $2 == ("*" name) {print tolower($1)}' "${TMP_DIR}/SHA256SUMS.txt" | head -n 1)"
if [ -z "$EXPECTED_SHA" ]; then
  echo "Archive ${ARCHIVE} not found in SHA256SUMS.txt" >&2
  exit 1
fi
ACTUAL_SHA="$(sha256_file "${TMP_DIR}/${ARCHIVE}")"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  echo "SHA-256 mismatch for ${ARCHIVE}: expected ${EXPECTED_SHA}, got ${ACTUAL_SHA}" >&2
  exit 1
fi

BUNDLE_DIR="${TMP_DIR}/bundle"
mkdir -p "$BUNDLE_DIR"
tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$BUNDLE_DIR"

MANIFEST="${BUNDLE_DIR}/package.json"
# The packaged executable lives inside the extracted bundle; the installer runs it
# from this temporary staging area. `z2o install` publishes it into ~/.z2o/runtime,
# so the skills tree never keeps a runtime subtree.
Z2O_BIN="${BUNDLE_DIR}/skills/literature-zotero2obsidian/staged/z2o"
chmod +x "$Z2O_BIN"
MANIFEST_SHA="$(sha256_file "$MANIFEST")"

mkdir -p "$SKILLS_ROOT"
# Migrate a profile from a previously installed skill tree before the new files
# replace it; `z2o install` also publishes the runtime to ~/.z2o first. A legacy
# profile must not be silently dropped: a failed migration aborts the install
# so the old tree stays intact and the user can retry.
PREVIOUS_SKILL="$SKILLS_ROOT/literature-zotero2obsidian"
if [ -f "$PREVIOUS_SKILL/user/profile.json" ]; then
  if ! "$Z2O_BIN" migrate-legacy "$PREVIOUS_SKILL" >/dev/null; then
    echo "Cannot migrate the legacy profile from $PREVIOUS_SKILL/user/profile.json" >&2
    exit 1
  fi
fi

echo "==> Installing 12 literature-* skills into ${SKILLS_ROOT} (runtime published to ~/.z2o/runtime) ..."
"$Z2O_BIN" install "$MANIFEST" "$MANIFEST_SHA" "$SKILLS_ROOT"
# Verify with the staged executable; the runtime now lives under ~/.z2o, not the skill tree.
"$Z2O_BIN" verify-install "$MANIFEST" "$MANIFEST_SHA" "$SKILLS_ROOT"

echo "==> Rust skill installation complete (${VERSION}, ${TARGET})."
