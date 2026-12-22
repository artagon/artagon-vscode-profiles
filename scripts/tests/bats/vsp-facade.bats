#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

setup() {
  setup_hermetic_env
}

teardown() {
  unset VSP_FORCE_BASH XDG_BIN_HOME
  if [[ -n "${TEST_TMP:-}" ]] && [[ "${TEST_TMP}" != "${BATS_TEST_TMPDIR:-}" ]]; then
    rm -rf "${TEST_TMP}"
  fi
  export PATH="${REAL_ORIG_PATH}"
}

vsp() {
  "${REPO_ROOT}/bin/vsp" "${@+"${@}"}"
}

@test "facade: bin/vsp and scripts/vspcli are executable unconditional shims strictly <= 400 LOC" {
  [[ -x "${REPO_ROOT}/bin/vsp" ]]
  [[ -x "${SCRIPTS_DIR}/vspcli" ]]
  loc_vsp="$(wc -l < "${REPO_ROOT}/bin/vsp" | tr -d ' ')"
  loc_vspcli="$(wc -l < "${SCRIPTS_DIR}/vspcli" | tr -d ' ')"
  [[ "${loc_vsp}" -le 400 ]]
  [[ "${loc_vspcli}" -le 400 ]]
}

@test "facade: VSP_FORCE_BASH=1 fails closed with exit 4 on bin/vsp and scripts/vspcli" {
  run --separate-stderr env VSP_FORCE_BASH=1 "${REPO_ROOT}/bin/vsp" --version
  [[ "${status}" -eq 4 ]]
  [[ "${stderr}" == *"VSP_FORCE_BASH=1 is no longer supported"* ]]

  run --separate-stderr env VSP_FORCE_BASH=1 "${SCRIPTS_DIR}/vspcli" --list
  [[ "${status}" -eq 4 ]]
  [[ "${stderr}" == *"VSP_FORCE_BASH=1 is no longer supported"* ]]
}

@test "facade: relative symlink chain resolves compiled vsp for --help, --version, and self path" {
  hop_dir="${TEST_TMP}/hop dir"
  bin_dir="${TEST_TMP}/my bin"
  mkdir -p "${hop_dir}" "${bin_dir}"
  hop_phys="$(CDPATH='' cd -P -- "${hop_dir}" && pwd -P)"
  repo_phys="$(CDPATH='' cd -P -- "${REPO_ROOT}" && pwd -P)"
  up_prefix="$(printf '%s' "${hop_phys#/}" | awk -F/ '{for (i=1; i<=NF; i++) printf "../"}')"
  rel_target="${up_prefix}${repo_phys#/}/bin/vsp"
  ln -s "${rel_target}" "${hop_dir}/vsp-link"
  ln -s "../hop dir/vsp-link" "${bin_dir}/vsp"

  vsp_phys="$(CDPATH='' cd -P -- "$(dirname -- "${VSP_BIN}")" && pwd -P)/$(basename -- "${VSP_BIN}")"

  run env PATH="${bin_dir}:${PATH}" vsp --help
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"sync"* ]]
  [[ "${output}" == *"diff"* ]]

  run env PATH="${bin_dir}:${PATH}" vsp --version
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"vsp 3.2.0"* ]]

  run env PATH="${bin_dir}:${PATH}" vsp self path
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == "${vsp_phys}" ]]
}

