#!/usr/bin/env bash
# CI gate: assert UX packs under packs/ carry the exact 15 symmetric keys,
# retina uses verified catppuccin-mocha iconTheme + fluent-icons productIconTheme,
# crisp uses material-product-icons, no dummy packs/default.jsonc exists (virtual
# default UX = {}), and UX keys do not overlap with core-editor.
set -euo pipefail

SCRIPT_ROOT="$(CDPATH='' cd -- "$(dirname -- "${0}")/../.." && pwd -P)"
ROOT="${VSPCLI_ROOT:-${SCRIPT_ROOT}}"
LIB="${SCRIPT_ROOT}/scripts/lib"
CRISP="${ROOT}/packs/crisp.jsonc"
RETINA="${ROOT}/packs/retina.jsonc"
CORE="${ROOT}/packs/core-editor.jsonc"
STRIP="${LIB}/jsonc-strip.awk"

for f in "${CRISP}" "${RETINA}" "${CORE}" "${STRIP}"; do
  [[ -f "${f}" ]] || { echo "missing: ${f}" >&2; exit 1; }
done

if [[ -e "${ROOT}/packs/default.jsonc" || -e "${ROOT}/packs/default" ]]; then
  echo "ERROR: packs/default.jsonc must not exist (default UX is synthesized virtually as {})" >&2
  exit 1
fi

EXPECTED_15_KEYS='[
  "editor.fontFamily",
  "editor.fontLigatures",
  "editor.fontSize",
  "editor.fontVariations",
  "editor.letterSpacing",
  "editor.lineHeight",
  "terminal.integrated.fontFamily",
  "terminal.integrated.fontSize",
  "window.density.editorTabHeight",
  "workbench.colorTheme",
  "workbench.fontAliasing",
  "workbench.iconTheme",
  "workbench.preferredDarkColorTheme",
  "workbench.productIconTheme",
  "workbench.tree.indent"
]'

parse_profile_settings() {
  LC_ALL=C awk -f "${STRIP}" "${1}" | jq -S '.settings.profile // {}'
}

crisp_doc="$(parse_profile_settings "${CRISP}")"
retina_doc="$(parse_profile_settings "${RETINA}")"
core_doc="$(parse_profile_settings "${CORE}")"

crisp_keys="$(printf '%s\n' "${crisp_doc}" | jq -S 'keys')"
retina_keys="$(printf '%s\n' "${retina_doc}" | jq -S 'keys')"
core_keys="$(printf '%s\n' "${core_doc}" | jq -S 'keys')"
expected_keys="$(printf '%s\n' "${EXPECTED_15_KEYS}" | jq -S '.')"

if [[ "${crisp_keys}" != "${retina_keys}" ]]; then
  echo "ERROR: crisp and retina UX packs have different key sets" >&2
  diff -u <(printf '%s\n' "${crisp_keys}") <(printf '%s\n' "${retina_keys}") >&2 || true
  exit 1
fi

if [[ "${crisp_keys}" != "${expected_keys}" ]]; then
  echo "ERROR: UX packs do not match the exact 15 symmetric keys" >&2
  diff -u <(printf '%s\n' "${expected_keys}") <(printf '%s\n' "${crisp_keys}") >&2 || true
  exit 1
fi

retina_icon="$(printf '%s\n' "${retina_doc}" | jq -r '."workbench.iconTheme"')"
if [[ "${retina_icon}" != "catppuccin-mocha" ]]; then
  echo "ERROR: retina workbench.iconTheme must be 'catppuccin-mocha', got '${retina_icon}'" >&2
  exit 1
fi

retina_prod="$(printf '%s\n' "${retina_doc}" | jq -r '."workbench.productIconTheme"')"
if [[ "${retina_prod}" != "fluent-icons" ]]; then
  echo "ERROR: retina workbench.productIconTheme must be 'fluent-icons', got '${retina_prod}'" >&2
  exit 1
fi

crisp_prod="$(printf '%s\n' "${crisp_doc}" | jq -r '."workbench.productIconTheme"')"
if [[ "${crisp_prod}" != "material-product-icons" ]]; then
  echo "ERROR: crisp workbench.productIconTheme must be 'material-product-icons', got '${crisp_prod}'" >&2
  exit 1
fi

overlap="$(jq -S -n --argjson a "${crisp_keys}" --argjson b "${core_keys}" '$a - ($a - $b)')"
if [[ "${overlap}" != "[]" ]]; then
  echo "ERROR: keys appear in both UX pack and core-editor:" >&2
  echo "${overlap}" >&2
  exit 1
fi

echo "ok: UX symmetry verified"
echo "  ux keys: $(printf '%s\n' "${crisp_keys}" | jq 'length') (exact 15 symmetric keys in packs/crisp.jsonc & packs/retina.jsonc; virtual default={})"
echo "  core-editor profile keys: $(printf '%s\n' "${core_keys}" | jq 'length')"
