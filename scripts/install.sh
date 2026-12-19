#!/bin/sh
set -eu

print_usage() {
  cat <<'EOF'
Usage: install.sh [--version <version>] [--dest <dir> | --plugin-bin] [--help]

Install the native exactory binary for the current OS and CPU architecture.
Standalone mode installs only exactory. Plugin mode requires an existing
plugin checkout and repairs missing or legacy compatibility launchers.

Options:
  --version <version>  Release version to install (default: version in .claude-plugin/plugin.json).
  --dest <dir>         Destination directory for the exactory binary
                       (default: $EXACTORY_INSTALL_DIR or $HOME/.local/bin).
  --plugin-bin         Check the hook and helper, restore the launcher and nine
                       wrappers to mode 0755, and install bin/exactory-native.
  --help               Show this help text and exit.
EOF
}

fail_with_msg() {
  printf '[exactory-install] %s\n' "$1" >&2
  exit 1
}

resolve_script_dir() {
  script_path="$1"
  link_hops=0
  while :; do
    case "$script_path" in
      -*) script_path="./$script_path" ;;
    esac
    [ -L "$script_path" ] || break
    link_hops=$((link_hops + 1))
    if [ "$link_hops" -gt 40 ]; then
      fail_with_msg "Too many symbolic links while resolving installer path."
    fi
    link_dir=$(CDPATH= cd -- "$(dirname -- "$script_path")" && pwd -P)
    link_target=$(readlink "$script_path")
    case "$link_target" in
      /*) script_path="$link_target" ;;
      *) script_path="${link_dir%/}/$link_target" ;;
    esac
  done
  CDPATH= cd -- "$(dirname -- "$script_path")" && pwd -P
}

has_launcher_mode() {
  [ -n "$(find "$1" -prune -type f -perm 0755 -print)" ]
}

# Stage a copy so mode repairs never chmod a link target or a shared inode.
stage_launcher() {
  STAGED_PATH=$(mktemp "$DEST_DIR/.exactory-install.XXXXXX")
  install -m 0755 -- "$launcher" "$STAGED_PATH"
}

# Check every reserved path before downloading. Repeat these checks at
# installation time so a change during the download cannot bypass them.
prepare_plugin_bin() {
  if [ -L "$DEST_DIR" ] || [ ! -d "$DEST_DIR" ]; then
    fail_with_msg "Expected a regular plugin bin directory."
  fi
  for script in exactory exactory-hook _resolve_exactory.sh; do
    path="$DEST_DIR/$script"
    if [ -L "$path" ] || [ ! -f "$path" ] || [ ! -r "$path" ] || [ ! -s "$path" ] || ! sh -n "$path"; then
      fail_with_msg "Expected a readable, regular shell script at bin/$script."
    fi
  done
  launcher="$DEST_DIR/exactory"
  if ! has_launcher_mode "$DEST_DIR/exactory-hook"; then
    fail_with_msg "Expected mode 0755 at bin/exactory-hook."
  fi
  if [ -L "$DEST_PATH" ]; then
    fail_with_msg "Refusing unexpected symlink at bin/exactory-native."
  elif [ -e "$DEST_PATH" ] && { [ ! -f "$DEST_PATH" ] || [ ! -x "$DEST_PATH" ]; }; then
    fail_with_msg "Refusing to replace unexpected bin/exactory-native."
  fi

  for name in check cohort derive draft lab math problem research review; do
    wrapper="$DEST_DIR/exactory-$name"
    replace=0
    if [ -L "$wrapper" ]; then
      # Keep trailing newlines in the target distinct from the known name.
      link=$(readlink -n "$wrapper" && printf .) || fail_with_msg "Cannot read bin/exactory-$name."
      case "$link" in
        exactory.|./exactory.) replace=1 ;;
        *) fail_with_msg "Refusing unexpected symlink at bin/exactory-$name." ;;
      esac
    elif [ -e "$wrapper" ]; then
      if [ ! -f "$wrapper" ] || ! cmp -s "$launcher" "$wrapper"; then
        fail_with_msg "Refusing unexpected file at bin/exactory-$name."
      fi
      if has_launcher_mode "$wrapper"; then
        continue
      fi
      replace=1
    fi
    if [ "$1" = install ]; then
      stage_launcher
      if [ "$replace" -eq 1 ]; then
        mv -f -- "$STAGED_PATH" "$wrapper"
      else
        # Publish missing copies without clobbering a newly created entry.
        ln -n "$STAGED_PATH" "$wrapper" || fail_with_msg "Cannot create bin/exactory-$name."
        rm -f -- "$STAGED_PATH"
      fi
      STAGED_PATH=""
    fi
  done
  if [ "$1" = install ] && ! has_launcher_mode "$launcher"; then
    stage_launcher
    mv -f -- "$STAGED_PATH" "$launcher"
    STAGED_PATH=""
  fi
}

VERSION=""
DEST_DIR=""
HAS_DEST=0
USE_PLUGIN_BIN=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        fail_with_msg "Missing value for --version."
      fi
      VERSION="$2"
      shift 2
      ;;
    --dest)
      if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        fail_with_msg "Missing value for --dest."
      fi
      DEST_DIR="$2"
      HAS_DEST=1
      shift 2
      ;;
    --plugin-bin)
      USE_PLUGIN_BIN=1
      shift
      ;;
    --help|-h)
      print_usage
      exit 0
      ;;
    *)
      fail_with_msg "Unknown option: $1"
      ;;
  esac
done

if [ "$HAS_DEST" -eq 1 ] && [ "$USE_PLUGIN_BIN" -eq 1 ]; then
  fail_with_msg "Use either --dest or --plugin-bin, not both."
fi

SCRIPT_DIR=$(resolve_script_dir "$0")
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd -P)

if [ -z "$VERSION" ]; then
  MANIFEST_PATH="$REPO_ROOT/.claude-plugin/plugin.json"
  if [ ! -f "$MANIFEST_PATH" ]; then
    fail_with_msg "Plugin manifest not found: $MANIFEST_PATH"
  fi
  VERSION=$(sed -n 's/^[[:space:]]*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$MANIFEST_PATH" | sed -n '1p')
fi

case "$VERSION" in
  ""|[!0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz]*|*..*|*[!0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz.-]*)
    fail_with_msg "Invalid version string: $VERSION"
    ;;
esac

if [ "$USE_PLUGIN_BIN" -eq 1 ]; then
  DEST_DIR="$REPO_ROOT/bin"
  DEST_PATH="$DEST_DIR/exactory-native"
  prepare_plugin_bin check
else
  if [ "$HAS_DEST" -eq 0 ]; then
    if [ -n "${EXACTORY_INSTALL_DIR:-}" ]; then
      DEST_DIR="$EXACTORY_INSTALL_DIR"
    elif [ -n "${HOME:-}" ]; then
      DEST_DIR="$HOME/.local/bin"
    else
      fail_with_msg "Set --dest, EXACTORY_INSTALL_DIR, or HOME."
    fi
  fi
  DEST_PATH="$DEST_DIR/exactory"
fi

OS_NAME=$(uname -s)
case "$OS_NAME" in
  Darwin) TARGET_OS="apple-darwin" ;;
  Linux) TARGET_OS="unknown-linux-gnu" ;;
  *) fail_with_msg "Unsupported operating system: $OS_NAME" ;;
esac

ARCH_NAME=$(uname -m)
case "$ARCH_NAME" in
  arm64|aarch64) TARGET_ARCH="aarch64" ;;
  x86_64|amd64) TARGET_ARCH="x86_64" ;;
  *) fail_with_msg "Unsupported CPU architecture: $ARCH_NAME" ;;
esac

TARGET="${TARGET_ARCH}-${TARGET_OS}"

for required_cmd in curl tar install mktemp; do
  if ! command -v "$required_cmd" >/dev/null 2>&1; then
    fail_with_msg "Required tool not found: $required_cmd"
  fi
done

if command -v sha256sum >/dev/null 2>&1; then
  SHA_TOOL="sha256sum"
elif command -v shasum >/dev/null 2>&1; then
  SHA_TOOL="shasum"
else
  fail_with_msg "Required SHA-256 tool not found. Install sha256sum or shasum."
fi

TMP_DIR=$(mktemp -d)
STAGED_PATH=""
remove_temp_files() {
  rm -rf -- "$TMP_DIR"
  if [ -n "$STAGED_PATH" ]; then
    rm -f -- "$STAGED_PATH"
  fi
}
trap remove_temp_files EXIT
trap 'remove_temp_files; exit 1' HUP INT TERM

ARCHIVE_NAME="exactory-${VERSION}-${TARGET}.tar.gz"
BASE_URL="https://github.com/exactory/exactory-client/releases/download/exactory--v${VERSION}"
ARCHIVE_PATH="$TMP_DIR/$ARCHIVE_NAME"
SUMS_PATH="$TMP_DIR/SHA256SUMS"

curl -fsSL --proto '=https' --tlsv1.2 -o "$ARCHIVE_PATH" "${BASE_URL}/${ARCHIVE_NAME}"
curl -fsSL --proto '=https' --tlsv1.2 -o "$SUMS_PATH" "${BASE_URL}/SHA256SUMS"

EXPECTED_SHA=""
MATCH_COUNT=0
while IFS= read -r sum_line || [ -n "$sum_line" ]; do
  sum_line=$(printf '%s' "$sum_line" | tr -d '\r')
  case "$sum_line" in
    ""|\#*) continue ;;
    *[[:space:]]*) ;;
    *) continue ;;
  esac
  line_hash="${sum_line%%[[:space:]]*}"
  line_file="${sum_line#*[[:space:]]}"
  while :; do
    case "$line_file" in
      [[:space:]]*) line_file="${line_file#?}" ;;
      *) break ;;
    esac
  done
  case "$line_file" in
    \**) line_file="${line_file#\*}" ;;
  esac
  case "$line_file" in
    ./*) line_file="${line_file#./}" ;;
  esac
  if [ "$line_file" = "$ARCHIVE_NAME" ]; then
    EXPECTED_SHA=$(printf '%s' "$line_hash" | tr 'ABCDEF' 'abcdef')
    MATCH_COUNT=$((MATCH_COUNT + 1))
  fi
done < "$SUMS_PATH"

if [ "$MATCH_COUNT" -ne 1 ]; then
  fail_with_msg "Expected one SHA256SUMS entry for ${ARCHIVE_NAME}, found ${MATCH_COUNT}."
fi

case "$EXPECTED_SHA" in
  *[!0123456789abcdef]*)
    fail_with_msg "Invalid SHA-256 digest in SHA256SUMS for ${ARCHIVE_NAME}."
    ;;
esac

if [ "${#EXPECTED_SHA}" -ne 64 ]; then
  fail_with_msg "Invalid SHA-256 digest length in SHA256SUMS for ${ARCHIVE_NAME}."
fi

if [ "$SHA_TOOL" = "sha256sum" ]; then
  ACTUAL_SHA_LINE=$(sha256sum -- "$ARCHIVE_PATH")
else
  ACTUAL_SHA_LINE=$(shasum -a 256 -- "$ARCHIVE_PATH")
fi
ACTUAL_SHA=$(printf '%s' "${ACTUAL_SHA_LINE%%[[:space:]]*}" | tr 'ABCDEF' 'abcdef')

if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  fail_with_msg "SHA-256 verification failed for ${ARCHIVE_NAME}."
fi

EXTRACT_DIR="$TMP_DIR/extract"
mkdir -p -- "$EXTRACT_DIR"
(CDPATH= cd -- "$TMP_DIR" && tar -xzf "./$ARCHIVE_NAME" -C "./extract")

NESTED_DIR="$EXTRACT_DIR/exactory-${VERSION}-${TARGET}"
if [ -f "$EXTRACT_DIR/exactory" ] && [ ! -L "$EXTRACT_DIR/exactory" ]; then
  EXTRACTED_BIN="$EXTRACT_DIR/exactory"
elif [ ! -L "$NESTED_DIR" ] && [ -d "$NESTED_DIR" ] && [ -f "$NESTED_DIR/exactory" ] && [ ! -L "$NESTED_DIR/exactory" ]; then
  EXTRACTED_BIN="$NESTED_DIR/exactory"
else
  fail_with_msg "Archive ${ARCHIVE_NAME} does not contain an exactory binary."
fi

if [ "$USE_PLUGIN_BIN" -eq 1 ]; then
  prepare_plugin_bin install
else
  mkdir -p -- "$DEST_DIR"
fi
case "$DEST_DIR" in
  -*) STAGED_DIR="./$DEST_DIR" ;;
  *) STAGED_DIR="$DEST_DIR" ;;
esac
STAGED_PATH=$(mktemp "${STAGED_DIR%/}/.exactory-install.XXXXXX")
install -m 0755 -- "$EXTRACTED_BIN" "$STAGED_PATH"
mv -f -- "$STAGED_PATH" "$DEST_PATH"
STAGED_PATH=""

printf 'Installed exactory %s to %s\n' "$VERSION" "$DEST_PATH"
