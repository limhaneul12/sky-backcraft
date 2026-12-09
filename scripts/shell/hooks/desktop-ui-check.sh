#!/usr/bin/env bash
# Git hook: type-check and unit-test desktop/ui with its existing dependencies.
# Never installs packages; skips with a notice when node_modules is absent.
set -euo pipefail

REPOSITORY_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
UI_DIRECTORY="$REPOSITORY_ROOT/desktop/ui"

if [ ! -d "$UI_DIRECTORY/node_modules" ]; then
  echo "desktop-ui-check: SKIPPED - desktop/ui/node_modules is absent; typecheck and tests did not run" >&2
  exit 0
fi

if command -v bun >/dev/null 2>&1; then
  BUN_BIN=$(command -v bun)
elif [ -x "$HOME/.bun/bin/bun" ]; then
  BUN_BIN="$HOME/.bun/bin/bun"
else
  echo "desktop-ui-check: bun is required to check desktop/ui" >&2
  exit 1
fi

cd "$UI_DIRECTORY"
"$BUN_BIN" run typecheck
"$BUN_BIN" run test
