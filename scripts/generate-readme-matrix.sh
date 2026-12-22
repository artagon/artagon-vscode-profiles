#!/usr/bin/env bash
# generate-readme-matrix.sh — Deterministically render or verify the Profile & Pack Matrix
# Markdown section from packs/*.jsonc and presets.jsonc via the compiled Rust `vsp` binary.
#
# Modes:
#   (default) / --stdout : print rendered block to stdout
#   --write              : synchronize README.md (and docs policy) via `vsp dev docs --write`
#   --check              : verify README.md matrix block is in sync
set -euo pipefail

SCRIPT_ROOT="$(CDPATH='' cd -- "$(dirname -- "${0}")/.." && pwd -P)"
ROOT="${VSPCLI_ROOT:-${SCRIPT_ROOT}}"
LIB="${SCRIPT_ROOT}/scripts/lib"
# shellcheck source=scripts/lib/common.sh
source "${LIB}/common.sh"

MODE="stdout"
case "${1:-}" in
  ""|--stdout) MODE="stdout" ;;
  --write)     MODE="write" ;;
  --check)     MODE="check" ;;
  -h|--help)
    echo "Usage: $(basename -- "${0}") [--stdout|--write|--check]"
    exit 0 ;;
  *)
    echo "generate-readme-matrix: unknown option '${1}'" >&2
    exit 2 ;;
esac

find_vsp_bin() {
  local cand
  for cand in "${VSP_BIN:-}" "${SCRIPT_ROOT}/target/release/vsp" "${SCRIPT_ROOT}/target/debug/vsp"; do
    [[ -n "${cand}" ]] || continue
    if [[ "${cand}" != */* ]]; then
      cand="$(command -v -- "${cand}" 2>/dev/null || true)"
    fi
    if [[ -n "${cand}" && -x "${cand}" && ! -d "${cand}" ]]; then
      printf '%s\n' "${cand}"
      return 0
    fi
  done
  if [[ -x "${SCRIPT_ROOT}/bin/vsp" ]]; then
    printf '%s\n' "${SCRIPT_ROOT}/bin/vsp"
    return 0
  fi
  return 1
}

VSP_CMD="$(find_vsp_bin)" || {
  echo "generate-readme-matrix: compiled Rust vsp binary not found (build with 'cargo build --release --locked' or set VSP_BIN)" >&2
  exit 1
}

if [[ "${MODE}" == "check" ]]; then
  exec "${VSP_CMD}" --catalog "${ROOT}" dev docs --check
fi

if [[ "${MODE}" == "write" ]]; then
  exec "${VSP_CMD}" --catalog "${ROOT}" dev docs --write
fi

# --stdout mode: render exact matrix block from presets.jsonc + packs/*.jsonc via vsp + jq.
render_matrix() {
  local presets=()
  local prof
  while IFS= read -r prof; do
    [[ -n "${prof}" ]] && presets+=("${prof}")
  done < <("${VSP_CMD}" --catalog "${ROOT}" list presets | LC_ALL=C sort)

  printf '### Profiles (%d Compiled Recipes)\n\n' "${#presets[@]}"
  cat <<'HEADER'
| Profile | Description | Included Packs | Extensions | Bundle Artifact |
| --- | --- | --- | ---: | --- |
HEADER

  local show_json desc mods_str ext_count bundle_cell
  for prof in "${presets[@]+"${presets[@]}"}"; do
    show_json="$("${VSP_CMD}" --catalog "${ROOT}" show "${prof}" --json)"
    desc="$(printf '%s\n' "${show_json}" | jq -r '.description // ""')"
    mods_str="$(printf '%s\n' "${show_json}" | jq -r '(.resolvedModules // []) | join(", ")')"
    ext_count="$(printf '%s\n' "${show_json}" | jq -r '(.extensions // []) | length')"
    bundle_cell="\`${prof}.code-profile\`"
    # shellcheck disable=SC2016
    printf '| `%s` | %s | `%s` | %s | %s |\n' \
      "${prof}" "${desc}" "${mods_str}" "${ext_count}" "${bundle_cell}"
  done

  cat <<'MODHEADER'

### Packs (`packs/`)

| Kind | Pack ID | Description | Requires | Conflicts |
| --- | --- | --- | --- | --- |
MODHEADER

  local rows="" pack_file stripped row mid mkind reqs confs
  for pack_file in "${ROOT}"/packs/*.jsonc "${ROOT}"/packs/*/*.jsonc; do
    [[ -f "${pack_file}" ]] || continue
    stripped="$(LC_ALL=C awk -f "${LIB}/jsonc-strip.awk" "${pack_file}")"
    row="$(printf '%s\n' "${stripped}" | jq -r '
      (.kind // "capability") as $k |
      (if $k == "capability" then "0" elif $k == "toolchain" then "1" else "2" end) as $rank |
      ((.conflicts // []) + (if ($k == "ux" and (.id == "crisp" or .id == "retina") and (((.conflicts // []) | index("default")) == null)) then ["default"] else [] end)) as $confs |
      [
        $rank,
        .id,
        $k,
        (.description // ""),
        ((.requires // []) | if length == 0 then "—" else join(", ") end),
        ($confs | if length == 0 then "—" else join(", ") end)
      ] | @tsv
    ')"
    rows="${rows}${row}"$'\n'
  done
  rows="${rows}$(printf '2\tdefault\tux\tUX-agnostic default preset (removes all 15 managed UX keys on explicit apply)\tcore-editor\tcrisp, retina')"$'\n'

  while IFS=$'\t' read -r _ mid mkind desc reqs confs; do
    [[ -n "${mid}" ]] || continue
    # shellcheck disable=SC2016
    printf '| `%s` | `%s` | %s | %s | %s |\n' \
      "${mkind}" "${mid}" "${desc}" "${reqs}" "${confs}"
  done < <(printf '%s' "${rows}" | LC_ALL=C sort -t $'\t' -k1,1n -k2,2)
}

RENDERED="$(render_matrix)"
printf '<!-- BEGIN GENERATED-MATRIX -->\n%s\n<!-- END GENERATED-MATRIX -->\n' "${RENDERED}"
