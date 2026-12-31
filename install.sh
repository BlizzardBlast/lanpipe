#!/bin/sh
set -eu

REPO="BlizzardBlast/lanpipe"
INSTALL_DIR="${LANPIPE_INSTALL_DIR:-${HOME}/.local/bin}"

if ! command -v curl >/dev/null 2>&1; then
    echo "error: curl is required to install lanpipe." >&2
    exit 1
fi

if ! command -v tar >/dev/null 2>&1; then
    echo "error: tar is required to extract lanpipe." >&2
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

if [ -n "${LANPIPE_VERSION:-}" ]; then
    VER="${LANPIPE_VERSION#v}"
    TAG="v${VER}"
else
    FINAL_URL="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")"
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

ARCHIVE="lanpipe-${VER}-${TARGET}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

echo "Downloading ${ARCHIVE} (${TAG})..."
curl -fsSL -o "${TMP_DIR}/${ARCHIVE}" "${BASE_URL}/${ARCHIVE}"
curl -fsSL -o "${TMP_DIR}/SHA256SUMS.txt" "${BASE_URL}/SHA256SUMS.txt"

EXPECTED="$(awk -v file="${ARCHIVE}" '$2 == file || $2 == "*" file { print tolower($1); exit }' "${TMP_DIR}/SHA256SUMS.txt")"
if [ -z "${EXPECTED}" ]; then
    echo "error: could not find SHA-256 entry for '${ARCHIVE}' in SHA256SUMS.txt." >&2
    exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
    ACTUAL="$(sha256sum "${TMP_DIR}/${ARCHIVE}" | awk '{ print tolower($1) }')"
elif command -v shasum >/dev/null 2>&1; then
    ACTUAL="$(shasum -a 256 "${TMP_DIR}/${ARCHIVE}" | awk '{ print tolower($1) }')"
else
    echo "error: sha256sum or shasum is required to verify the download checksum." >&2
    exit 1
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
if [ ! -f "${SRC_BIN}" ]; then
    echo "error: expected binary not found inside archive at '${SRC_BIN}'." >&2
    exit 1
fi

mkdir -p "${INSTALL_DIR}"
cp "${SRC_BIN}" "${INSTALL_DIR}/lanpipe"
chmod 755 "${INSTALL_DIR}/lanpipe"

echo "Installed lanpipe to ${INSTALL_DIR}/lanpipe"
"${INSTALL_DIR}/lanpipe" --version

case ":${PATH}:" in
    *":${INSTALL_DIR}:"*)
        ;;
    *)
        echo "Note: ${INSTALL_DIR} is not in your PATH."
        echo "Add it to your shell profile (~/.zshrc or ~/.bashrc):"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
        ;;
esac

echo "Run 'lanpipe' to start a session, or 'lanpipe --help' for options."
