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
      if [[ -n "$MODE" && "$MODE" != "write" ]]; then
        echo "error: --write and --check cannot be used together" >&2
        exit 2
      fi
      MODE="write"
      shift
      ;;
    --check)
      if [[ -n "$MODE" && "$MODE" != "check" ]]; then
        echo "error: --write and --check cannot be used together" >&2
        exit 2
      fi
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

if [[ "$ROOTS_CSV" == *, || "$ROOTS_CSV" == ,* ]]; then
  echo "error: empty root segment in --roots (${ROOTS_CSV})" >&2
  exit 2
fi

IFS=',' read -r -a RAW_ROOTS <<< "$ROOTS_CSV"
if [[ "${#RAW_ROOTS[@]}" -eq 0 ]]; then
  echo "error: --roots must contain at least one root" >&2
  exit 2
fi

validate_and_resolve_root() {
  local raw="$1"
  if [[ -z "$raw" ]]; then
    echo "error: empty root segment in --roots" >&2
    return 1
  fi
  if [[ "$raw" == /* ]]; then
    echo "error: absolute root path not allowed (${raw}); use repo-relative path" >&2
    return 1
  fi

  local IFS='/'
  local parts=()
  read -r -a parts <<< "$raw"
  local cur="$REPO_ROOT"
  local part
  for part in "${parts[@]}"; do
    if [[ -z "$part" || "$part" == "." ]]; then
      continue
    fi
    if [[ "$part" == ".." ]]; then
      echo "error: path traversal '..' not allowed in root (${raw})" >&2
      return 1
    fi
    cur="${cur}/${part}"
    if [[ -L "$cur" ]]; then
      echo "error: symlink not allowed in root path (${cur})" >&2
      return 1
    fi
  done

  if [[ "$cur" == "$REPO_ROOT" ]]; then
    echo "error: root cannot be repository root (${raw})" >&2
    return 1
  fi
  printf '%s\n' "$cur"
}

check_no_symlinks_in_tree() {
  local dir="$1"
  if [[ -L "$dir" ]]; then
    echo "error: symlink directory not allowed: ${dir}" >&2
    return 1
  fi
  if [[ -d "$dir" ]]; then
    local found
    found="$(find "$dir" -type l 2>/dev/null || true)"
    if [[ -n "$found" ]]; then
      echo "error: symlink(s) found under ${dir}:" >&2
      printf '%s\n' "$found" >&2
      return 1
    fi
  fi
  return 0
}

VALIDATED_ROOTS=()
for raw_root in "${RAW_ROOTS[@]}"; do
  resolved="$(validate_and_resolve_root "$raw_root")"
  VALIDATED_ROOTS+=("$resolved")
done

for skill in "${OWNED_SKILLS[@]}"; do
  src="${CANONICAL_DIR}/${skill}"
  if [[ ! -f "${src}/SKILL.md" ]]; then
    echo "error: missing canonical skill: ${src}/SKILL.md" >&2
    exit 1
  fi
  check_no_symlinks_in_tree "$src"
done

if [[ "$MODE" == "write" ]]; then
  for target_root in "${VALIDATED_ROOTS[@]}"; do
    mkdir -p "$target_root"
    for skill in "${OWNED_SKILLS[@]}"; do
      src="${CANONICAL_DIR}/${skill}"
      dst="${target_root}/${skill}"
      if [[ -L "$dst" ]]; then
        echo "error: refusing to overwrite symlinked skill target ${dst}" >&2
        exit 1
      fi
      check_no_symlinks_in_tree "$dst"
      rm -rf "$dst"
      mkdir -p "$dst"
      cp -RP "${src}/." "${dst}/"
    done
  done
  echo "sync-skills: mirrored ${#OWNED_SKILLS[@]} owned skills into ${#VALIDATED_ROOTS[@]} root(s)."
  exit 0
fi

drift=0
for target_root in "${VALIDATED_ROOTS[@]}"; do
  for skill in "${OWNED_SKILLS[@]}"; do
    src="${CANONICAL_DIR}/${skill}"
    dst="${target_root}/${skill}"
    if [[ -L "$dst" ]]; then
      echo "error: symlinked mirror directory not allowed: ${dst}" >&2
      exit 1
    fi
    check_no_symlinks_in_tree "$dst"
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

echo "sync-skills: all ${#OWNED_SKILLS[@]} owned skills in sync across ${#VALIDATED_ROOTS[@]} root(s)."
exit 0
