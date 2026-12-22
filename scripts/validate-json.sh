#!/usr/bin/env bash
# validate-json.sh — Pure Bash 3.2 + jq validator for the consolidated packs/ + presets.jsonc +
# catalog/ + vsp.lock.json repository layout and staged pre-commit trees.
# Enforces:
#   1. Single-document strict JSON/JSONC syntax + expected root types (catalog/, packs/, presets.jsonc, vsp.lock.json)
#   2. Absence of retired legacy modules/ and profiles/ directories
#   3. Pack manifest integrity: id == filename stem, unique IDs, valid requires/defaultWith/conflicts,
#      symmetric conflicts[], and acyclic requires[] DAG
#   4. Catalog integrity: lowercase keys, publisher==prefix, 5 lifecycle statuses, active-pack
#      extension parity, and catalog/publishers.json parity (when present)
#   5. Fail-closed vsp.lock.json presence, lowercase keys, 64-hex SHA-256 digests, and HTTPS Marketplace URLs
#   6. Workspace scope lints + catalog/policy.jsonc type/enum/scope rules + parsed-config autonomy
#      deny-list across packs/, presets.jsonc, and tracked/staged .agents/.vscode/.claude JSON/JSONC
#   7. Apple jq 1.7.1-safe recursive scalar_leaves + object-vs-leaf prefix collision check across
#      jointly selectable packs within the same scope
#   8. Forbidden security-bypass paths, broken repo symlinks, and Rust docs policy sync
set -euo pipefail

: "${TMPDIR:=/tmp}"

if ! command -v jq >/dev/null 2>&1; then
  echo "validate-json: jq is required but not found in PATH" >&2
  exit 1
fi

SCRIPT_ROOT="$(CDPATH='' cd -- "$(dirname -- "${0}")/.." && pwd -P)"
ROOT="${VSPCLI_ROOT:-${SCRIPT_ROOT}}"
LIB_DIR="${SCRIPT_ROOT}/scripts/lib"
# shellcheck source=scripts/lib/common.sh
source "${LIB_DIR}/common.sh"

STRIP_AWK="${LIB_DIR}/jsonc-strip.awk"
FAILED=0
CHECKED=0
TMP_WORK="$(mktemp -d "${TMPDIR}/vsp-validate.XXXXXX")"
trap 'rm -rf "${TMP_WORK}"' EXIT

UNION_KEYS_JSON='["shellcheck.exclude","rust-analyzer.linkedProjects","eslint.validate"]'

err() {
  printf 'validate-json: FAILED: %s\n' "${*}" >&2
  FAILED=1
}

parse_jsonc_object() {
  local file="${1}"
  local stripped=""
  if ! stripped="$(LC_ALL=C awk -f "${STRIP_AWK}" "${file}" 2>"${TMP_WORK}/awk.err")"; then
    return 1
  fi
  printf '%s\n' "${stripped}" | jq -e -s 'length == 1 and (.[0] | type == "object")' >/dev/null 2>"${TMP_WORK}/jq.err" || return 1
  printf '%s\n' "${stripped}" | jq 'del(."$schema", ."@extends")'
}

