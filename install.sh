#!/bin/sh
set -eu

LC_ALL=C
export LC_ALL

REPO="BlizzardBlast/lanpipe"

if [ -n "${LANPIPE_INSTALL_DIR:-}" ]; then
    INSTALL_DIR="${LANPIPE_INSTALL_DIR}"
elif [ -n "${HOME:-}" ]; then
    INSTALL_DIR="${HOME}/.local/bin"
else
    echo "error: HOME is not set. Specify an installation directory with LANPIPE_INSTALL_DIR." >&2
    exit 1
fi

# Strip trailing slashes while preserving root "/".
while [ "${INSTALL_DIR}" != "/" ] && [ "${INSTALL_DIR%/}" != "${INSTALL_DIR}" ]; do
    INSTALL_DIR="${INSTALL_DIR%/}"
done

if ! command -v curl >/dev/null 2>&1; then
    echo "error: curl is required to install lanpipe." >&2
    exit 1
fi

if ! command -v tar >/dev/null 2>&1; then
    echo "error: tar is required to extract lanpipe." >&2
    exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
    HASH_TOOL="sha256sum"
elif command -v shasum >/dev/null 2>&1; then
    HASH_TOOL="shasum"
else
    echo "error: sha256sum or shasum is required to verify the download checksum." >&2
    exit 1
fi

OS="$(uname -s)"
ARCH="$(uname -m)"

case "${OS}/${ARCH}" in
    Linux/x86_64|Linux/amd64)
        TARGET="x86_64-unknown-linux-gnu"
        ;;
    Darwin/arm64|Darwin/aarch64)
        TARGET="aarch64-apple-darwin"
        ;;
    *)
        echo "error: unsupported platform '${OS}/${ARCH}'." >&2
        echo "Prebuilt binaries are currently published for: linux-x86_64, macos-arm64, windows-x86_64." >&2
        echo "You can build from source instead: https://github.com/${REPO}#build--install-from-source" >&2
        exit 1
        ;;
esac

validate_semver() {
    case "$1" in
        ""|*..*|*/*|*[!0-9A-Za-z.-]*)
            return 1
            ;;
    esac
    printf '%s\n' "$1" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'
}

CLEAN_VER="$(printf '%s' "${LANPIPE_VERSION:-}" | tr -d '[:space:]')"
if [ -n "${CLEAN_VER}" ]; then
    case "${CLEAN_VER}" in
        v*|V*)
            VER="${CLEAN_VER#?}"
            ;;
        *)
            VER="${CLEAN_VER}"
            ;;
    esac
    TAG="v${VER}"
else
    FINAL_URL="$(curl -fsSLI --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 15 --max-time 30 --retry 3 -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")"
    TAG="${FINAL_URL##*/}"
    case "${TAG}" in
        v*)
            VER="${TAG#v}"
            ;;
        *)
            echo "error: could not resolve the latest release tag (got '${TAG}')." >&2
            echo "Try setting LANPIPE_VERSION explicitly (e.g. LANPIPE_VERSION=0.1.0)." >&2
            exit 1
            ;;
    esac
fi

if ! validate_semver "${VER}"; then
    echo "error: invalid lanpipe version '${VER}'. Expected SemVer (e.g. 0.1.0)." >&2
    exit 1
fi

ARCHIVE="lanpipe-${VER}-${TARGET}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMP_ROOT="${TMPDIR:-/tmp}"
while [ "${TMP_ROOT}" != "/" ] && [ "${TMP_ROOT%/}" != "${TMP_ROOT}" ]; do
    TMP_ROOT="${TMP_ROOT%/}"
done
TMP_PREFIX="${TMP_ROOT%/}"
TMP_DIR="$(mktemp -d "${TMP_PREFIX}/lanpipe-install.XXXXXX")"
STAGE_BIN=""

cleanup() {
    if [ -n "${STAGE_BIN:-}" ] && [ -f "${STAGE_BIN}" ]; then
        rm -f -- "${STAGE_BIN}"
    fi
    STAGE_BIN=""
    if [ -n "${TMP_DIR:-}" ]; then
        rm -rf -- "${TMP_DIR}"
    fi
    TMP_DIR=""
}