@test "facade: self install and self uninstall manage owned links and refuse foreign/dangling links and regular files" {
  export XDG_BIN_HOME="${TEST_TMP}/local-bin"
  vsp_phys="$(CDPATH='' cd -P -- "$(dirname -- "${VSP_BIN}")" && pwd -P)/$(basename -- "${VSP_BIN}")"

  run vsp self install
  [[ "${status}" -eq 0 ]]
  [[ -L "${XDG_BIN_HOME}/vsp" ]]
  [[ "$(readlink "${XDG_BIN_HOME}/vsp")" == "${vsp_phys}" ]]

  run vsp self uninstall
  [[ "${status}" -eq 0 ]]
  [[ ! -e "${XDG_BIN_HOME}/vsp" && ! -L "${XDG_BIN_HOME}/vsp" ]]

  # Owned indirect alias to compiled vsp is accepted and replaced cleanly.
  alias_link="${TEST_TMP}/vsp-alias"
  ln -s "${vsp_phys}" "${alias_link}"
  ln -s "${alias_link}" "${XDG_BIN_HOME}/vsp"
  run vsp self install
  [[ "${status}" -eq 0 ]]
  [[ "$(readlink "${XDG_BIN_HOME}/vsp")" == "${vsp_phys}" ]]

  run vsp self uninstall
  [[ "${status}" -eq 0 ]]
  [[ ! -e "${XDG_BIN_HOME}/vsp" && ! -L "${XDG_BIN_HOME}/vsp" ]]

  # Foreign live symlink: install refuses (exit 5); uninstall skips cleanly and leaves target untouched.
  foreign_bin="${TEST_TMP}/other-tool-vsp"
  printf '#!/bin/sh\n' > "${foreign_bin}"
  chmod 0755 "${foreign_bin}"
  ln -s "${foreign_bin}" "${XDG_BIN_HOME}/vsp"

  run --separate-stderr vsp self install
  [[ "${status}" -eq 5 ]]
  [[ "${stderr}" == *"not this vsp installation"* ]]
  [[ -L "${XDG_BIN_HOME}/vsp" ]]
  [[ "$(readlink "${XDG_BIN_HOME}/vsp")" == "${foreign_bin}" ]]

  run vsp self uninstall
  [[ "${status}" -eq 0 ]]
  [[ -L "${XDG_BIN_HOME}/vsp" ]]
  [[ "$(readlink "${XDG_BIN_HOME}/vsp")" == "${foreign_bin}" ]]

  # Dangling foreign symlink: install refuses (exit 5); uninstall skips cleanly and leaves untouched.
  dangling_target="${TEST_TMP}/missing-dir/other-vsp"
  ln -sfn "${dangling_target}" "${XDG_BIN_HOME}/vsp"

  run --separate-stderr vsp self install
  [[ "${status}" -eq 5 ]]
  [[ "${stderr}" == *"not this vsp installation"* ]]
  [[ -L "${XDG_BIN_HOME}/vsp" ]]
  [[ "$(readlink "${XDG_BIN_HOME}/vsp")" == "${dangling_target}" ]]

  run vsp self uninstall
  [[ "${status}" -eq 0 ]]
  [[ -L "${XDG_BIN_HOME}/vsp" ]]
  [[ "$(readlink "${XDG_BIN_HOME}/vsp")" == "${dangling_target}" ]]

  # Regular file: install and uninstall both refuse (exit 5) and leave file untouched.
  rm -f "${XDG_BIN_HOME}/vsp"
  printf '#!/bin/sh\n' > "${XDG_BIN_HOME}/vsp"
  run vsp self install
  [[ "${status}" -eq 5 ]]
  [[ -f "${XDG_BIN_HOME}/vsp" && ! -L "${XDG_BIN_HOME}/vsp" ]]

  run vsp self uninstall
  [[ "${status}" -eq 5 ]]
  [[ -f "${XDG_BIN_HOME}/vsp" && ! -L "${XDG_BIN_HOME}/vsp" ]]
}

@test "facade: vsp use <profile> [path] aligns cleanly with vsp open -p <profile> [path]" {
  mock_bin="${TEST_TMP}/open-use-bin"
  mkdir -p "${mock_bin}"
  open_log="${TEST_TMP}/open-use.log"
  cat > "${mock_bin}/code" <<'MOCK'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${OPEN_LOG}"
MOCK
  chmod 0755 "${mock_bin}/code"
  ws="$(make_workspace use-ws Cargo.toml)"
  ws_phys="$(CDPATH='' cd -P -- "${ws}" && pwd -P)"

  run vsp use --help
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"Usage: vsp use"* ]]

  run --separate-stderr vsp use
  [[ "${status}" -eq 4 ]]

  run env PATH="${mock_bin}:${PATH}" OPEN_LOG="${open_log}" "${REPO_ROOT}/bin/vsp" use rust "${ws}"
  [[ "${status}" -eq 0 ]]
  run env PATH="${mock_bin}:${PATH}" OPEN_LOG="${open_log}" "${REPO_ROOT}/bin/vsp" open -p rust "${ws}"
  [[ "${status}" -eq 0 ]]

  line1="$(sed -n '1p' "${open_log}")"
  line2="$(sed -n '2p' "${open_log}")"
  [[ "${line1}" == *"--profile"* && "${line1}" == *"rust"* && ( "${line1}" == *"${ws}"* || "${line1}" == *"${ws_phys}"* ) ]]
  [[ "${line1}" == "${line2}" ]]
}

