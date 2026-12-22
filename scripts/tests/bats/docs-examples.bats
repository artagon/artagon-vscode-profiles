#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

start_empty_mock_marketplace() {
  local port_file="${TEST_TMP}/doc-mp-port.$$"
  ruby -rsocket -e '
    port_file = ARGV[0]
    srv = TCPServer.new("127.0.0.1", 0)
    File.write(port_file, srv.addr[1].to_s)
    body = "{\"results\":[{\"extensions\":[]}]}"
    loop do
      sock = srv.accept
      req = ""
      while (line = sock.gets)
        req << line
        break if line == "\r\n" || line == "\n"
      end
      if req =~ /Content-Length:\s*(\d+)/i
        sock.read($1.to_i)
      end
      sock.write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}")
      sock.close
    end
  ' "${port_file}" >/dev/null 2>&1 &
  DOC_MP_PID=$!
  local i=0
  while [[ ! -s "${port_file}" && "${i}" -lt 50 ]]; do
    sleep 0.05
    i=$((i + 1))
  done
  local port
  port="$(cat "${port_file}")"
  DOC_MP_URL="http://127.0.0.1:${port}"
}

teardown() {
  if [[ -n "${DOC_MP_PID:-}" ]]; then
    kill "${DOC_MP_PID}" 2>/dev/null || true
    wait "${DOC_MP_PID}" 2>/dev/null || true
    unset DOC_MP_PID
  fi
  unset ARTAGON_VSCODE_DEPRECATION_SEEN ARTAGON_VSCODE_DEPRECATION_ACK \
        ARTAGON_VSCODE_DEPRECATION_SUMMARY ARTAGON_VSCODE_DEPRECATION_COUNT \
        ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER ARTAGON_VSCODE_BYPASS_PINS \
        ARTAGON_VSCODE_ALLOW_TEST_PIN_URL ARTAGON_VSCODE_ALLOW_UNLOCKED \
        ARTAGON_VSCODE_MARKETPLACE_API_URL VSP_MARKETPLACE_API_URL ARTAGON_VSCODE_PINS_FILE \
        FAILING_EXTS VSCODE_USER_DIR VSCODE_USER_DATA_DIR VSPCLI_ROOT \
        VSCODE_VSIX_CACHE_DIR VSCODE_BATCH_INSTALL VSP_COMPAT_VSPCLI \
        VSP_FORCE_BASH VSP_USE_RUST_SHIM CODE_MOCK_STATE_DIR CODE_LOG
  export PATH="${REAL_ORIG_PATH}"
  if [[ -n "${TEST_TMP:-}" ]] && [[ "${TEST_TMP}" != "${BATS_TEST_TMPDIR:-}" ]]; then
    rm -rf "${TEST_TMP}"
  fi
}

