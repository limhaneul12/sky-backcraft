#!/bin/sh
# Install or sync Sky Backcraft agent skills (5 skills + cli_skill_guide).
# Use --link on a development machine, or --copy for standalone server deployment.
set -eu

REPOSITORY_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
ITEMS="backcraft-connect backcraft-experiment backcraft-maintenance backcraft-research backcraft-results cli_skill_guide"

MODE=""
SOURCE_DIR="$REPOSITORY_ROOT/skill_backcraft"
DRY_RUN=0
CUSTOM_TARGETS=0
TARGETS_NL=""

usage() {
  cat <<'EOF'
Usage: install-skills.sh (--link | --copy) [options]

Modes (choose exactly one):
  --link            Symlink skills and cli_skill_guide to the source directory (dev machine).
  --copy            Copy dereferenced standalone files with zero external symlinks (production server).

Options:
  --source <dir>    Source skill_backcraft directory (default: <repo>/skill_backcraft).
  --target <dir>    Target skills root; repeatable. Defaults to:
                      $HOME/.agents/skills
                      $HOME/.claude/skills
                      $HOME/.codex/skills
                      $HOME/.gemini/config/skills
  --dry-run         Print planned operations without modifying the filesystem.
  -h, --help        Show this help message.
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --link)
      if [ -n "$MODE" ] && [ "$MODE" != "link" ]; then
        echo "Error: --link and --copy are mutually exclusive" >&2
        exit 2
      fi
      MODE="link"
      shift
      ;;
    --copy)
      if [ -n "$MODE" ] && [ "$MODE" != "copy" ]; then
        echo "Error: --link and --copy are mutually exclusive" >&2
        exit 2
      fi
      MODE="copy"
      shift
      ;;
    --source)
      if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        echo "Error: --source requires a non-empty directory path" >&2
        exit 2
      fi
      SOURCE_DIR="$2"
      shift 2
      ;;
    --target)
      if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        echo "Error: --target requires a non-empty directory path" >&2
        exit 2
      fi
      CUSTOM_TARGETS=1
      if [ -z "$TARGETS_NL" ]; then
        TARGETS_NL="$2"
      else
        TARGETS_NL="${TARGETS_NL}
$2"
      fi
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [ -z "$MODE" ]; then
  echo "Error: specify either --link (dev) or --copy (server)" >&2
  usage >&2
  exit 2
fi

if [ ! -d "$SOURCE_DIR" ]; then
  echo "Error: source directory does not exist: $SOURCE_DIR" >&2
  exit 1
fi
SOURCE_DIR=$(CDPATH= cd -- "$SOURCE_DIR" && pwd)

for item in $ITEMS; do
  if [ ! -d "$SOURCE_DIR/$item" ]; then
    echo "Error: required source item missing: $SOURCE_DIR/$item" >&2
    exit 1
  fi
done

if [ "$CUSTOM_TARGETS" -eq 0 ]; then
  TARGETS_NL="$HOME/.agents/skills
$HOME/.claude/skills
$HOME/.codex/skills
$HOME/.gemini/config/skills"
fi

verify_target() {
  target_root="$1"
  expected_mode="$2"
  test -f "$target_root/backcraft-experiment/SKILL.md"
  test -f "$target_root/backcraft-connect/references/mcp-live_status.md"
  test -f "$target_root/cli_skill_guide/CLI.md"
  test -f "$target_root/backcraft-experiment/../cli_skill_guide/paper_session_write.md"
  test -f "$target_root/backcraft-connect/../cli_skill_guide/schema/tools/paper_session_write.json"
  if [ "$expected_mode" = "copy" ]; then
    for item in $ITEMS; do
      if [ -L "$target_root/$item" ]; then
        echo "Error: expected standalone copy, found symlink: $target_root/$item" >&2
        exit 1
      fi
    done
  fi
}

install_to_target() {
  target_root="$1"
  if [ "$DRY_RUN" -eq 1 ]; then
    echo "[dry-run] mkdir -p $target_root"
    for item in $ITEMS; do
      if [ "$MODE" = "link" ]; then
        echo "[dry-run] link $target_root/$item -> $SOURCE_DIR/$item"
      else
        echo "[dry-run] copy $SOURCE_DIR/$item -> $target_root/$item"
      fi
    done
    return 0
  fi

  mkdir -p "$target_root"
  for item in $ITEMS; do
    dest="$target_root/$item"
    if [ "$MODE" = "link" ]; then
      if [ -L "$dest" ]; then
        rm "$dest"
      elif [ -d "$dest" ]; then
        rm -rf "$dest"
      elif [ -e "$dest" ]; then
        rm -f "$dest"
      fi
      ln -s "$SOURCE_DIR/$item" "$dest"
    else
      staging="$target_root/.${item}.install-tmp.$$"
      old="$target_root/.${item}.install-old.$$"
      rm -rf "$staging" "$old"
      cp -RL "$SOURCE_DIR/$item" "$staging"
      if [ -L "$dest" ] || [ -e "$dest" ]; then
        mv "$dest" "$old"
      fi
      mv "$staging" "$dest"
      rm -rf "$old"
    fi
  done

  verify_target "$target_root" "$MODE"
  echo "OK ($MODE): $target_root"
}

printf '%s\n' "$TARGETS_NL" | while IFS= read -r target_root; do
  [ -n "$target_root" ] || continue
  install_to_target "$target_root"
done

# On dev machines using default targets inside a repo with .agents/skills,
# keep the workspace-local relative symlinks in sync too.
if [ "$MODE" = "link" ] && [ "$CUSTOM_TARGETS" -eq 0 ] && [ -d "$REPOSITORY_ROOT/.agents/skills" ] && [ "$SOURCE_DIR" = "$REPOSITORY_ROOT/skill_backcraft" ]; then
  if [ "$DRY_RUN" -eq 1 ]; then
    for item in $ITEMS; do
      echo "[dry-run] link $REPOSITORY_ROOT/.agents/skills/$item -> ../../skill_backcraft/$item"
    done
  else
    for item in $ITEMS; do
      dest="$REPOSITORY_ROOT/.agents/skills/$item"
      if [ -L "$dest" ]; then
        rm "$dest"
      elif [ -d "$dest" ]; then
        rm -rf "$dest"
      elif [ -e "$dest" ]; then
        rm -f "$dest"
      fi
      ln -s "../../skill_backcraft/$item" "$dest"
    done
    verify_target "$REPOSITORY_ROOT/.agents/skills" "link"
    echo "OK (link): $REPOSITORY_ROOT/.agents/skills"
  fi
fi