validate_marketplace_vsix_url() {
  local url="${1}"
  case "${url}" in
    https://*) ;;
    *) return 1 ;;
  esac
  local rest="${url#https://}"
  local host_and_path="${rest}"
  case "${host_and_path}" in
    */*) ;;
    *) return 1 ;;
  esac
  local host="${host_and_path%%/*}"
  case "${host}" in
    ""|*@*|*\?*|*\#*|*:*|*[[:space:]]*) return 1 ;;
  esac
  local host_lc
  host_lc="$(to_lower "${host}")"
  case "${host_lc}" in
    marketplace.visualstudio.com|*.gallerycdn.vsassets.io) return 0 ;;
    *) return 1 ;;
  esac
}

# ---------------------------------------------------------------------------
# 1. Single-document JSON & JSONC syntax + expected root type validation
# ---------------------------------------------------------------------------
validate_file_doc() {
  local file="${1}"
  local expected_type="${2}" # object | array
  CHECKED=$((CHECKED + 1))

  case "${file}" in
    *.jsonc)
      local stripped=""
      if ! stripped="$(LC_ALL=C awk -f "${STRIP_AWK}" "${file}" 2>"${TMP_WORK}/awk.err")"; then
        err "${file} (JSONC strip failed: $(cat "${TMP_WORK}/awk.err"))"
        return 1
      fi
      if ! printf '%s\n' "${stripped}" | jq -e -s --arg t "${expected_type}" 'length == 1 and (.[0] | type == $t)' >/dev/null 2>"${TMP_WORK}/jq.err"; then
        err "${file} (expected single JSON ${expected_type}: $(cat "${TMP_WORK}/jq.err"))"
        return 1
      fi
      ;;
    *)
      if ! jq -e -s --arg t "${expected_type}" 'length == 1 and (.[0] | type == $t)' "${file}" >/dev/null 2>"${TMP_WORK}/jq.err"; then
        err "${file} (expected strict single JSON ${expected_type}: $(cat "${TMP_WORK}/jq.err"))"
        return 1
      fi
      ;;
  esac
  return 0
}

for retired_dir in modules profiles; do
  if [[ -d "${ROOT}/${retired_dir}" || -L "${ROOT}/${retired_dir}" ]]; then
    err "retired legacy directory exists in repo: ${retired_dir}/ (use packs/ and presets.jsonc)"
  fi
done

for dir in catalog packs _merged exports; do
  [[ -d "${ROOT}/${dir}" ]] || continue
  while IFS= read -r f; do
    [[ -n "${f}" ]] || continue
    case "${f}" in
      *.json|*.jsonc|*.code-profile)
        validate_file_doc "${f}" "object" || true
        ;;
    esac
  done < <(LC_ALL=C find "${ROOT}/${dir}" -type f \( -name '*.json' -o -name '*.jsonc' -o -name '*.code-profile' \) -print | LC_ALL=C sort)
done

for root_manifest in presets.jsonc vsp.lock.json; do
  if [[ -f "${ROOT}/${root_manifest}" ]]; then
    validate_file_doc "${ROOT}/${root_manifest}" "object" || true
  fi
done

if [[ "${FAILED}" -ne 0 ]]; then
  echo "validate-json: syntax or retired-layout validation failed" >&2
  exit 1
fi

if [[ "${CHECKED}" -eq 0 ]]; then
  echo "validate-json: no JSON/JSONC files found to validate" >&2
  exit 0
fi

# ---------------------------------------------------------------------------
# 2. Discover packs under packs/, verify manifests, refs, symmetric conflicts & DAG
# ---------------------------------------------------------------------------
PACK_BUNDLE="${TMP_WORK}/packs-bundle.json"
PACK_COUNT=0
PACK_FILES=()

if [[ -d "${ROOT}/packs" ]]; then
  if [[ -e "${ROOT}/packs/default.jsonc" || -e "${ROOT}/packs/default" ]]; then
    err "packs/default.jsonc must not exist (default UX is synthesized virtually)"
  fi
  while IFS= read -r pf; do
    [[ -n "${pf}" ]] || continue
    PACK_FILES+=("${pf}")
  done < <(LC_ALL=C find "${ROOT}/packs" -maxdepth 2 -type f -name '*.jsonc' -print | LC_ALL=C sort)
fi

{
  printf '[\n'
  first_item=1
  if [[ "${#PACK_FILES[@]}" -gt 0 ]]; then
    for pf in "${PACK_FILES[@]}"; do
      parsed="$(parse_jsonc_object "${pf}")" || { err "${pf}: failed JSONC parse"; continue; }
      stem="$(basename -- "${pf}" .jsonc)"
      pid="$(printf '%s\n' "${parsed}" | jq -r '.id // empty')"
      if [[ -z "${pid}" ]]; then
        err "${pf}: missing pack id"
        continue
      fi
      if [[ "${pid}" != "${stem}" ]]; then
        err "${pf}: pack id '${pid}' does not match filename stem '${stem}'"
      fi
      if [[ "${first_item}" -eq 0 ]]; then
        printf ',\n'
      fi
      first_item=0
      PACK_COUNT=$((PACK_COUNT + 1))
      printf '%s\n' "${parsed}" | jq --arg file "${pf}" '
        {
          file: $file,
          id: .id,
          kind: (.kind // "capability"),
          requires: (.requires // []),
          defaultWith: (.defaultWith // []),
          conflicts: (.conflicts // []),
          ext_ws: (.extensions.workspace // []),
          ext_pr: (.extensions.profile // []),
          ext_unw: (.extensions.unwanted // []),
          ws: (.settings.workspace // {}),
          pr: (.settings.profile // {})
        }
      '
    done
  fi
  printf '\n]\n'
} > "${PACK_BUNDLE}"

if [[ "${PACK_COUNT}" -gt 0 ]]; then
  graph_errs="$(jq -r '
    . as $packs
    | (reduce .[] as $p ({}; .[$p.id] = $p)) as $by_id
    | (
        # Unique IDs
        ([ .[] | .id ] | group_by(.) | map(select(length > 1) | "duplicate pack id: \(.[0])"))
        +
        # Unknown requires / defaultWith / conflicts references (allow virtual default UX)
        [ $packs[] as $p
          | (($p.requires + $p.defaultWith + $p.conflicts)[]) as $ref
          | select(($by_id | has($ref)) | not)
          | select(($p.kind == "ux" and $ref == "default") | not)
          | "\($p.file): unknown pack reference '\''\($ref)'\''"
        ]
        +
        # Symmetric conflicts[]
        [ $packs[] as $p
          | $p.conflicts[] as $c
          | select($by_id | has($c))
          | select(($by_id[$c].conflicts | index($p.id)) == null)
          | "\($p.file): asymmetric conflict ('\''\($p.id)'\'' conflicts with '\''\($c)'\'', but '\''\($c)'\'' does not declare '\''\($p.id)'\'')"
        ]
        +
        # Cycle detection on requires[] via iterative reachability
        (
          def reaches($start):
            def step($frontier; $seen):
              ([ $frontier[] | ($by_id[.].requires // [])[] | select(. as $n | $seen | index($n) == null) ] | unique) as $next
              | if ($next | length) == 0 then $seen
                else step($next; ($seen + $next) | unique) end;
            step([$start]; []);
          [ $packs[] as $p
            | select((reaches($p.id) | index($p.id)) != null)
            | "pack '\''\($p.id)'\'' has a dependency cycle in requires[]"
          ]
        )
      )[]
  ' "${PACK_BUNDLE}")"
  if [[ -n "${graph_errs}" ]]; then
    while IFS= read -r line; do
      [[ -n "${line}" ]] && err "${line}"
    done <<< "${graph_errs}"
  fi
fi

# ---------------------------------------------------------------------------
# 3. Catalog integrity (catalog/extensions.jsonc) & publisher parity
# ---------------------------------------------------------------------------
CAT_EXT_JSONC="${ROOT}/catalog/extensions.jsonc"
CAT_POLICY_JSONC="${ROOT}/catalog/policy.jsonc"
CAT_PUB="${ROOT}/catalog/publishers.json"
LOCK_FILE="${ROOT}/vsp.lock.json"

CAT_EXT_PARSED="${TMP_WORK}/extensions.json"
CAT_POLICY_PARSED="${TMP_WORK}/policy.json"

if [[ -f "${CAT_EXT_JSONC}" ]]; then
  if parse_jsonc_object "${CAT_EXT_JSONC}" > "${CAT_EXT_PARSED}"; then
    cat_issues="$(jq -r '
      .extensions as $all
      | $all | to_entries[]
      | .key as $k | .value as $v
      | ($k | split(".")[0]) as $prefix
      | (if $k != ($k | ascii_downcase) then "non-lowercase catalog key: \($k)" else empty end),
        (if $v.publisher != $prefix then "publisher prefix mismatch for \($k): publisher=\($v.publisher) expected=\($prefix)" else empty end),
        (if (["active","superseded","removed","compromised","retired"] | index($v.status)) == null then "invalid status for \($k): \($v.status)" else empty end),
        (if $v.status == "superseded" and (($v.replacedBy // "") == "" or ($all[$v.replacedBy].status // "") != "active") then "superseded \($k) missing active replacedBy" else empty end)
    ' "${CAT_EXT_PARSED}")"
    if [[ -n "${cat_issues}" ]]; then
      while IFS= read -r line; do
        [[ -n "${line}" ]] && err "catalog/extensions.jsonc: ${line}"
      done <<< "${cat_issues}"
    fi

    if [[ "${PACK_COUNT}" -gt 0 ]]; then
      ACTIVE_PACK_IDS_JSON="$(jq '[ .[] | (.ext_ws + .ext_pr)[] | ascii_downcase ] | unique | sort' "${PACK_BUNDLE}")"
      UNWANTED_PACK_IDS_JSON="$(jq '[ .[] | .ext_unw[] | ascii_downcase ] | unique | sort' "${PACK_BUNDLE}")"

      parity_err="$(jq -r --argjson used "${ACTIVE_PACK_IDS_JSON}" --argjson unw "${UNWANTED_PACK_IDS_JSON}" '
        .extensions as $all
        | ([ $used[] | select(($all[.].status // "") != "active") | "pack extension not active in catalog: \(.)" ])
          + ([ $all | to_entries[] | select(.value.status == "active") | .key as $k | select(($used | index($k)) == null) | "orphan active catalog entry unreferenced by any pack: \($k)" ])
          + ([ $unw[] | . as $u | select(($all | has($u)) | not) | "pack unwanted extension missing from catalog: \($u)" ])
        | .[]
      ' "${CAT_EXT_PARSED}")"
      if [[ -n "${parity_err}" ]]; then
        while IFS= read -r line; do
          [[ -n "${line}" ]] && err "${line}"
        done <<< "${parity_err}"
      fi

      if [[ -f "${CAT_PUB}" ]]; then
        expected_pubs="$(printf '%s\n' "${ACTIVE_PACK_IDS_JSON}" | jq -r '.[] | split(".")[0]' | LC_ALL=C sort -u)"
        actual_pubs="$(jq -r '.publishers[]' "${CAT_PUB}")"
        actual_pubs_sorted="$(printf '%s\n' "${actual_pubs}" | LC_ALL=C tr '[:upper:]' '[:lower:]' | LC_ALL=C sort -u)"
        if [[ "${actual_pubs}" != "${actual_pubs_sorted}" ]]; then
          err "catalog/publishers.json is not strictly lowercase, unique, and LC_ALL=C sorted"
        fi
        if [[ "${actual_pubs_sorted}" != "${expected_pubs}" ]]; then
          diff_out="$(diff -u <(printf '%s\n' "${expected_pubs}") <(printf '%s\n' "${actual_pubs_sorted}") || true)"
          err "catalog/publishers.json drifted from active pack publishers:\n${diff_out}"
        fi
      fi
    fi
  else
    err "catalog/extensions.jsonc: failed JSONC parse"
  fi
fi

# Require vsp.lock.json to exist and pass schema/hash/URL checks (fail closed).
if [[ ! -f "${LOCK_FILE}" || ! -r "${LOCK_FILE}" ]]; then
  err "vsp.lock.json is missing or unreadable"
else
  lock_errs="$(jq -r '
    (.extensions // {}) | to_entries[]
    | .key as $k | .value as $v
    | (if $k != ($k | ascii_downcase) then "non-lowercase lock key: \($k)" else empty end),
      (if ($v.tier == 1 and ($v.status // "") == "verified") then
         (if ($v.targets // null) != null then
            ($v.targets | to_entries[] | select((.value.sha256 // "") | test("^[0-9a-f]{64}$") | not) | "invalid sha256 for lock \($k).\(.key)")
          elif (($v.sha256 // "") | test("^[0-9a-f]{64}$") | not) then
            "invalid sha256 for lock \($k)"
          else empty end)
       else empty end)
  ' "${LOCK_FILE}")"
  if [[ -n "${lock_errs}" ]]; then
    while IFS= read -r line; do
      [[ -n "${line}" ]] && err "vsp.lock.json: ${line}"
    done <<< "${lock_errs}"
  fi
  while IFS=$'\t' read -r lk lu; do
    [[ -n "${lk}" && -n "${lu}" ]] || continue
    if ! validate_marketplace_vsix_url "${lu}"; then
      err "vsp.lock.json: invalid or non-Marketplace vsixUrl for ${lk}: ${lu}"
    fi
  done < <(jq -r '
    (.extensions // {}) | to_entries[]
    | .key as $k | .value as $v
    | (if ($v.vsixUrl // "") != "" then "\($k)\t\($v.vsixUrl)" else empty end),
      (($v.targets // {}) | to_entries[] | select((.value.vsixUrl // "") != "") | "\($k).\(.key)\t\(.value.vsixUrl)")
  ' "${LOCK_FILE}")
fi

# ---------------------------------------------------------------------------
# 4. Pack settings lints + catalog/policy.jsonc scope checks + autonomy deny-list
# ---------------------------------------------------------------------------
UX_KEYS_JSON='[]'
if [[ -f "${ROOT}/packs/crisp.jsonc" ]]; then
  UX_KEYS_JSON="$(parse_jsonc_object "${ROOT}/packs/crisp.jsonc" | jq -S '(.settings.profile // {}) | keys')"
fi

HAS_POLICY=0
if [[ -f "${CAT_POLICY_JSONC}" ]]; then
  if parse_jsonc_object "${CAT_POLICY_JSONC}" > "${CAT_POLICY_PARSED}"; then
    HAS_POLICY=1
  else
    err "catalog/policy.jsonc: failed JSONC parse"
  fi
fi

check_settings_obj() {
  local label="${1}"
  local scope="${2}" # workspace | profile
  local parsed="${3}"

  if ! printf '%s\n' "${parsed}" | check_autonomy_denylist_json "${label}"; then
    FAILED=1
  fi

  if [[ "${scope}" == "workspace" ]]; then
    local ws_errs
    ws_errs="$(printf '%s\n' "${parsed}" | jq -r --argjson ux "${UX_KEYS_JSON}" '
      (if has("editor.defaultFormatter") then "top-level editor.defaultFormatter forbidden in workspace settings (scope inside [lang])" else empty end),
      (keys[] | select(. as $k | $ux | index($k) != null) | "personal UX key forbidden in workspace settings: \(.)"),
      (."files.watcherExclude" // {} | keys[] | select(endswith("/**") | not) | "files.watcherExclude missing trailing /** : \(.)"),
      (tostring | if test("/opt/homebrew/|/usr/local/opt/|/Users/|\\$\\{command:jenv\\.javaHome\\}") then "hardcoded host path or broken jenv command found" else empty end)
    ')"
    if [[ -n "${ws_errs}" ]]; then
      while IFS= read -r line; do
        [[ -n "${line}" ]] && err "${label}: ${line}"
      done <<< "${ws_errs}"
    fi
  fi

  if [[ "${HAS_POLICY}" -eq 1 ]]; then
    local sc_errs
    sc_errs="$(printf '%s\n' "${parsed}" | jq -r \
      --slurpfile reg "${CAT_POLICY_PARSED}" \
      --arg scope "${scope}" '
      $reg[0] as $r
      | to_entries[] as $e
      | (if (($r.forbiddenKeys // []) | index($e.key) != null) then
           "forbidden/deprecated VS Code key: \($e.key)"
         else empty end),
        (
          ($r.scopes[$e.key]) as $spec
          | if $spec == null then empty
            else
              (if $scope == "workspace" and ($spec.scope == "machine" or $spec.scope == "profile" or $spec.scope == "application") then
                 "key \($e.key) has scope=\($spec.scope) and is forbidden in workspace settings"
               elif $spec.scope == "application" and ($spec.allowInCompiledProfile == false) then
                 "key \($e.key) is application-scoped and disallowed in compiled packs"
               else empty end),
              (
                ($e.value | type) as $vt
                | if $spec.type == "integer" then
                    if $vt != "number" or (($e.value | floor) != $e.value) then
                      "key \($e.key) expected integer, got \($vt)"
                    else empty end
                  elif ($spec.allowBoolean == true and $vt == "boolean") then empty
                  elif $vt != $spec.type then
                    "key \($e.key) expected \($spec.type), got \($vt)"
                  else empty end
              ),
              (if ($spec.enum // null) != null and (($e.value | type) == "string") and (($spec.enum | index($e.value)) == null) then
                 "key \($e.key) value \($e.value | tojson) not in allowed enum \($spec.enum | tojson)"
               else empty end),
              (if ($spec.valueType // "") == "integer" and (($e.value | type) == "object") then
                 ($e.value | to_entries[] | select((.value | type) != "number" or ((.value | floor) != .value)) | "key \($e.key).\(.key) must be integer")
               else empty end)
            end
        )
    ')"
    if [[ -n "${sc_errs}" ]]; then
      while IFS= read -r line; do
        [[ -n "${line}" ]] && err "${label}: ${line}"
      done <<< "${sc_errs}"
    fi
  fi
}

if [[ "${PACK_COUNT}" -gt 0 ]]; then
  idx=0
  while [[ "${idx}" -lt "${PACK_COUNT}" ]]; do
    pfile="$(jq -r --argjson i "${idx}" '.[$i].file' "${PACK_BUNDLE}")"
    ws_obj="$(jq -c --argjson i "${idx}" '.[$i].ws' "${PACK_BUNDLE}")"
    pr_obj="$(jq -c --argjson i "${idx}" '.[$i].pr' "${PACK_BUNDLE}")"
    [[ "${ws_obj}" != "{}" ]] && check_settings_obj "${pfile} (workspace)" "workspace" "${ws_obj}"
    [[ "${pr_obj}" != "{}" ]] && check_settings_obj "${pfile} (profile)" "profile" "${pr_obj}"
    idx=$((idx + 1))
  done

  # ---------------------------------------------------------------------------
  # 5. Apple jq 1.7.1-safe recursive scalar_leaves + object-vs-leaf collision check
  # ---------------------------------------------------------------------------
  collision_errs="$(jq -r --argjson union_keys "${UNION_KEYS_JSON}" '
    def scalar_leaves:
      def walk($p):
        if type == "object" then
          to_entries[] | .key as $k | .value | walk($p + [$k])
        elif type == "array" then
          if ($p | length == 1) and ($union_keys | index($p[0]) != null) then empty
          else {path: $p, value: .}
          end
        else
          {path: $p, value: .}
        end;
      [walk([])];

    def obj_paths:
      def walk($p):
        if type == "object" then
          (if ($p | length) > 0 then $p else empty end),
          (to_entries[] | .key as $k | .value | walk($p + [$k]))
        else empty end;
      [walk([])];

    (reduce .[] as $m ({}; .[$m.id] = $m.requires)) as $direct
    | def ancestors($id):
        def step($frontier; $seen):
          ([ $frontier[] | ($direct[.] // [])[] | select(. as $n | $seen | index($n) == null) ] | unique) as $next
          | if ($next | length) == 0 then $seen
            else step($next; ($seen + $next) | unique) end;
        step([$id]; []);

    . as $mods
    | [ range(0; length) as $i
        | range($i + 1; length) as $j
        | $mods[$i] as $a
        | $mods[$j] as $b
        | select(($a.kind == "ux" and $b.kind == "ux") | not)
        | select((($a.conflicts | index($b.id)) != null) or (($b.conflicts | index($a.id)) != null) | not)
        | (ancestors($a.id)) as $anc_a
        | (ancestors($b.id)) as $anc_b
        | select((($anc_a | index($b.id)) != null) or (($anc_b | index($a.id)) != null) | not)
        | ("ws", "pr") as $sc
        | ($a[$sc]) as $da
        | ($b[$sc]) as $db
        | ($da | scalar_leaves) as $la
        | ($db | scalar_leaves) as $lb
        | ($da | obj_paths) as $oa
        | ($db | obj_paths) as $ob
        | (
            [ $la[] as $xa
              | $lb[] as $xb
              | select($xa.path == $xb.path and ($xa.value != $xb.value or ($xa.value | type) != ($xb.value | type)))
              | "sibling collision (\($sc)) between \($a.id) and \($b.id) at \($xa.path | join(".")): \($xa.value | tojson) vs \($xb.value | tojson)"
            ]
            +
            [ $la[] as $xa
              | select($ob | any(. == $xa.path))
              | "object-vs-leaf collision (\($sc)) between \($a.id) (leaf) and \($b.id) (object) at \($xa.path | join("."))"
            ]
            +
            [ $lb[] as $xb
              | select($oa | any(. == $xb.path))
              | "object-vs-leaf collision (\($sc)) between \($a.id) (object) and \($b.id) (leaf) at \($xb.path | join("."))"
            ]
          )[]
      ] | .[]
  ' "${PACK_BUNDLE}")"

  if [[ -n "${collision_errs}" ]]; then
    while IFS= read -r line; do
      [[ -n "${line}" ]] && err "${line}"
    done <<< "${collision_errs}"
  fi
fi

# ---------------------------------------------------------------------------
# 6. Check presets.jsonc, local exports/ (if present), & tracked/staged security
# ---------------------------------------------------------------------------
if [[ -f "${ROOT}/presets.jsonc" ]]; then
  if presets_parsed="$(parse_jsonc_object "${ROOT}/presets.jsonc")"; then
    if ! printf '%s\n' "${presets_parsed}" | jq '.presets // {}' | check_autonomy_denylist_json "presets.jsonc"; then
      FAILED=1
    fi
  else
    err "presets.jsonc: failed JSONC parse"
  fi
fi

for bundle in "${ROOT}"/exports/*.code-profile; do
  [[ -f "${bundle}" && ! -L "${bundle}" ]] || continue
  if ! jq '.settings // {}' "${bundle}" | check_autonomy_denylist_json "${bundle}"; then
    FAILED=1
  fi
done

# Check forbidden security-bypass paths unconditionally.
for bad_path in agents .agents/settings.local.json; do
  if [[ -e "${ROOT}/${bad_path}" || -L "${ROOT}/${bad_path}" ]]; then
    err "forbidden security-bypass file exists in repo: ${bad_path}"
  fi
done

_scan_autonomy_config_file() {
  local root_canon="${1}"
  local abs_cfg="${2}"
  local cfg_label="${3}"
  local scan_target="${abs_cfg}"

  if [[ -L "${abs_cfg}" ]]; then
    if ! scan_target="$(canonical_path "${abs_cfg}" 2>"${TMP_WORK}/cfg.err")" \
       || ! check_path_contained "${root_canon}" "${abs_cfg}" 2>>"${TMP_WORK}/cfg.err"; then
      err "${cfg_label}: symlink escapes repository root or cannot be resolved: $(cat "${TMP_WORK}/cfg.err")"
      return 0
    fi
    if [[ ! -e "${scan_target}" ]]; then
      err "${cfg_label}: dangling symlink under config directory (fail-closed)"
      return 0
    fi
    if [[ ! -f "${scan_target}" ]]; then
      err "${cfg_label}: symlink target under config directory is not a regular file (fail-closed)"
      return 0
    fi
  elif [[ ! -f "${abs_cfg}" ]]; then
    return 0
  fi

  local parsed_cfg=""
  if parsed_cfg="$(parse_jsonc_object "${scan_target}" 2>"${TMP_WORK}/cfg.err")"; then
    printf '%s\n' "${parsed_cfg}" | check_autonomy_denylist_json "${cfg_label}" || FAILED=1
  else
    err "${cfg_label}: failed JSON/JSONC parse during autonomy scan: $(cat "${TMP_WORK}/cfg.err")"
  fi
}

# Parsed-config autonomy scan on tracked .agents/.vscode/.claude JSON/JSONC (supports git worktrees and staged checkout-index copies).
if ! ROOT_CANON="$(canonical_path "${ROOT}" 2>"${TMP_WORK}/cfg.err")"; then
  err "failed to resolve canonical repository root '${ROOT}': $(cat "${TMP_WORK}/cfg.err")"
elif [[ -e "${ROOT}/.git" ]] && command -v git >/dev/null 2>&1; then
  while IFS= read -r cfg; do
    [[ -n "${cfg}" && ( -f "${ROOT}/${cfg}" || -L "${ROOT}/${cfg}" ) ]] || continue
    case "${cfg}" in
      .agents/*.json|.agents/*.jsonc|.vscode/*.json|.vscode/*.jsonc|.claude/*.json|.claude/*.jsonc)
        _scan_autonomy_config_file "${ROOT_CANON}" "${ROOT}/${cfg}" "${cfg}"
        ;;
    esac
  done < <(git -C "${ROOT}" ls-files)
elif [[ "${VSPCLI_STAGED_TREE:-0}" == "1" ]]; then
  staged_dir_queue=()
  staged_visited_dirs=""
  for cfg_dir in .agents .vscode .claude; do
    cfg_base="${ROOT}/${cfg_dir}"
    if [[ -L "${cfg_base}" ]]; then
      if ! dir_canon="$(canonical_path "${cfg_base}" 2>"${TMP_WORK}/cfg.err")" \
         || ! check_path_contained "${ROOT_CANON}" "${cfg_base}" 2>>"${TMP_WORK}/cfg.err"; then
        err "${cfg_dir}: symlink escapes staged root or cannot be resolved: $(cat "${TMP_WORK}/cfg.err")"
        continue
      fi
      if [[ ! -d "${dir_canon}" ]]; then
        err "${cfg_dir}: symlink under staged tree is dangling or not a directory (fail-closed)"
        continue
      fi
      staged_dir_queue+=("${dir_canon}")
    elif [[ -d "${cfg_base}" ]]; then
      if dir_canon="$(canonical_path "${cfg_base}" 2>"${TMP_WORK}/cfg.err")"; then
        staged_dir_queue+=("${dir_canon}")
      else
        err "${cfg_dir}: failed to resolve directory: $(cat "${TMP_WORK}/cfg.err")"
      fi
    fi
  done

  q_idx=0
  while [[ "${q_idx}" -lt "${#staged_dir_queue[@]}" ]]; do
    cur_dir="${staged_dir_queue[${q_idx}]}"
    q_idx=$((q_idx + 1))
    case $'\n'"${staged_visited_dirs}"$'\n' in
      *$'\n'"${cur_dir}"$'\n'*) continue ;;
    esac
    staged_visited_dirs="${staged_visited_dirs}"$'\n'"${cur_dir}"

    while IFS= read -r abs_cfg; do
      [[ -n "${abs_cfg}" ]] || continue
      cfg="${abs_cfg#"${ROOT_CANON}/"}"
      if [[ -L "${abs_cfg}" ]]; then
        if ! link_canon="$(canonical_path "${abs_cfg}" 2>"${TMP_WORK}/cfg.err")" \
           || ! check_path_contained "${ROOT_CANON}" "${abs_cfg}" 2>>"${TMP_WORK}/cfg.err"; then
          err "${cfg}: symlink escapes staged root or cannot be resolved: $(cat "${TMP_WORK}/cfg.err")"
          continue
        fi
        if [[ ! -e "${link_canon}" ]]; then
          err "${cfg}: dangling symlink under staged config directory (fail-closed)"
          continue
        fi
        if [[ -d "${link_canon}" ]]; then
          case "${abs_cfg}" in
            *.json|*.jsonc)
              err "${cfg}: config symlink resolves to directory (fail-closed)"
              ;;
            *)
              staged_dir_queue+=("${link_canon}")
              ;;
          esac
          continue
        fi
        case "${abs_cfg}" in
          *.json|*.jsonc)
            _scan_autonomy_config_file "${ROOT_CANON}" "${abs_cfg}" "${cfg}"
            ;;
          *)
            case "${link_canon}" in
              *.json|*.jsonc)
                _scan_autonomy_config_file "${ROOT_CANON}" "${abs_cfg}" "${cfg}"
                ;;
            esac
            ;;
        esac
      elif [[ -f "${abs_cfg}" ]]; then
        _scan_autonomy_config_file "${ROOT_CANON}" "${abs_cfg}" "${cfg}"
      fi
    done < <(
      LC_ALL=C find "${cur_dir}" \( \( -type f \( -name '*.json' -o -name '*.jsonc' \) \) -o -type l \) -print | LC_ALL=C sort
    )
  done
fi

# Check for broken symlinks anywhere in repo (excluding .git, .cache, target, dist).
while IFS= read -r link; do
  [[ -n "${link}" ]] || continue
  if [[ ! -e "${link}" ]]; then
    err "broken symlink: ${link}"
  fi
done < <(find "${ROOT}" \( -path "${ROOT}/.git" -o -path "${ROOT}/.cache" -o -path "${ROOT}/target" -o -path "${ROOT}/dist" \) -prune -o -type l -print 2>/dev/null)

# Run Rust docs policy sync check if docs/rust.md and AGENTS.md exist in ROOT.
if [[ -f "${ROOT}/docs/rust.md" && -f "${ROOT}/AGENTS.md" && -f "${LIB_DIR}/apply-rust-policy.sh" ]]; then
  if ! VSPCLI_ROOT="${ROOT}" "${BASH}" "${LIB_DIR}/apply-rust-policy.sh" --check >/dev/null 2>"${TMP_WORK}/rust-pol.err"; then
    err "rust-docs policy out of sync: $(cat "${TMP_WORK}/rust-pol.err")"
  fi
fi

if [[ "${FAILED}" -ne 0 ]]; then
  echo "validate-json: one or more checks failed" >&2
  exit 1
fi

echo "validate-json: validated ${CHECKED} files and all catalog/pack/security invariants successfully"
exit 0