@test "docs: README.md Quick Start and CLI commands execute cleanly against compiled vsp" {
  require_bin jq
  install_code_mock "${TEST_TMP}/bin"

  # Never document unsupported --ux flag on import-profile.sh, retired v2 script invocations,
  # or dead raw-branch exports/*.code-profile markdown links.
  ! grep -E 'import-profile\.sh.*--ux|vspcli[[:space:]]+import.*--ux' "${REPO_ROOT}/README.md"
  ! grep -Eq 'bash[[:space:]]+scripts/(setup-rust-toolchain|setup-cpp-toolchain|compose-settings|export-profiles|check-extension-compatibility)\.sh|source[[:space:]]+scripts/\.vspcli-completion\.' "${REPO_ROOT}/README.md"
  ! grep -Eq '\]\(exports/[^)]+\.code-profile\)' "${REPO_ROOT}/README.md"

  # README uses native Packs matrix headers and documents core unified `vsp` commands.
  grep -Fq '| Profile | Description | Included Packs | Extensions | Bundle Artifact |' "${REPO_ROOT}/README.md"
  grep -Fq '### Packs (`packs/`)' "${REPO_ROOT}/README.md"
  for expected_cmd in "vsp --version" "vsp list" "vsp show" "vsp detect" "vsp diff" "vsp sync" "vsp use" "vsp open" "vsp doctor"; do
    grep -Fq "${expected_cmd}" "${REPO_ROOT}/README.md"
  done

  # Prepare realistic temporary workspaces for documented /path/to/* placeholders.
  ws_repo="$(make_workspace doc-repo Cargo.toml)"
  ws_mvn="$(make_workspace doc-mvn pom.xml)"
  ws_astro="$(make_workspace doc-astro package.json astro.config.mjs)"
  ws_py="$(make_workspace doc-py pyproject.toml)"

  # Extract every `vsp ...` command from fenced ```bash blocks in README.md.
  cmds_file="${TEST_TMP}/readme-cmds.txt"
  awk '
    /^```bash/ { in_bash=1; next }
    /^```/     { in_bash=0; next }
    in_bash {
      sub(/^[[:space:]]+/, "")
      if ($0 ~ /^#/ || $0 == "") next
      if ($0 ~ /\\$/) {
        sub(/\\$/, "")
        buf = buf $0 " "
        next
      }
      line = buf $0
      buf = ""
      if (line ~ /^vsp[[:space:]]/) print line
    }
  ' "${REPO_ROOT}/README.md" > "${cmds_file}"

  cmd_count="$(wc -l < "${cmds_file}" | tr -d ' ')"
  [[ "${cmd_count}" -ge 8 ]]

  # Put compiled Rust `vsp` on PATH via a thin wrapper delegating to bin/vsp.
  vsp_shim_bin="${TEST_TMP}/vsp-shim-bin"
  mkdir -p "${vsp_shim_bin}"
  cat > "${vsp_shim_bin}/vsp" <<EOF
#!/usr/bin/env bash
exec "${REPO_ROOT}/bin/vsp" "\$@"
EOF
  chmod 0755 "${vsp_shim_bin}/vsp"

  # Run commands inside an isolated temp workdir so relative outputs (e.g. ./bundles) never dirty REPO_ROOT.
  doc_work="${TEST_TMP}/doc-workdir"
  mkdir -p "${doc_work}"

  while IFS= read -r cmd; do
    [[ -n "${cmd}" ]] || continue
    cmd="${cmd//\/path\/to\/maven-spring-repo/${ws_mvn}}"
    cmd="${cmd//\/path\/to\/astro-repo/${ws_astro}}"
    cmd="${cmd//\/path\/to\/python-repo/${ws_py}}"
    cmd="${cmd//\/path\/to\/repo/${ws_repo}}"

    set +e
    (cd "${doc_work}" && PATH="${vsp_shim_bin}:${PATH}" eval "${cmd}") >/dev/null 2>&1
    rc=$?
    set -e

    # No documented command may fail flag/argument validation (exit 4 or 2).
    if [[ "${rc}" -eq 4 || "${rc}" -eq 2 ]]; then
      echo "README command failed flag/arg validation (exit=${rc}): ${cmd}" >&2
      return 1
    fi
    # Core read/sync/export/open/use examples must succeed cleanly offline.
    case "${cmd}" in
      "vsp --version"|"vsp list "*|"vsp show "*|"vsp detect "*|"vsp diff "*|"vsp sync "*|"vsp open "*|"vsp use "*|"vsp export "*)
        if [[ "${rc}" -ne 0 ]]; then
          echo "README vsp command failed (exit=${rc}): ${cmd}" >&2
          return 1
        fi
        ;;
    esac
  done < "${cmds_file}"

  # Confirm documented workspace sync, profile sync, and open examples produced expected results.
  [[ -f "${ws_repo}/.vscode/settings.json" ]]
  rust_loc="$(jq -r '.userDataProfiles[] | select(.name == "rust") | .location' "${VSCODE_USER_DIR}/globalStorage/storage.json")"
  [[ -n "${rust_loc}" ]]
  [[ -f "${VSCODE_USER_DIR}/profiles/${rust_loc}/settings.json" ]]
  grep -q 'action=open profile=rust' "${CODE_LOG}"

  # Verify legacy vspcli compatibility commands cleanly on packs/-only checkout.
  run vspcli list
  [[ "${status}" -eq 0 ]]
  run vspcli detect --json "${ws_repo}"
  [[ "${status}" -eq 0 ]]
}

