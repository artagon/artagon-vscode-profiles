#!/usr/bin/env bash
# run.sh — Hermetic offline test runner (smoke checks + full BATS suite) against compiled `vsp`.
# Isolates HOME, XDG_CONFIG_HOME, XDG_STATE_HOME, VSCODE_USER_DIR,
# VSCODE_EXT_CACHE_DIR, ARTAGON_VSCODE_PINS_FILE, and blocks live curl calls
# BEFORE invoking any script or binary.
set -euo pipefail

ROOT="$(CDPATH='' cd -- "$(dirname -- "${0}")/../.." && pwd -P)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/vscode-tests-XXXXXX")"
trap 'rm -rf "${TMP}"' EXIT

log()  { printf '%s\n' "TEST: ${*}"; }
fail() { printf 'ERROR: %s\n' "${*}" >&2; exit 1; }

# Preserve real Cargo/Rustup paths before isolating HOME (for rust-docs-strict-gate.bats).
export CARGO_HOME="${CARGO_HOME:-${HOME}/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-${HOME}/.rustup}"

# Resolve compiled Rust `vsp` binary before mutating PATH.
vsp_bin=""
for _cand in "${VSP_BIN:-}" "${ROOT}/target/release/vsp" "${ROOT}/target/debug/vsp"; do
  [[ -n "${_cand}" ]] || continue
  if [[ "${_cand}" != */* ]]; then
    _cand="$(command -v -- "${_cand}" 2>/dev/null || true)"
  fi
  if [[ -n "${_cand}" && -x "${_cand}" && ! -d "${_cand}" ]]; then
    vsp_bin="${_cand}"
    break
  fi
done
[[ -n "${vsp_bin}" ]] || fail "compiled Rust vsp binary not found (build with 'cargo build --bin vsp' or set VSP_BIN)"
export VSP_BIN="${vsp_bin}"

export HOME="${TMP}/home"
export XDG_CONFIG_HOME="${TMP}/xdg-config"
export XDG_STATE_HOME="${TMP}/xdg-state"
export XDG_CACHE_HOME="${TMP}/xdg-cache"
export VSCODE_USER_DIR="${TMP}/vscode/User"
export VSCODE_EXT_CACHE_DIR="${TMP}/ext-cache"
export VSCODE_VSIX_CACHE_DIR="${TMP}/vsix-cache"
export ARTAGON_VSCODE_TEST_RUNNING=0
export VSCODE_EXTENSION_INSTALL_DELAY=0

mkdir -p "${HOME}" "${XDG_CONFIG_HOME}" "${XDG_STATE_HOME}" "${XDG_CACHE_HOME}" \
  "${VSCODE_USER_DIR}/globalStorage" "${VSCODE_USER_DIR}/profiles/sentinel00" "${VSCODE_EXT_CACHE_DIR}" "${VSCODE_VSIX_CACHE_DIR}"
printf '{"sentinel":true}\n' > "${VSCODE_USER_DIR}/profiles/sentinel00/settings.json"
printf 'outer-cache-sentinel\n' > "${VSCODE_EXT_CACHE_DIR}/__sentinel__"

export ARTAGON_VSCODE_PINS_FILE="${TMP}/empty-pins.json"
printf '{"version":1,"pins":{}}\n' > "${ARTAGON_VSCODE_PINS_FILE}"

# Install fail-closed curl stub + mocked VS Code CLI on PATH.
MOCK_BIN="${TMP}/bin"
CODE_LOG="${TMP}/code.log"
mkdir -p "${MOCK_BIN}"

cat > "${MOCK_BIN}/curl" <<'STUB'
#!/bin/sh
echo "ERROR: unexpected live curl call in offline run.sh: $*" >&2
exit 99
STUB
chmod 0755 "${MOCK_BIN}/curl"

cat > "${MOCK_BIN}/code" <<'EOF'
#!/usr/bin/env bash
profile="default"
action="open"
install_exts=()
uninstall_exts=()
while [[ $# -gt 0 ]]; do
  case "${1}" in
    --version)               printf '1.151.0\n0000000\narm64\n'; exit 0 ;;
    --user-data-dir)         shift 2 ;;
    --user-data-dir=*)       shift ;;
    --profile)               profile="${2}"; shift 2 ;;
    --profile=*)             profile="${1#*=}"; shift ;;
    --install-extension)     action="install"; install_exts+=("${2}"); shift 2 ;;
    --install-extension=*)   action="install"; install_exts+=("${1#*=}"); shift ;;
    --uninstall-extension)   action="uninstall"; uninstall_exts+=("${2}"); shift 2 ;;
    --uninstall-extension=*) action="uninstall"; uninstall_exts+=("${1#*=}"); shift ;;
    --list-extensions)       action="list"; shift ;;
    --show-versions)         shift ;;
    --new-window)            shift ;;
    *)                       shift ;;
  esac
done
timestamp="$(date '+%H:%M:%S')"
case "${action}" in
  install)
    for one_ext in "${install_exts[@]+"${install_exts[@]}"}"; do
      echo "${timestamp} action=install profile=${profile} ext=${one_ext}" >> "${CODE_LOG}"
    done
    ;;
  uninstall)
    for one_ext in "${uninstall_exts[@]+"${uninstall_exts[@]}"}"; do
      echo "${timestamp} action=uninstall profile=${profile} ext=${one_ext}" >> "${CODE_LOG}"
    done
    ;;
  list) ;;
  *)    echo "${timestamp} action=open profile=${profile}" >> "${CODE_LOG}" ;;
esac
exit 0
EOF
chmod 0755 "${MOCK_BIN}/code"
export PATH="${MOCK_BIN}:${PATH}"
export CODE_LOG

log "validate-json.sh + check-ux-symmetry.sh + rust policy + vsp dev {validate,docs,golden}"
"${BASH}" "${ROOT}/scripts/validate-json.sh" >/dev/null
"${BASH}" "${ROOT}/scripts/tests/check-ux-symmetry.sh" >/dev/null
"${BASH}" "${ROOT}/scripts/lib/apply-rust-policy.sh" --check >/dev/null
"${VSP_BIN}" --catalog "${ROOT}" dev docs --check >/dev/null
"${VSP_BIN}" --catalog "${ROOT}" dev validate >/dev/null
"${VSP_BIN}" --catalog "${ROOT}" dev golden --check >/dev/null

log "vspcli unconditional Rust shim lists all 15 canonical recipes (VSP_USE_RUST_SHIM unset)"
unset VSP_USE_RUST_SHIM
list_out="$("${BASH}" "${ROOT}/scripts/vspcli" --list)"
list_count="$(printf '%s\n' "${list_out}" | wc -l | tr -d ' ')"
[[ "${list_count}" -eq 15 ]] || fail "Expected 15 recipes from vspcli --list, saw ${list_count}"

log "vsp dev dist emits 15 canonical bundles, 22 legacy aliases, SHA256SUMS, and protected invariants"
SMOKE_DIST="${TMP}/smoke-dist"
"${VSP_BIN}" --catalog "${ROOT}" dev dist --out "${SMOKE_DIST}" >/dev/null
[[ -s "${SMOKE_DIST}/java-maven.code-profile" ]] || fail "Expected ${SMOKE_DIST}/java-maven.code-profile"
[[ -s "${SMOKE_DIST}/SHA256SUMS" ]] || fail "Expected ${SMOKE_DIST}/SHA256SUMS"
sums_count="$(wc -l < "${SMOKE_DIST}/SHA256SUMS" | tr -d ' ')"
[[ "${sums_count}" -eq 37 ]] || fail "Expected 37 SHA256SUMS entries, saw ${sums_count}"
cmp -s "${SMOKE_DIST}/ai-copilot.code-profile" "${SMOKE_DIST}/ai-profile-crisp.code-profile" \
  || fail "ai-profile-crisp.code-profile must match ai-copilot.code-profile"
cmp -s "${SMOKE_DIST}/ai-copilot.code-profile" "${SMOKE_DIST}/ai-profile-retina.code-profile" \
  || fail "ai-profile-retina.code-profile must match ai-copilot.code-profile"

for bundle in "${SMOKE_DIST}"/*.code-profile; do
  jq -e '
    .settings."security.workspace.trust.untrustedFiles" == "prompt"
    and .settings."workbench.sideBar.location" == "left"
    and .settings."telemetry.telemetryLevel" == "off"
    and .settings."editor.hover.enabled" == "on"
  ' "${bundle}" >/dev/null || fail "Protected baseline invariant violated in ${bundle}"
done

log "extension-id allowlist rejects injection-shaped values across vsp sync --from and vspcli --install-ext"
INJ_ID='evil; rm -rf /tmp/x'
INJ_BUNDLE="${TMP}/injection.code-profile"
printf '{"settings":{},"extensions":{"enabled":["%s"]}}\n' "${INJ_ID}" > "${INJ_BUNDLE}"
set +e
out_b="$("${VSP_BIN}" sync --from "${INJ_BUNDLE}" -p "inj-prof" 2>&1)"
rc_b=$?
set -e
[[ "${rc_b}" -ne 0 ]] || fail "vsp sync --from accepted injection id"
[[ "${out_b}" == *'invalid'* || "${out_b}" == *'rejected'* || "${out_b}" == *'extension'* ]] \
  || fail "Unexpected error message from vsp sync --from: ${out_b}"

set +e
out_c="$("${BASH}" "${ROOT}/scripts/vspcli" --install-ext "ai" "${INJ_ID}" 2>&1)"
rc_c=$?
set -e
[[ "${rc_c}" -ne 0 ]] || fail "vspcli --install-ext accepted injection id"
[[ "${out_c}" == *'invalid'* || "${out_c}" == *'rejected'* || "${out_c}" == *'extension'* ]] \
  || fail "Unexpected error message from vspcli --install-ext: ${out_c}"

log "rand_hex_8 pure POSIX dd+od fallback works when openssl fails (zero Python)"
STUB_OPENSSL="${TMP}/stub-openssl"
mkdir -p "${STUB_OPENSSL}"
cat > "${STUB_OPENSSL}/openssl" <<'EOF'
#!/bin/sh
exit 1
EOF
chmod 0755 "${STUB_OPENSSL}/openssl"
out_hex="$(PATH="${STUB_OPENSSL}:${PATH}" "${BASH}" -c "source '${ROOT}/scripts/lib/common.sh'; rand_hex_8")"
[[ "${out_hex}" =~ ^[0-9a-f]{8}$ ]] || fail "Expected 8-hex fallback from rand_hex_8, got: ${out_hex}"

log "outer sentinel profile and cache file preserved untouched"
[[ "$(jq -r '.sentinel' "${VSCODE_USER_DIR}/profiles/sentinel00/settings.json")" == "true" ]] \
  || fail "Outer sentinel profile settings.json was clobbered"
[[ "$(cat "${VSCODE_EXT_CACHE_DIR}/__sentinel__")" == "outer-cache-sentinel" ]] \
  || fail "Outer cache sentinel was clobbered"

log "All smoke tests passed."

log "==> Running BATS suite (scripts/tests/bats/*.bats)..."
if ! command -v bats >/dev/null 2>&1; then
  fail "bats is required on PATH (install: brew install bats-core or apt-get install bats)"
fi

bats_files=("${ROOT}"/scripts/tests/bats/*.bats)
[[ "${#bats_files[@]}" -gt 0 ]] || fail "no BATS files found under scripts/tests/bats/"

if ! bats "${bats_files[@]}"; then
  fail "BATS suite failed"
fi

log "All BATS tests passed."
