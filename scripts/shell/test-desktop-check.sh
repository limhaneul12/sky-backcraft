#!/bin/sh
# Validate the Tauri v2 desktop host and React/TypeScript UI workstation.
set -eu

REPOSITORY_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
TARGET_DIRECTORY=${CARGO_TARGET_DIR:-/Volumes/256.SSD/RustBuild/sky-backcraft}
DESKTOP_TARGET_DIR="$TARGET_DIRECTORY/desktop"

if command -v bun >/dev/null 2>&1; then
  BUN_BIN=$(command -v bun)
elif [ -x "$HOME/.bun/bin/bun" ]; then
  BUN_BIN="$HOME/.bun/bin/bun"
else
  echo "bun is required to verify desktop/ui" >&2
  exit 1
fi

(
  cd "$REPOSITORY_ROOT/desktop/ui"
  "$BUN_BIN" run sync-schemas
  "$BUN_BIN" run typecheck
  "$BUN_BIN" run test
  "$BUN_BIN" run build
)

CARGO_TARGET_DIR="$DESKTOP_TARGET_DIR" cargo fmt \
  --manifest-path "$REPOSITORY_ROOT/desktop/src-tauri/Cargo.toml" --all -- --check
CARGO_TARGET_DIR="$DESKTOP_TARGET_DIR" cargo clippy --locked \
  --manifest-path "$REPOSITORY_ROOT/desktop/src-tauri/Cargo.toml" --all-targets -- -D warnings
CARGO_TARGET_DIR="$DESKTOP_TARGET_DIR" cargo test --locked \
  --manifest-path "$REPOSITORY_ROOT/desktop/src-tauri/Cargo.toml"
CARGO_TARGET_DIR="$DESKTOP_TARGET_DIR" cargo run --locked \
  --manifest-path "$REPOSITORY_ROOT/desktop/src-tauri/Cargo.toml" --bin SkyBackcraft -- --self-test
