#!/usr/bin/env bash
# sync-skills.sh — mirror the 7 owned canonical skills from skills/ into
# agent-specific skill roots without touching openspec-* or unowned skills.
#
# Usage:
#   scripts/sync-skills.sh --write [--roots .agents/skills,.claude/skills]
#   scripts/sync-skills.sh --check [--roots .agents/skills,.claude/skills]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
CANONICAL_DIR="${REPO_ROOT}/skills"

OWNED_SKILLS=(
  "vscode-config"
  "vsp-profile-authoring"
  "vscode-extension-core"
  "vscode-extension-ui"
  "vscode-extension-language"
  "vscode-extension-ship"
  "vscode-extension-ai-mcp"
)

MODE=""
ROOTS_CSV=".agents/skills,.claude/skills"

usage() {
  cat <<'EOF'
Usage: scripts/sync-skills.sh (--write | --check) [--roots <comma-list>]
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --write)
      MODE="write"
      shift
      ;;
    --check)
      MODE="check"
      shift
      ;;
    --roots)
      if [[ $# -lt 2 || -z "$2" ]]; then
        echo "error: --roots requires a non-empty comma-separated list" >&2
        exit 2
      fi
      ROOTS_CSV="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "$MODE" ]]; then
  echo "error: specify --write or --check" >&2
  usage >&2
  exit 2
fi

IFS=',' read -r -a ROOTS <<< "$ROOTS_CSV"

for skill in "${OWNED_SKILLS[@]}"; do
  if [[ ! -f "${CANONICAL_DIR}/${skill}/SKILL.md" ]]; then
    echo "error: missing canonical skill: ${CANONICAL_DIR}/${skill}/SKILL.md" >&2
    exit 1
  fi
done

resolve_root() {
  local r="$1"
  if [[ "$r" == /* ]]; then
    printf '%s\n' "$r"
  else
    printf '%s/%s\n' "$REPO_ROOT" "$r"
  fi
}

if [[ "$MODE" == "write" ]]; then
  for raw_root in "${ROOTS[@]}"; do
    [[ -n "$raw_root" ]] || continue
    target_root="$(resolve_root "$raw_root")"
    mkdir -p "$target_root"
    for skill in "${OWNED_SKILLS[@]}"; do
      src="${CANONICAL_DIR}/${skill}"
      dst="${target_root}/${skill}"
      rm -rf "$dst"
      mkdir -p "$dst"
      cp -R "${src}/." "${dst}/"
    done
  done
  echo "sync-skills: mirrored ${#OWNED_SKILLS[@]} owned skills into ${#ROOTS[@]} root(s)."
  exit 0
fi

drift=0
for raw_root in "${ROOTS[@]}"; do
  [[ -n "$raw_root" ]] || continue
  target_root="$(resolve_root "$raw_root")"
  for skill in "${OWNED_SKILLS[@]}"; do
    src="${CANONICAL_DIR}/${skill}"
    dst="${target_root}/${skill}"
    if [[ ! -d "$dst" ]]; then
      echo "drift: missing mirror directory ${dst}" >&2
      drift=1
      continue
    fi
    if ! diff_out="$(diff -rq "$src" "$dst" 2>&1)"; then
      echo "drift: ${dst} differs from ${src}:" >&2
      printf '%s\n' "$diff_out" >&2
      drift=1
    fi
  done
done

if [[ "$drift" -ne 0 ]]; then
  exit 1
fi

echo "sync-skills: all ${#OWNED_SKILLS[@]} owned skills in sync across ${#ROOTS[@]} root(s)."
exit 0