@test "facade: sync and diff with no selector exit 4 and never mutate cwd" {
  ws="$(make_workspace no-sel Cargo.toml)"

  run bash -c 'cd "$1" && "$2" sync' _ "${ws}" "${REPO_ROOT}/bin/vsp"
  [[ "${status}" -eq 4 ]]
  [[ "${output}" == *"explicit"* && "${output}" == *"selector"* ]]
  [[ ! -d "${ws}/.vscode" ]]

  run bash -c 'cd "$1" && "$2" diff' _ "${ws}" "${REPO_ROOT}/bin/vsp"
  [[ "${status}" -eq 4 ]]
  [[ "${output}" == *"explicit"* && "${output}" == *"selector"* ]]
  [[ ! -d "${ws}/.vscode" ]]
}

@test "facade: detect and diff are strictly read-only and never create .vscode/" {
  ws="$(make_workspace rust-ro Cargo.toml)"

  run vsp detect "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"rust"* ]]
  [[ ! -d "${ws}/.vscode" ]]

  run vsp diff --preset rust --check "${ws}"
  [[ "${status}" -eq 3 ]]
  [[ ! -d "${ws}/.vscode" ]]
}

@test "facade: list, show, and dev docs --check succeed" {
  run vsp list
  [[ "${status}" -eq 0 ]]
  count="$(printf '%s\n' "${output}" | wc -l | tr -d ' ')"
  [[ "${count}" -eq 15 ]]
  [[ "${output}" == *"rust"* ]]
  [[ "${output}" == *"ai-copilot"* ]]

  run vsp show ai
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"Preset: ai"* ]]
  [[ "${output}" == *"google.google-antigravity"* ]]

  run vsp show nonexistent-profile-xyz
  [[ "${status}" -eq 2 ]]

  run vsp --catalog "${REPO_ROOT}" dev docs --check
  [[ "${status}" -eq 0 ]]
}

@test "facade: sync -p <name> runs Step 0 (reconcile --compromised-only) before settings write and extension installs" {
  mock_bin="${TEST_TMP}/step0-bin"
  install_code_mock "${mock_bin}"
  mv "${mock_bin}/code" "${mock_bin}/code.real"
  cat > "${mock_bin}/code" <<'WRAP'
#!/usr/bin/env bash
set -euo pipefail
settings_count=0
if [[ -d "${VSCODE_USER_DIR}/profiles" ]]; then
  settings_count="$(find "${VSCODE_USER_DIR}/profiles" -name settings.json 2>/dev/null | wc -l | tr -d ' ')"
fi
for arg in "$@"; do
  case "${arg}" in
    --uninstall-extension|--uninstall-extension=*)
      echo "probe=uninstall settings_count=${settings_count}" >> "${CODE_LOG}"
      ;;
    --install-extension|--install-extension=*)
      echo "probe=install settings_count=${settings_count}" >> "${CODE_LOG}"
      ;;
  esac