trap cleanup EXIT
trap 'cleanup; trap - EXIT; exit 129' HUP
trap 'cleanup; trap - EXIT; exit 130' INT
trap 'cleanup; trap - EXIT; exit 143' TERM

echo "Downloading ${ARCHIVE} (${TAG})..."
curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 15 --max-time 180 --retry 3 -o "${TMP_DIR}/${ARCHIVE}" "${BASE_URL}/${ARCHIVE}"
curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 15 --max-time 30 --retry 3 -o "${TMP_DIR}/SHA256SUMS.txt" "${BASE_URL}/SHA256SUMS.txt"

EXPECTED="$(awk -v file="${ARCHIVE}" '{ sub(/\r$/, ""); if (length($1) == 64 && $1 ~ /^[0-9a-fA-F]+$/ && ($2 == file || $2 == "*" file)) { print tolower($1); exit } }' "${TMP_DIR}/SHA256SUMS.txt")"
if [ -z "${EXPECTED}" ]; then
    echo "error: could not find valid SHA-256 entry for '${ARCHIVE}' in SHA256SUMS.txt." >&2
    exit 1
fi

if [ "${HASH_TOOL}" = "sha256sum" ]; then
    ACTUAL="$(sha256sum "${TMP_DIR}/${ARCHIVE}" | awk '{ print tolower($1) }')"
else
    ACTUAL="$(shasum -a 256 "${TMP_DIR}/${ARCHIVE}" | awk '{ print tolower($1) }')"
fi

if [ "${ACTUAL}" != "${EXPECTED}" ]; then
    echo "error: SHA-256 verification failed for '${ARCHIVE}'." >&2
    echo "  expected: ${EXPECTED}" >&2
    echo "  actual:   ${ACTUAL}" >&2
    exit 1
fi

echo "SHA-256 verified."

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}"

SRC_BIN="${TMP_DIR}/lanpipe-${VER}-${TARGET}/lanpipe"
if [ ! -f "${SRC_BIN}" ] || [ -L "${SRC_BIN}" ]; then
    echo "error: expected regular binary not found inside archive at '${SRC_BIN}'." >&2
    exit 1
fi

mkdir -p -- "${INSTALL_DIR}"
DIR_PREFIX="${INSTALL_DIR%/}"
STAGE_BIN="$(mktemp "${DIR_PREFIX}/.lanpipe.XXXXXX")"
TARGET_BIN="${DIR_PREFIX}/lanpipe"
cp -- "${SRC_BIN}" "${STAGE_BIN}"
chmod 755 -- "${STAGE_BIN}"

# Verify staged binary runs BEFORE replacing any existing installation.
if ! "${STAGE_BIN}" --version; then
    if [ "${OS}" = "Linux" ]; then
        echo "error: downloaded binary failed to run (existing installation left untouched). Prebuilt Linux binaries require glibc (musl systems like Alpine should build from source)." >&2
    else
        echo "error: downloaded binary failed to run (existing installation left untouched)." >&2
    fi
    exit 1
fi

mv -f -- "${STAGE_BIN}" "${TARGET_BIN}"
STAGE_BIN=""

echo "Installed lanpipe to ${TARGET_BIN}"

case ":${PATH:-}:" in
    *":${INSTALL_DIR}:"*|*":${INSTALL_DIR}/:"*)
        ;;
    *)
        ESCAPED_DIR="$(printf '%s' "${INSTALL_DIR}" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/\$/\\$/g' -e 's/`/\\`/g')"
        echo "Note: ${INSTALL_DIR} is not in your PATH."
        echo "Add it to your shell profile (~/.zshrc or ~/.bashrc):"
        echo "  export PATH=\"${ESCAPED_DIR}:\$PATH\""
        ;;
esac

echo "Run 'lanpipe' to start a session, or 'lanpipe --help' for options."
