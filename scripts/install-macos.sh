#!/usr/bin/env sh
# Installs Bulldog Complements Universal (arm64 + x86_64) OpenFX bundles on macOS.
# Usage:
#   sudo ./scripts/install-macos.sh [--source-dir <dir>] [--target-dir <dir>] [--dry-run]

set -eu

SOURCE_DIR=""
TARGET_DIR="/Library/OFX/Plugins"
DRY_RUN=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --source-dir)
            SOURCE_DIR="$2"
            shift 2
            ;;
        --target-dir)
            TARGET_DIR="$2"
            shift 2
            ;;
        --dry-run)
            DRY_RUN=1
            shift 1
            ;;
        -h|--help)
            echo "Usage: $0 [--source-dir <dir>] [--target-dir <dir>] [--dry-run]"
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 1
            ;;
    esac
done

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"

if [ -z "$SOURCE_DIR" ]; then
    for cand in "$SCRIPT_DIR/../dist" "$SCRIPT_DIR" "$(pwd)"; do
        if [ -d "$cand" ] && ls -d "$cand"/Bulldog*.ofx.bundle >/dev/null 2>&1; then
            SOURCE_DIR="$cand"
            break
        fi
    done
fi

if [ -z "$SOURCE_DIR" ] || [ ! -d "$SOURCE_DIR" ]; then
    echo "Error: Could not find Bulldog*.ofx.bundle directories. Pass --source-dir explicitly." >&2
    exit 1
fi

echo "Installing Bulldog Complements OpenFX bundles (macOS):"
echo "  Source: $SOURCE_DIR"
echo "  Target: $TARGET_DIR"

if [ "$DRY_RUN" -eq 0 ]; then
    mkdir -p "$TARGET_DIR"
fi

COUNT=0
for bundle in "$SOURCE_DIR"/Bulldog*.ofx.bundle; do
    [ -d "$bundle" ] || continue
    name="$(basename "$bundle")"
    dest="$TARGET_DIR/$name"
    COUNT=$((COUNT + 1))
    if [ "$DRY_RUN" -eq 1 ]; then
        echo "  [DryRun] Would install $name -> $dest"
    else
        rm -rf "$dest"
        cp -R "$bundle" "$dest"
        if command -v xattr >/dev/null 2>&1; then
            xattr -dr com.apple.quarantine "$dest" 2>/dev/null || true
        fi
        echo "  Installed $name"
    fi
done

if [ "$COUNT" -eq 0 ]; then
    echo "Error: No Bulldog*.ofx.bundle directories found in '$SOURCE_DIR'." >&2
    exit 1
fi

echo "Done ($COUNT bundles). Restart your OpenFX host (DaVinci Resolve, Natron, Nuke, etc.) to scan the plugins."