done
exec "$(dirname -- "$0")/code.real" "$@"
WRAP
  chmod 0755 "${mock_bin}/code"

  data_root="${TEST_TMP}/vscode"
  # Pre-register general-minimal in storage.json (with no settings.json yet) so Step 0 queries its extensions first.
  printf '{"userDataProfiles":[{"name":"general-minimal","location":"aaaa1111"}]}\n' \
    > "${VSCODE_USER_DIR}/globalStorage/storage.json"
  mkdir -p "${VSCODE_USER_DIR}/profiles/aaaa1111"
  # Seed compromised extension + all recipe extensions except the first so Step 2 installs 1 extension fast.
  seeded=("JScearcy.rust-doc-viewer")
  while IFS= read -r eid; do
    [[ -n "${eid}" ]] && seeded+=("${eid}")
  done < <(vsp_run show general-minimal --json | jq -r '.extensions[1:][]')
  seed_code_mock_exts "general-minimal" "${data_root}" -- "${seeded[@]}"

  run vsp sync -p general-minimal --no-rtk --allow-unlocked
  [[ "${status}" -eq 0 ]]

  # Step 0 must uninstall compromised extension BEFORE settings.json exists and BEFORE any install.
  first_probe="$(grep '^probe=' "${CODE_LOG}" | head -n 1)"
  [[ "${first_probe}" == "probe=uninstall settings_count=0" ]]

  first_mut="$(grep -E '^action=(install|uninstall) ' "${CODE_LOG}" | head -n 1)"
  [[ "${first_mut}" == *"action=uninstall profile=general-minimal"* ]]
  [[ "${first_mut}" == *"ext=jscearcy.rust-doc-viewer"* ]]

  # Extension install ran after Step 0, and profile settings.json was written cleanly.
  grep -q '^probe=install ' "${CODE_LOG}"
  [[ -f "${VSCODE_USER_DIR}/profiles/aaaa1111/settings.json" ]]
}

@test "facade: VSP_BIN delegates directly with exact arguments and exit status" {
  stub="${TEST_TMP}/vsp-stub"
  cat > "${stub}" <<'STUB'
#!/usr/bin/env bash
printf 'STUB_CALLED argc=%d args=%s\n' "$#" "$*"
exit 7
STUB
  chmod 0755 "${stub}"

  run env VSP_BIN="${stub}" "${REPO_ROOT}/bin/vsp" doctor "--strict" "two words"
  [[ "${status}" -eq 7 ]]
  [[ "${output}" == "STUB_CALLED argc=3 args=doctor --strict two words" ]]
}

@test "facade: unknown commands and flags exit 4" {
  run vsp --unknown-flag
  [[ "${status}" -eq 4 ]]

  run vsp nonexistent-verb
  [[ "${status}" -eq 4 ]]

  run vsp dev nonexistent-sub
  [[ "${status}" -eq 4 ]]

  run vsp self nonexistent-sub
  [[ "${status}" -eq 4 ]]
}

@test "facade: scripts/vspcli unconditionally delegates with exact argv/exit/compat-env and refuses recursive targets" {
  stub="${TEST_TMP}/vsp-shim-stub"
  cat > "${stub}" <<'STUB'
#!/usr/bin/env bash
printf 'SHIM compat=%s argc=%d args=%s\n' "${VSP_COMPAT_VSPCLI:-unset}" "$#" "$*"
exit 9
STUB
  chmod 0755 "${stub}"

  # Works unconditionally without VSP_USE_RUST_SHIM=1.
  run env -u VSP_USE_RUST_SHIM VSP_BIN="${stub}" "${SCRIPTS_DIR}/vspcli" list "--flag" "two words"
  [[ "${status}" -eq 9 ]]
  [[ "${output}" == "SHIM compat=1 argc=3 args=list --flag two words" ]]

  # Recursion guard refuses direct and symlinked paths to scripts/vspcli or bin/vsp.
  link_vspcli="${TEST_TMP}/link-vspcli"
  link_facade="${TEST_TMP}/link-facade"
  ln -s "${SCRIPTS_DIR}/vspcli" "${link_vspcli}"
  ln -s "${REPO_ROOT}/bin/vsp" "${link_facade}"

  for bad_target in "${SCRIPTS_DIR}/vspcli" "${REPO_ROOT}/bin/vsp" "${link_vspcli}" "${link_facade}"; do
    run --separate-stderr env VSP_BIN="${bad_target}" "${SCRIPTS_DIR}/vspcli" list
    [[ "${status}" -eq 4 ]]
    [[ "${stderr}" == *"refusing recursive"* ]]
  done

  # VSP_BIN and VSP_USE_RUST_SHIM are unset before exec so a wrapper VSP_BIN invoking vspcli cannot loop.
  # Expose compiled VSP_BIN via a temp PATH dir so this passes in CI isolated copies without target/.
  real_vsp_bin="${TEST_TMP}/vsp-shim-path"
  mkdir -p "${real_vsp_bin}"
  ln -s "${VSP_BIN}" "${real_vsp_bin}/vsp"
  wrapper="${TEST_TMP}/vsp-shim-wrapper"
  cat > "${wrapper}" <<WRAP
#!/usr/bin/env bash
set -euo pipefail
printf 'WRAP bin=%s shim=%s compat=%s\n' "\${VSP_BIN:-unset}" "\${VSP_USE_RUST_SHIM:-unset}" "\${VSP_COMPAT_VSPCLI:-unset}"
exec "${SCRIPTS_DIR}/vspcli" --list
WRAP
  chmod 0755 "${wrapper}"

  run env PATH="${real_vsp_bin}:${PATH}" VSP_USE_RUST_SHIM=1 VSP_BIN="${wrapper}" "${SCRIPTS_DIR}/vspcli" --list
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"WRAP bin=unset shim=unset compat=1"* ]]
  [[ "${output}" == *"rust"* ]]
}