@test "docs: docs/EXTENSION_COMPATIBILITY.md options and commands match vsp dev compat --help" {
  require_bin ruby
  install_code_mock "${TEST_TMP}/bin"
  start_empty_mock_marketplace

  doc="${REPO_ROOT}/docs/EXTENSION_COMPATIBILITY.md"

  # Dead/retired script invocations must not appear in docs/EXTENSION_COMPATIBILITY.md.
  ! grep -Eq 'check-extension-compatibility\.sh|profiles/[a-z-]+/extensions\.json' "${doc}"
  ! grep -Eq '(^|[[:space:]])(--verbose|--no-cache|-v)([[:space:]]|$)' "${doc}"

  # Every option listed in the Options: block must exist in `vsp dev compat --help`.
  help_out="$(vsp_run dev compat --help)"
  doc_flags="$(awk '
    /^Options:/ { in_opts=1; next }
    /^```/      { in_opts=0; next }
    in_opts {
      n = split($0, toks, /[[:space:],]+/)
      for (i = 1; i <= n; i++) {
        if (toks[i] ~ /^--?[a-zA-Z][-a-zA-Z0-9]*$/) print toks[i]
      }
    }
  ' "${doc}")"
  [[ -n "${doc_flags}" ]]
  while IFS= read -r flag; do
    [[ -n "${flag}" ]] || continue
    if [[ "${help_out}" != *"${flag}"* ]]; then
      echo "Documented option not present in vsp dev compat --help: ${flag}" >&2
      return 1
    fi
  done <<< "${doc_flags}"

  # Extract every `vsp dev compat ...` command inside fenced bash blocks and run it against the local mock server.
  cmds_file="${TEST_TMP}/compat-doc-cmds.txt"
  awk '
    /^```bash/ { in_code=1; buf=""; next }
    /^```/     { in_code=0; buf=""; next }
    !in_code   { next }
    /\\$/ {
      sub(/\\$/, "")
      buf = buf $0 " "
      next
    }
    {
      line = buf $0
      buf = ""
      pos = index(line, "vsp dev compat")
      if (pos > 0) {
        cmd = substr(line, pos)
        sub(/[[:space:]]*\|\|.*$/, "", cmd)
        sub(/[[:space:]]*\|.*$/, "", cmd)
        sub(/"[[:space:]]*$/, "", cmd)
        print cmd
      }
    }
  ' "${doc}" > "${cmds_file}"

  cmd_count="$(wc -l < "${cmds_file}" | tr -d ' ')"
  [[ "${cmd_count}" -ge 6 ]]

  vsp_shim_bin="${TEST_TMP}/compat-vsp-bin"
  mkdir -p "${vsp_shim_bin}"
  cat > "${vsp_shim_bin}/vsp" <<EOF
#!/usr/bin/env bash
exec "${REPO_ROOT}/bin/vsp" "\$@"
EOF
  chmod 0755 "${vsp_shim_bin}/vsp"

  compat_work="${TEST_TMP}/compat-doc-work"
  mkdir -p "${compat_work}"
  printf 'rust-lang.rust-analyzer\n' > "${compat_work}/extensions.txt"

  while IFS= read -r cmd; do
    [[ -n "${cmd}" ]] || continue
    set +e
    (cd "${compat_work}" && PATH="${vsp_shim_bin}:${PATH}" VSP_MARKETPLACE_API_URL="${DOC_MP_URL}" eval "${cmd}") >/dev/null 2>&1
    rc=$?
    set -e
    if [[ "${rc}" -eq 2 || "${rc}" -eq 4 ]]; then
      echo "EXTENSION_COMPATIBILITY.md command failed flag/profile validation (exit=${rc}): ${cmd}" >&2
      return 1
    fi
  done < "${cmds_file}"
}

@test "apply-rust-policy: malformed markers fail nonzero and leave target file bytes untouched" {
  fix="${TEST_TMP}/rust-policy-fix"
  mkdir -p "${fix}/docs"
  cp "${REPO_ROOT}/docs/rust.md" "${fix}/docs/rust.md"
  cp "${REPO_ROOT}/CLAUDE.md" "${REPO_ROOT}/CODEX.md" "${REPO_ROOT}/GEMINI.md" "${fix}/"

  tail_marker="IMPORTANT-USER-TAIL-CONTENT-DO-NOT-DROP"

  # 1. Unmatched BEGIN marker (missing END)
  cat > "${fix}/AGENTS.md" <<EOF
# Header
<!-- BEGIN RUST-DOCS-POLICY -->
stale content
${tail_marker}
EOF
  cp "${fix}/AGENTS.md" "${TEST_TMP}/snap-unmatched-begin"
  VSPCLI_ROOT="${fix}" run --separate-stderr "${BASH}" "${LIB_DIR}/apply-rust-policy.sh"
  [[ "${status}" -ne 0 ]]
  [[ "${stderr}" == *"malformed"* ]]
  cmp -s "${TEST_TMP}/snap-unmatched-begin" "${fix}/AGENTS.md"
  VSPCLI_ROOT="${fix}" run --separate-stderr "${BASH}" "${LIB_DIR}/apply-rust-policy.sh" --check
  [[ "${status}" -ne 0 ]]
  cmp -s "${TEST_TMP}/snap-unmatched-begin" "${fix}/AGENTS.md"

  # 2. Orphan END marker (missing BEGIN)
  cat > "${fix}/AGENTS.md" <<EOF
# Header
<!-- END RUST-DOCS-POLICY -->
${tail_marker}
EOF
  cp "${fix}/AGENTS.md" "${TEST_TMP}/snap-orphan-end"
  VSPCLI_ROOT="${fix}" run --separate-stderr "${BASH}" "${LIB_DIR}/apply-rust-policy.sh"
  [[ "${status}" -ne 0 ]]
  [[ "${stderr}" == *"malformed"* ]]
  cmp -s "${TEST_TMP}/snap-orphan-end" "${fix}/AGENTS.md"

  # 3. Reversed markers (END before BEGIN)
  cat > "${fix}/AGENTS.md" <<EOF
# Header
<!-- END RUST-DOCS-POLICY -->
middle
<!-- BEGIN RUST-DOCS-POLICY -->
${tail_marker}
EOF
  cp "${fix}/AGENTS.md" "${TEST_TMP}/snap-reversed"
  VSPCLI_ROOT="${fix}" run --separate-stderr "${BASH}" "${LIB_DIR}/apply-rust-policy.sh"
  [[ "${status}" -ne 0 ]]
  [[ "${stderr}" == *"malformed"* ]]
  cmp -s "${TEST_TMP}/snap-reversed" "${fix}/AGENTS.md"

  # 4. Duplicate marker pairs
  cat > "${fix}/AGENTS.md" <<EOF
<!-- BEGIN RUST-DOCS-POLICY -->
a
<!-- END RUST-DOCS-POLICY -->
<!-- BEGIN RUST-DOCS-POLICY -->
b
<!-- END RUST-DOCS-POLICY -->
${tail_marker}
EOF
  cp "${fix}/AGENTS.md" "${TEST_TMP}/snap-duplicate"
  VSPCLI_ROOT="${fix}" run --separate-stderr "${BASH}" "${LIB_DIR}/apply-rust-policy.sh"
  [[ "${status}" -ne 0 ]]
  [[ "${stderr}" == *"malformed"* ]]
  cmp -s "${TEST_TMP}/snap-duplicate" "${fix}/AGENTS.md"
}