@test "facade: bin/vsp resolves relative and symlinked VSP_BIN and refuses recursive delegation cleanly" {
  hop_dir="${TEST_TMP}/hop dir"
  bin_dir="${TEST_TMP}/my bin"
  mkdir -p "${hop_dir}" "${bin_dir}"
  hop_phys="$(CDPATH='' cd -P -- "${hop_dir}" && pwd -P)"
  repo_phys="$(CDPATH='' cd -P -- "${REPO_ROOT}" && pwd -P)"
  up_prefix="$(printf '%s' "${hop_phys#/}" | awk -F/ '{for (i=1; i<=NF; i++) printf "../"}')"
  ln -s "${up_prefix}${repo_phys#/}/bin/vsp" "${hop_dir}/vsp-rel-link"
  ln -s "../hop dir/vsp-rel-link" "${bin_dir}/vsp"
  ln -s "${SCRIPTS_DIR}/vspcli" "${bin_dir}/vspcli-link"

  # Relative path to bin/vsp from repo root must be refused cleanly (exit 4, no loop).
  run --separate-stderr bash -c 'cd "$1" && exec env VSP_BIN="./bin/vsp" "./bin/vsp" --version' _ "${REPO_ROOT}"
  [[ "${status}" -eq 4 ]]
  [[ "${stderr}" == *"refusing recursive VSP_BIN"* ]]

  # Direct path, relative symlink chain (with spaces), PATH-resolved bare name, and vspcli targets must all be refused.
  for bad_target in "${REPO_ROOT}/bin/vsp" "${bin_dir}/vsp" "${SCRIPTS_DIR}/vspcli" "${bin_dir}/vspcli-link"; do
    run --separate-stderr env VSP_BIN="${bad_target}" "${REPO_ROOT}/bin/vsp" --version
    [[ "${status}" -eq 4 ]]
    [[ "${stderr}" == *"refusing recursive VSP_BIN"* ]]
  done

  run --separate-stderr env PATH="${bin_dir}:${PATH}" VSP_BIN="vsp" "${REPO_ROOT}/bin/vsp" --version
  [[ "${status}" -eq 4 ]]
  [[ "${stderr}" == *"refusing recursive VSP_BIN"* ]]

  # Wrapper VSP_BIN calling bin/vsp must not loop because VSP_BIN is unset before exec.
  # Expose compiled VSP_BIN via a temp PATH dir so this passes in CI isolated copies without target/.
  real_vsp_bin="${TEST_TMP}/vsp-facade-path"
  mkdir -p "${real_vsp_bin}"
  ln -s "${VSP_BIN}" "${real_vsp_bin}/vsp"
  wrapper="${TEST_TMP}/vsp-facade-wrapper"
  cat > "${wrapper}" <<WRAP
#!/usr/bin/env bash
set -euo pipefail
printf 'FACADE_WRAP vsp_bin=%s\n' "\${VSP_BIN:-unset}"
exec "${REPO_ROOT}/bin/vsp" --version
WRAP
  chmod 0755 "${wrapper}"

  run env PATH="${real_vsp_bin}:${PATH}" VSP_BIN="${wrapper}" "${REPO_ROOT}/bin/vsp" --version
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"FACADE_WRAP vsp_bin=unset"* ]]
  [[ "${output}" == *"vsp 3.2.0"* ]]
}
