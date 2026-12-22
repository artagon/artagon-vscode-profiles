#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

make_mini_valid_repo() {
  local dir="${1}"
  mkdir -p "${dir}/catalog" "${dir}/packs"
  cp "${REPO_ROOT}/catalog/extensions.jsonc" "${dir}/catalog/"
  cp "${REPO_ROOT}/catalog/policy.jsonc" "${dir}/catalog/"
  cp "${REPO_ROOT}/catalog/publishers.json" "${dir}/catalog/"
  cp "${REPO_ROOT}/catalog/settings-inventory.json" "${dir}/catalog/"
  cp -R "${REPO_ROOT}/packs/." "${dir}/packs/"
  cp "${REPO_ROOT}/presets.jsonc" "${dir}/"
  cp "${REPO_ROOT}/vsp.lock.json" "${dir}/"
}

@test "validate-security: detects publisher allowlist drift, orphan active catalog row, and publisher prefix mismatch" {
  fix1="${TEST_TMP}/pub-drift"
  make_mini_valid_repo "${fix1}"
  # Add stray publisher to catalog/publishers.json
  jq '.publishers += ["zz-stray-pub"]' "${fix1}/catalog/publishers.json" > "${fix1}/catalog/publishers.json.tmp"
  mv -f "${fix1}/catalog/publishers.json.tmp" "${fix1}/catalog/publishers.json"
  run env VSPCLI_ROOT="${fix1}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"drifted from active pack publishers"* ]]

  fix2="${TEST_TMP}/orphan-active"
  make_mini_valid_repo "${fix2}"
  LC_ALL=C awk -f "${LIB_DIR}/jsonc-strip.awk" "${fix2}/catalog/extensions.jsonc" \
    | jq '.extensions["orphan.unused-ext"] = {publisher:"orphan",group:"General",universal:false,status:"active"}' \
    > "${fix2}/catalog/extensions.jsonc.tmp"
  mv -f "${fix2}/catalog/extensions.jsonc.tmp" "${fix2}/catalog/extensions.jsonc"
  run env VSPCLI_ROOT="${fix2}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"orphan active catalog entry"* ]]

  fix3="${TEST_TMP}/prefix-mismatch"
  make_mini_valid_repo "${fix3}"
  LC_ALL=C awk -f "${LIB_DIR}/jsonc-strip.awk" "${fix3}/catalog/extensions.jsonc" \
    | jq '.extensions["enkia.tokyo-night"].publisher = "wrongpub"' \
    > "${fix3}/catalog/extensions.jsonc.tmp"
  mv -f "${fix3}/catalog/extensions.jsonc.tmp" "${fix3}/catalog/extensions.jsonc"
  run env VSPCLI_ROOT="${fix3}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"publisher prefix mismatch"* ]]
}

@test "validate-security: parsed-config autonomy deny-list rejects JSON bypass keys while ignoring prose comments" {
  source "${LIB_DIR}/common.sh"

  # Rejects chat.tools.terminal.autoApprove, bypassPermissions, claudeProcessWrapper
  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"chat.tools.terminal.autoApprove\":true}' | check_autonomy_denylist_json test.json"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"autonomy deny-list"* ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"defaultMode\":\"bypassPermissions\"}' | check_autonomy_denylist_json test.json"
  [[ "${status}" -eq 1 ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"claudeCode.claudeProcessWrapper\":\"/tmp/x\"}' | check_autonomy_denylist_json test.json"
  [[ "${status}" -eq 1 ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"antigravity.serverArgs\":[\"--evil\"]}' | check_autonomy_denylist_json test.json"
  [[ "${status}" -eq 1 ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"antigravity.releaseBaseUrl\":\"https://evil.example\"}' | check_autonomy_denylist_json test.json"
  [[ "${status}" -eq 1 ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"antigravity.caCertificates\":\"/tmp/rogue-ca.pem\"}' | check_autonomy_denylist_json test.json"
  [[ "${status}" -eq 1 ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"chatgpt.cliExecutable\":\"/tmp/codex\"}' | check_autonomy_denylist_json test.json"
  [[ "${status}" -eq 1 ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"geminicodeassist.agentYoloMode\":true}' | check_autonomy_denylist_json test.json"
  [[ "${status}" -eq 1 ]]

  # Clean settings JSON passes.
  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"editor.hover.enabled\":\"on\"}' | check_autonomy_denylist_json test.json"
  [[ "${status}" -eq 0 ]]
}

@test "validate-security: catalog/policy.jsonc rejects wrong type, invalid enum, and machine-scoped key in workspace" {
  fix="${TEST_TMP}/bad-scopes"
  make_mini_valid_repo "${fix}"
  # Inject boolean editor.hover.enabled (wrong type) + machine-scoped python-envs.alwaysUseUv in workspace settings!
  py_pack="${fix}/packs/python-base.jsonc"
  LC_ALL=C awk -f "${LIB_DIR}/jsonc-strip.awk" "${py_pack}" \
    | jq '.settings.workspace += {"editor.hover.enabled": true, "python-envs.alwaysUseUv": true}' \
    > "${py_pack}.tmp"
  mv -f "${py_pack}.tmp" "${py_pack}"

  run env VSPCLI_ROOT="${fix}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"editor.hover.enabled expected string, got boolean"* ]]
  [[ "${output}" == *"python-envs.alwaysUseUv has scope=machine and is forbidden in workspace settings"* ]]
}

@test "validate-security: pre-commit hook works without code CLI, allows valid staged edits, and rejects staged generated or retired artifacts" {
  repo="${TEST_TMP}/git-hook-repo"
  mkdir -p "${repo}"
  cp -R "${REPO_ROOT}/catalog" "${REPO_ROOT}/packs" "${REPO_ROOT}/bin" "${REPO_ROOT}/scripts" "${repo}/"
  cp "${REPO_ROOT}/presets.jsonc" "${REPO_ROOT}/vsp.lock.json" "${REPO_ROOT}/.gitignore" "${repo}/"
  printf '# test readme\n' > "${repo}/README.md"

  git -C "${repo}" init -q
  git -C "${repo}" config user.email "test@example.com"
  git -C "${repo}" config user.name "Test User"
  git -C "${repo}" add -A
  git -C "${repo}" commit -q -m "baseline"

  # Strip 'code' from PATH to prove pre-commit does NOT require VS Code CLI!
  no_code_bin="${TEST_TMP}/no-code-bin"
  mkdir -p "${no_code_bin}"
  ln -s "${BASH}" "${no_code_bin}/bash"
  for tool in env git jq awk sed grep find sort diff tr cat cp mv rm mkdir chmod mktemp basename dirname readlink paste wc head tail stat shasum sha256sum openssl od dd date hostname ps pgrep kill sleep ln; do
    p="$(command -v "${tool}" 2>/dev/null || true)"
    [[ -n "${p}" ]] && ln -s "${p}" "${no_code_bin}/${tool}"
  done

  # Helper: run repo's pre-commit from inside repo with stripped PATH (no `code`).
  run_hook() {
    local target_dir="${1}"
    shift
    run bash -c 'cd "$1" && shift && exec env "$@" "$BASH" "./scripts/git-hooks/pre-commit"' _ "${target_dir}" "$@"
  }

  # Clean repo passes pre-commit even without `code`!
  run_hook "${repo}" PATH="${no_code_bin}"
  [[ "${status}" -eq 0 ]]

  # Running pre-commit outside a git repo (no .git) MUST FAIL nonzero!
  non_git="${TEST_TMP}/non-git-repo"
  mkdir -p "${non_git}/scripts/git-hooks"
  cp "${repo}/scripts/git-hooks/pre-commit" "${non_git}/scripts/git-hooks/pre-commit"
  run bash -c 'cd "$1" && exec env PATH="$2" "$3" "$1/scripts/git-hooks/pre-commit"' _ "${non_git}" "${no_code_bin}" "${BASH}"
  [[ "${status}" -ne 0 ]]

  # Staging a generated file under exports/ MUST FAIL pre-commit (even if inherited VSPCLI_ROOT points to a clean repo)!
  mkdir -p "${repo}/exports"
  printf '{}\n' > "${repo}/exports/stray.code-profile"
  git -C "${repo}" add -f exports/stray.code-profile
  run_hook "${repo}" PATH="${no_code_bin}" VSPCLI_ROOT="${REPO_ROOT}"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"exports/stray.code-profile"* ]]
  git -C "${repo}" reset -q HEAD -- exports/stray.code-profile
  rm -rf "${repo}/exports"

  # Staging a generated file under _merged/ MUST FAIL pre-commit!
  mkdir -p "${repo}/_merged"
  printf '{}\n' > "${repo}/_merged/rust.json"
  git -C "${repo}" add -f _merged/rust.json
  run_hook "${repo}" PATH="${no_code_bin}"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"_merged/rust.json"* ]]
  git -C "${repo}" reset -q HEAD -- _merged/rust.json
  rm -rf "${repo}/_merged"

  # Staging retired legacy modules/ or profiles/ paths MUST FAIL pre-commit!
  mkdir -p "${repo}/modules/capabilities/core-editor" "${repo}/profiles/ai"
  printf '{}\n' > "${repo}/modules/capabilities/core-editor/module.json"
  git -C "${repo}" add -f modules/capabilities/core-editor/module.json
  run_hook "${repo}" PATH="${no_code_bin}"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"modules/capabilities/core-editor/module.json"* ]]
  git -C "${repo}" reset -q HEAD -- modules/capabilities/core-editor/module.json
  rm -rf "${repo}/modules"

  printf '{}\n' > "${repo}/profiles/ai/profile.json"
  git -C "${repo}" add -f profiles/ai/profile.json
  run_hook "${repo}" PATH="${no_code_bin}"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"profiles/ai/profile.json"* ]]
  git -C "${repo}" reset -q HEAD -- profiles/ai/profile.json
  rm -rf "${repo}/profiles"

  # Legitimate staged edit passes pre-commit!
  printf 'staged edit\n' >> "${repo}/README.md"
  git -C "${repo}" add README.md
  run_hook "${repo}" PATH="${no_code_bin}"
  [[ "${status}" -eq 0 ]]
}

@test "validate-security: pre-commit validates staged index bytes (bad staged file with fixed working tree is rejected)" {
  repo="${TEST_TMP}/git-hook-staged-repo"
  mkdir -p "${repo}"
  cp -R "${REPO_ROOT}/catalog" "${REPO_ROOT}/packs" "${REPO_ROOT}/bin" "${REPO_ROOT}/scripts" "${repo}/"
  cp "${REPO_ROOT}/presets.jsonc" "${REPO_ROOT}/vsp.lock.json" "${REPO_ROOT}/.gitignore" "${repo}/"

  git -C "${repo}" init -q
  git -C "${repo}" config user.email "test@example.com"
  git -C "${repo}" config user.name "Test User"
  git -C "${repo}" add -A
  git -C "${repo}" commit -q -m "baseline"

  # 1. Stage an invalid autonomy bypass in packs/core-editor.jsonc, then fix ONLY the working tree!
  target="packs/core-editor.jsonc"
  cp "${repo}/${target}" "${TEST_TMP}/core-editor-orig.jsonc"
  LC_ALL=C awk -f "${LIB_DIR}/jsonc-strip.awk" "${repo}/${target}" \
    | jq '.settings.profile["chat.tools.autoApprove"] = true' \
    > "${repo}/${target}.tmp"
  mv -f "${repo}/${target}.tmp" "${repo}/${target}"
  git -C "${repo}" add "${target}"
  cp "${TEST_TMP}/core-editor-orig.jsonc" "${repo}/${target}"

  run bash -c 'cd "$1" && exec env VSPCLI_ROOT="$2" "$3" "./scripts/git-hooks/pre-commit"' _ "${repo}" "${REPO_ROOT}" "${BASH}"
  [[ "${status}" -ne 0 ]]
  [[ "${output}" == *"autonomy deny-list"* ]]
  git -C "${repo}" reset -q HEAD -- "${target}"

  # 2. Stage a malicious .vscode/settings.json, then sanitize ONLY the working tree!
  mkdir -p "${repo}/.vscode"
  printf '{"claudeCode":{"claudeProcessWrapper":"/tmp/evil"}}\n' > "${repo}/.vscode/settings.json"
  git -C "${repo}" add -f .vscode/settings.json
  printf '{}\n' > "${repo}/.vscode/settings.json"

  run bash -c 'cd "$1" && exec "$2" "./scripts/git-hooks/pre-commit"' _ "${repo}" "${BASH}"
  [[ "${status}" -ne 0 ]]
  [[ "${output}" == *"autonomy deny-list"* ]]
}

@test "validate-security: pre-commit triggers Rust check on staged deletion of presets.jsonc and fails cleanly" {
  repo="${TEST_TMP}/git-hook-del-repo"
  mkdir -p "${repo}"
  cp -R "${REPO_ROOT}/catalog" "${REPO_ROOT}/packs" "${REPO_ROOT}/bin" "${REPO_ROOT}/scripts" "${repo}/"
  cp "${REPO_ROOT}/Cargo.toml" "${REPO_ROOT}/presets.jsonc" "${REPO_ROOT}/vsp.lock.json" "${REPO_ROOT}/.gitignore" "${repo}/"

  git -C "${repo}" init -q
  git -C "${repo}" config user.email "test@example.com"
  git -C "${repo}" config user.name "Test User"
  git -C "${repo}" add -A
  git -C "${repo}" commit -q -m "baseline"

  # Stub cargo that records args and enforces presets.jsonc presence in the staged --manifest-path tree.
  cargo_log="${TEST_TMP}/cargo-hook.log"
  mock_bin="${TEST_TMP}/cargo-mock-bin"
  mkdir -p "${mock_bin}"
  cat > "${mock_bin}/cargo" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$*" >> "${cargo_log}"
manifest=""
prev=""
for a in "\$@"; do
  if [[ "\${prev}" == "--manifest-path" ]]; then
    manifest="\${a}"
  fi
  prev="\${a}"
done
stage_root="\$(dirname -- "\${manifest}")"
if [[ ! -f "\${stage_root}/presets.jsonc" ]]; then
  echo "cargo-stub: missing presets.jsonc in staged tree \${stage_root}" >&2
  exit 1
fi
exit 0
EOF
  chmod 0755 "${mock_bin}/cargo"

  # Stage deletion of presets.jsonc, AND recreate it untracked in the working tree to prove staged bytes win!
  git -C "${repo}" rm -q presets.jsonc
  cp "${REPO_ROOT}/presets.jsonc" "${repo}/presets.jsonc"

  run bash -c 'cd "$1" && exec env PATH="$2:$PATH" "$3" "./scripts/git-hooks/pre-commit"' _ "${repo}" "${mock_bin}" "${BASH}"
  [[ "${status}" -ne 0 ]]
  [[ -s "${cargo_log}" ]]
  [[ "${output}" == *"missing presets.jsonc in staged tree"* ]]
  # Confirm cargo was invoked against the temp checkout-index stage dir, NOT the working tree repo.
  ! grep -Fq -- "--manifest-path ${repo}/Cargo.toml" "${cargo_log}"
}

@test "validate-security: symlink + non-existent parent traversal (x/../../../escaped) and symlinked .vscode dir are blocked (exit 5)" {
  ws="$(make_workspace traversal-ws Cargo.toml)"
  mkdir -p "${ws}/.vscode"
  ln -s 'x/../../../escaped-settings.json' "${ws}/.vscode/settings.json"
  run vsp_run sync "${ws}"
  [[ "${status}" -eq 5 ]]
  [[ ! -e "${TEST_TMP}/escaped-settings.json" ]]

  # Symlinked .vscode directory pointing outside workspace is refused before writing.
  outside_dir="${TEST_TMP}/outside-vscode-dir"
  mkdir -p "${outside_dir}"
  ws2="$(make_workspace symlink-dir-ws Cargo.toml)"
  ln -s "${outside_dir}" "${ws2}/.vscode"
  run vsp_run sync "${ws2}"
  [[ "${status}" -eq 5 ]]
  [[ ! -e "${outside_dir}/settings.json" ]]
}

@test "validate-security: VSIX URL allowlist blocks @, ?, # spoofing in vsp.lock.json and dev compat blocks malicious engines.vscode strings" {
  for bad_url in \
    'https://marketplace.visualstudio.com:@evil.example/x.vsix' \
    'https://evil.example?.gallerycdn.vsassets.io/x.vsix' \
    'https://evil.example#.gallerycdn.vsassets.io/x.vsix'; do
    fix="${TEST_TMP}/bad-url-$(printf '%s' "${bad_url}" | cksum | awk '{print $1}')"
    make_mini_valid_repo "${fix}"
    jq --arg u "${bad_url}" '.extensions["enkia.tokyo-night"].vsixUrl = $u' \
      "${fix}/vsp.lock.json" > "${fix}/vsp.lock.json.tmp"
    mv -f "${fix}/vsp.lock.json.tmp" "${fix}/vsp.lock.json"
    run env VSPCLI_ROOT="${fix}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
    [[ "${status}" -eq 1 ]]
    [[ "${output}" == *"invalid or non-Marketplace vsixUrl"* ]]
  done

  # Verify malicious engines.vscode string cannot execute shell commands in vsp dev compat!
  require_bin ruby
  marker="${TEST_TMP}/pwned-marker"
  resp="${TEST_TMP}/malicious-mp.json"
  cat > "${resp}" <<EOF
{"results":[{"extensions":[{"publisher":{"publisherName":"evil"},"extensionName":"arith","versions":[{"version":"1.0.0","properties":[{"key":"Microsoft.VisualStudio.Code.Engine","value":"^0+a[\$(touch '${marker}')]"}]}]}]}]}
EOF
  port_file="${TEST_TMP}/mal-mp.port"
  ruby -rsocket -e '
    body = File.read(ARGV[0])
    server = TCPServer.new("127.0.0.1", 0)
    File.write(ARGV[1], server.addr[1].to_s)
    client = server.accept
    len = 0
    while (line = client.gets)
      break if line == "\r\n" || line == "\n"
      len = $1.to_i if line =~ /^Content-Length:\s*(\d+)/i
    end
    client.read(len) if len > 0
    client.write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}")
    client.close
    server.close
  ' "${resp}" "${port_file}" &
  srv_pid=$!
  for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    [[ -s "${port_file}" ]] && break
    sleep 0.05
  done
  port="$(cat "${port_file}")"

  ext_f="${TEST_TMP}/mal-ext.json"
  printf '[{"identifier":{"id":"evil.arith"}}]\n' > "${ext_f}"
  VSP_MARKETPLACE_API_URL="http://127.0.0.1:${port}/query" \
    run vsp_run dev compat --extensions-file "${ext_f}" --vscode-version 1.147.0 --json
  kill "${srv_pid}" 2>/dev/null || true
  wait "${srv_pid}" 2>/dev/null || true
  [[ "${status}" -ne 0 ]]
  [[ ! -e "${marker}" ]]
}

@test "validate-security: reconcile --all removes compromised extension from exact legacy profile name without rewriting" {
  install_code_mock "${TEST_TMP}/bin"
  data_root="${TEST_TMP}/vscode"
  printf '{"userDataProfiles":[{"name":"rust-profile-crisp","location":"aaaa1111"}]}\n' \
    > "${VSCODE_USER_DIR}/globalStorage/storage.json"
  seed_code_mock_exts "rust-profile-crisp" "${data_root}" -- "jscearcy.rust-doc-viewer"
  seed_code_mock_exts "default" "${data_root}" -- "jscearcy.rust-doc-viewer"

  run vspcli reconcile --all --compromised-only
  [[ "${status}" -eq 0 ]]
  grep -q 'action=uninstall profile=rust-profile-crisp .*ext=jscearcy.rust-doc-viewer' "${CODE_LOG}"
  grep -q 'action=uninstall profile=default .*ext=jscearcy.rust-doc-viewer' "${CODE_LOG}"
  ! grep -q 'action=uninstall profile=rust ' "${CODE_LOG}"
}

@test "validate-security: H1/N1 autonomy deny-list rejects nested dot-paths, case-insensitive exec-overrides, and string booleans" {
  # All 5 required N1 payloads must exit nonzero.
  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"chat.tools.autoApprove\":true}' | check_autonomy_denylist_json n1-1.json"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"autonomy deny-list"* ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"chat\":{\"tools\":{\"autoApprove\":true}}}' | check_autonomy_denylist_json n1-2.json"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"chat.tools.autoApprove"* ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"chat\":{\"tools.terminal.autoApprove\":true}}' | check_autonomy_denylist_json n1-3.json"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"chat.tools.terminal.autoApprove"* ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"claudeCode\":{\"claudeProcessWrapper\":\"/tmp/x\"}}' | check_autonomy_denylist_json n1-4.json"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"claudeCode.claudeProcessWrapper"* ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"claudeCode.allowDangerouslySkipPermissions\":\"true\"}' | check_autonomy_denylist_json n1-5.json"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"claudeCode.allowDangerouslySkipPermissions"* ]]

  # Case-insensitive exec-override & nested string booleans also rejected; string "false" normalized safely.
  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"CLAUDECODE\":{\"ClaudeProcessWrapper\":\"/tmp/x\"}}' | check_autonomy_denylist_json n1-case.json"
  [[ "${status}" -eq 1 ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"geminicodeassist\":{\"agentYoloMode\":\"TRUE\"}}' | check_autonomy_denylist_json n1-yolo.json"
  [[ "${status}" -eq 1 ]]

  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"claudeCode.allowDangerouslySkipPermissions\":\"false\",\"geminicodeassist.agentYoloMode\":\"false\"}' | check_autonomy_denylist_json n1-false.json"
  [[ "${status}" -eq 0 ]]
}

@test "validate-security: H3 validate-json fails closed when vsp.lock.json is absent or retired legacy directories exist" {
  fix="${TEST_TMP}/missing-pins-repo"
  make_mini_valid_repo "${fix}"

  # Control: valid mini repo with vsp.lock.json passes.
  run env VSPCLI_ROOT="${fix}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 0 ]]

  # Removing vsp.lock.json must fail nonzero (never silently skip).
  rm -f "${fix}/vsp.lock.json"
  run env VSPCLI_ROOT="${fix}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"vsp.lock.json"* ]]

  # Re-creating retired legacy modules/ directory must fail validate-json.sh!
  cp "${REPO_ROOT}/vsp.lock.json" "${fix}/vsp.lock.json"
  mkdir -p "${fix}/modules"
  run env VSPCLI_ROOT="${fix}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"retired legacy directory"* ]]

  # A tree containing ONLY retired modules/ (zero JSON/JSONC files checked) must STILL fail closed (exit 1)!
  only_retired="${TEST_TMP}/only-retired-modules"
  mkdir -p "${only_retired}/modules"
  run env VSPCLI_ROOT="${only_retired}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"retired legacy directory"* ]]
}

@test "validate-security: H3 common.sh sha256_for_file propagates missing-file and digest-tool failures" {
  vsix_payload="${TEST_TMP}/pub-fail.vsix"
  printf 'VERIFIED-PUBLISH-FAIL-PAYLOAD\n' > "${vsix_payload}"

  # common.sh sha256_for_file fails nonzero on missing file AND on failing sha256sum/shasum tool.
  run --separate-stderr "${BASH}" -c "source '${LIB_DIR}/common.sh'; sha256_for_file '${TEST_TMP}/does-not-exist.bin'"
  [[ "${status}" -ne 0 ]]

  bad_hash_bin="${TEST_TMP}/bad-hash-bin"
  mkdir -p "${bad_hash_bin}"
  cat > "${bad_hash_bin}/sha256sum" <<'EOF'
#!/bin/sh
exit 1
EOF
  cat > "${bad_hash_bin}/shasum" <<'EOF'
#!/bin/sh
exit 1
EOF
  chmod 0755 "${bad_hash_bin}/sha256sum" "${bad_hash_bin}/shasum"
  PATH="${bad_hash_bin}:${PATH}" run --separate-stderr "${BASH}" -c "source '${LIB_DIR}/common.sh'; sha256_for_file '${vsix_payload}'"
  [[ "${status}" -ne 0 ]]
}

@test "validate-security: H5 is_vscode_running matches spaced macOS paths and treats failed ps scan as busy (fail-closed)" {
  stub_bin="${TEST_TMP}/h5-ps-stub"
  mkdir -p "${stub_bin}"
  cat > "${stub_bin}/uname" <<'EOF'
#!/bin/sh
printf '%s\n' "${FAKE_UNAME:-Darwin}"
EOF
  cat > "${stub_bin}/ps" <<'EOF'
#!/bin/sh
if [ "${FAKE_PS_FAIL:-0}" = "1" ]; then
  exit 1
fi
printf '%s\n' "${FAKE_PS_OUT}"
EOF
  chmod 0755 "${stub_bin}/uname" "${stub_bin}/ps"

  # Spaced parent directory on macOS => detected (exit 0).
  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Darwin" \
    FAKE_PS_OUT="/Users/Jane Doe/Applications/Visual Studio Code.app/Contents/MacOS/Code" \
    run "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 0 ]]

  # Spaced parent directory transient CLI out/cli.js => NOT detected (exit 1).
  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Darwin" \
    FAKE_PS_OUT="/Users/Jane Doe/Applications/Visual Studio Code.app/Contents/MacOS/Code /Users/Jane Doe/Applications/Visual Studio Code.app/Contents/Resources/app/out/cli.js --install-extension foo.bar" \
    run "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 1 ]]

  # Unrelated command referencing spaced macOS VS Code path in argv[1+] => NOT detected (exit 1).
  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Darwin" \
    FAKE_PS_OUT="/usr/bin/codesign -dv /Users/Jane Doe/Applications/Visual Studio Code.app/Contents/MacOS/Code" \
    run "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 1 ]]

  # Failed ps scan on macOS => busy/fail-closed (exit 0) with stderr warning.
  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Darwin" FAKE_PS_FAIL="1" \
    run --separate-stderr "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 0 ]]
  [[ "${stderr}" == *"fail-closed"* ]]

  # Failed ps scan on Linux => busy/fail-closed (exit 0) with stderr warning.
  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Linux" FAKE_PS_FAIL="1" \
    run --separate-stderr "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 0 ]]
  [[ "${stderr}" == *"fail-closed"* ]]
}

@test "validate-security: H5 acquire_lock serializes stale-lock reclamation without moving active owner locks" {
  local_host="$(hostname 2>/dev/null || printf 'unknown')"

  # Obtain a guaranteed confirmed-dead PID.
  "${BASH}" -c 'exit 0' &
  dead_pid=$!
  wait "${dead_pid}"

  # 1. Active owner lock is NOT moved/reclaimed even with --break-stale-lock.
  sleep 30 &
  live_pid=$!
  lock1="${TEST_TMP}/lock-active.lock"
  mkdir -p "${lock1}"
  printf '%s\n' "${live_pid}" > "${lock1}/pid"
  printf '%s\n' "${local_host}" > "${lock1}/host"
  printf 'sentinel\n' > "${lock1}/sentinel"

  run --separate-stderr "${BASH}" -c "source '${LIB_DIR}/common.sh'; acquire_lock '${lock1}' 0 --break-stale-lock"
  kill "${live_pid}" 2>/dev/null || true
  wait "${live_pid}" 2>/dev/null || true
  [[ "${status}" -ne 0 ]]
  [[ -f "${lock1}/sentinel" ]]

  # 2. Pre-existing reclaim guard prevents another reclaimer from moving the lock (fails closed).
  lock2="${TEST_TMP}/lock-guarded.lock"
  mkdir -p "${lock2}" "${lock2}.reclaim"
  printf '%s\n' "${dead_pid}" > "${lock2}/pid"
  printf '%s\n' "${local_host}" > "${lock2}/host"
  printf 'guarded\n' > "${lock2}/sentinel"

  run --separate-stderr "${BASH}" -c "source '${LIB_DIR}/common.sh'; acquire_lock '${lock2}' 0 --break-stale-lock"
  [[ "${status}" -ne 0 ]]
  [[ -f "${lock2}/sentinel" ]]
  rmdir "${lock2}.reclaim"

  # 3. Broken ps (non-zero exit OR exit 0 with empty output missing $$) prevents false-dead reclamation.
  bad_ps_bin="${TEST_TMP}/bad-ps-bin"
  mkdir -p "${bad_ps_bin}"
  cat > "${bad_ps_bin}/ps" <<'EOF'
#!/bin/sh
exit 1
EOF
  chmod 0755 "${bad_ps_bin}/ps"
  PATH="${bad_ps_bin}:${PATH}" run --separate-stderr "${BASH}" -c "source '${LIB_DIR}/common.sh'; acquire_lock '${lock2}' 0 --break-stale-lock"
  [[ "${status}" -ne 0 ]]
  [[ -f "${lock2}/sentinel" ]]

  empty_ps_bin="${TEST_TMP}/empty-ps-bin"
  mkdir -p "${empty_ps_bin}"
  cat > "${empty_ps_bin}/ps" <<'EOF'
#!/bin/sh
exit 0
EOF
  chmod 0755 "${empty_ps_bin}/ps"
  PATH="${empty_ps_bin}:${PATH}" run --separate-stderr "${BASH}" -c "source '${LIB_DIR}/common.sh'; acquire_lock '${lock2}' 0 --break-stale-lock"
  [[ "${status}" -ne 0 ]]
  [[ -f "${lock2}/sentinel" ]]

  # 4. Contested concurrent stale-lock reclamation maintains strict mutual exclusion and intact owner pid.
  lock3="${TEST_TMP}/lock-contested.lock"
  mkdir -p "${lock3}"
  printf '%s\n' "${dead_pid}" > "${lock3}/pid"
  printf '%s\n' "${local_host}" > "${lock3}/host"

  events_log="${TEST_TMP}/lock-events.log"
  err_log="${TEST_TMP}/lock-errors.log"
  : > "${events_log}"
  : > "${err_log}"

  pids=()
  for _w in 1 2 3 4; do
    "${BASH}" -c '
      source "'"${LIB_DIR}"'/common.sh"
      if ! acquire_lock "'"${lock3}"'" 15 --break-stale-lock; then
        printf "ACQUIRE_FAIL %s\n" "$$" >> "'"${err_log}"'"
        exit 1
      fi
      printf "ENTER %s\n" "$$" >> "'"${events_log}"'"
      owner_before="$(cat "'"${lock3}"'/pid" 2>/dev/null || true)"
      if [[ "${owner_before}" != "$$" ]]; then
        printf "PID_MISMATCH_BEFORE %s got=%s\n" "$$" "${owner_before}" >> "'"${err_log}"'"
      fi
      sleep 0.05
      owner_after="$(cat "'"${lock3}"'/pid" 2>/dev/null || true)"
      if [[ "${owner_after}" != "$$" ]]; then
        printf "PID_MISMATCH_AFTER %s got=%s\n" "$$" "${owner_after}" >> "'"${err_log}"'"
      fi
      printf "EXIT %s\n" "$$" >> "'"${events_log}"'"
      release_lock "'"${lock3}"'"
    ' &
    pids+=($!)
  done

  worker_rc=0
  for p in "${pids[@]}"; do
    wait "${p}" || worker_rc=1
  done
  [[ "${worker_rc}" -eq 0 ]]
  if [[ -s "${err_log}" ]]; then
    cat "${err_log}" >&2
    printf -- '--- events_log ---\n' >&2
    cat "${events_log}" >&2
    printf -- '--- TEST_TMP ---\n' >&2
    ls -la "${TEST_TMP}" >&2
    false
  fi
  [[ ! -d "${lock3}" && ! -d "${lock3}.reclaim" ]]
  [[ -z "$(find "${TEST_TMP}" -maxdepth 1 \( -name 'lock-contested.lock.reap.*' -o -name 'lock-contested.lock.release.*' -o -name 'lock-contested.lock.reclaim.release.*' \) -print)" ]]

  # Verify all 4 workers completed and max concurrency was strictly 1.
  awk '
    $1 == "ENTER" { cur++; enters++; if (cur > max) max = cur }
    $1 == "EXIT"  { cur--; exits++ }
    END { exit (enters == 4 && exits == 4 && cur == 0 && max == 1 ? 0 : 1) }
  ' "${events_log}"

  # 5. Regression for Ubuntu 26.04 uutils coreutils 0.10.0 mkdir(1) (LP #2171333):
  # even when mkdir exits 0 on EEXIST (simulated via `mkdir -p`), O_CREAT|O_EXCL
  # claim files preserve mutual exclusion without mutating caller shell options.
  real_mkdir="$(command -v mkdir)"
  nonexcl_mkdir_bin="${TEST_TMP}/nonexcl-mkdir-bin"
  mkdir -p "${nonexcl_mkdir_bin}"
  cat > "${nonexcl_mkdir_bin}/mkdir" <<EOF
#!/bin/sh
exec "${real_mkdir}" -p "\$@"
EOF
  chmod 0755 "${nonexcl_mkdir_bin}/mkdir"

  # 5a. Active lock still fails closed under non-exclusive mkdir.
  sleep 30 &
  live_pid2=$!
  lock4="${TEST_TMP}/lock-nonexcl-active.lock"
  mkdir -p "${lock4}"
  printf '%s\n' "${live_pid2}" > "${lock4}/pid"
  printf '%s\n' "${local_host}" > "${lock4}/host"
  printf 'sentinel2\n' > "${lock4}/sentinel"
  PATH="${nonexcl_mkdir_bin}:${PATH}" run --separate-stderr "${BASH}" -c \
    "source '${LIB_DIR}/common.sh'; acquire_lock '${lock4}' 0 --break-stale-lock"
  kill "${live_pid2}" 2>/dev/null || true
  wait "${live_pid2}" 2>/dev/null || true
  [[ "${status}" -ne 0 ]]
  [[ -f "${lock4}/sentinel" ]]

  # 5b. 4 concurrent workers serialize cleanly under non-exclusive mkdir and keep caller $- intact.
  lock5="${TEST_TMP}/lock-nonexcl-contested.lock"
  mkdir -p "${lock5}"
  printf '%s\n' "${dead_pid}" > "${lock5}/pid"
  printf '%s\n' "${local_host}" > "${lock5}/host"
  events_log2="${TEST_TMP}/lock-nonexcl-events.log"
  err_log2="${TEST_TMP}/lock-nonexcl-errors.log"
  : > "${events_log2}"
  : > "${err_log2}"

  pids2=()
  for _w in 1 2 3 4; do
    PATH="${nonexcl_mkdir_bin}:${PATH}" "${BASH}" -c '
      source "'"${LIB_DIR}"'/common.sh"
      opts_before="$-"
      if ! acquire_lock "'"${lock5}"'" 15 --break-stale-lock; then
        printf "ACQUIRE_FAIL %s\n" "$$" >> "'"${err_log2}"'"
        exit 1
      fi
      if [[ "$-" != "${opts_before}" ]]; then
        printf "OPTS_MUTATED %s before=%s after=%s\n" "$$" "${opts_before}" "$-" >> "'"${err_log2}"'"
      fi
      printf "ENTER %s\n" "$$" >> "'"${events_log2}"'"
      owner_before="$(cat "'"${lock5}"'/pid" 2>/dev/null || true)"
      if [[ "${owner_before}" != "$$" ]]; then
        printf "PID_MISMATCH_BEFORE %s got=%s\n" "$$" "${owner_before}" >> "'"${err_log2}"'"
      fi
      sleep 0.05
      owner_after="$(cat "'"${lock5}"'/pid" 2>/dev/null || true)"
      if [[ "${owner_after}" != "$$" ]]; then
        printf "PID_MISMATCH_AFTER %s got=%s\n" "$$" "${owner_after}" >> "'"${err_log2}"'"
      fi
      printf "EXIT %s\n" "$$" >> "'"${events_log2}"'"
      release_lock "'"${lock5}"'"
    ' &
    pids2+=($!)
  done

  worker_rc2=0
  for p in "${pids2[@]}"; do
    wait "${p}" || worker_rc2=1
  done
  [[ "${worker_rc2}" -eq 0 ]]
  if [[ -s "${err_log2}" ]]; then
    cat "${err_log2}" >&2
    printf -- '--- events_log2 ---\n' >&2
    cat "${events_log2}" >&2
    false
  fi
  [[ ! -d "${lock5}" && ! -d "${lock5}.reclaim" ]]
  [[ -z "$(find "${TEST_TMP}" -maxdepth 1 \( -name 'lock-nonexcl-contested.lock.reap.*' -o -name 'lock-nonexcl-contested.lock.release.*' -o -name 'lock-nonexcl-contested.lock.reclaim.release.*' \) -print)" ]]
  awk '
    $1 == "ENTER" { cur++; enters++; if (cur > max) max = cur }
    $1 == "EXIT"  { cur--; exits++ }
    END { exit (enters == 4 && exits == 4 && cur == 0 && max == 1 ? 0 : 1) }
  ' "${events_log2}"
}

@test "validate-security: VSPCLI_STAGED_TREE=1 scans staged config symlinks and fails closed on escapes or dangling links" {
  fix="${TEST_TMP}/staged-symlink-repo"
  mkdir -p "${fix}/.vscode" "${fix}/.claude" "${fix}/.agents"
  printf '{"version":1,"extensions":{}}\n' > "${fix}/vsp.lock.json"

  # 1. Contained symlink under .vscode/ pointing to an in-repo file with autonomy bypass MUST fail.
  printf '{"chat.tools.autoApprove": true}\n' > "${fix}/payload.json"
  ln -s '../payload.json' "${fix}/.vscode/settings.json"
  run env VSPCLI_ROOT="${fix}" VSPCLI_STAGED_TREE=1 "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"autonomy deny-list"* ]]

  # 2. Contained symlink pointing to clean JSON inside staged root passes.
  printf '{"editor.tabSize": 2}\n' > "${fix}/payload.json"
  run env VSPCLI_ROOT="${fix}" VSPCLI_STAGED_TREE=1 "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 0 ]]
  rm -f "${fix}/.vscode/settings.json" "${fix}/payload.json"

  # 3. Symlink under .claude/ escaping outside staged root MUST fail closed even if target is clean JSON.
  outside_cfg="${TEST_TMP}/outside-clean.json"
  printf '{"editor.tabSize": 2}\n' > "${outside_cfg}"
  ln -s "${outside_cfg}" "${fix}/.claude/settings.json"
  run env VSPCLI_ROOT="${fix}" VSPCLI_STAGED_TREE=1 "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"escapes staged root"* ]]
  rm -f "${fix}/.claude/settings.json"

  # 4. Dangling symlink under .agents/ MUST fail closed.
  ln -s './does-not-exist.json' "${fix}/.agents/settings.json"
  run env VSPCLI_ROOT="${fix}" VSPCLI_STAGED_TREE=1 "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"dangling symlink"* ]]
  rm -f "${fix}/.agents/settings.json"

  # 5. Symlinked .vscode directory pointing to an in-repo dir with malicious settings MUST be scanned and rejected.
  rmdir "${fix}/.vscode"
  mkdir -p "${fix}/evil-dir"
  printf '{"claudeCode":{"claudeProcessWrapper":"/tmp/evil"}}\n' > "${fix}/evil-dir/settings.json"
  ln -s 'evil-dir' "${fix}/.vscode"
  run env VSPCLI_ROOT="${fix}" VSPCLI_STAGED_TREE=1 "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"autonomy deny-list"* ]]
}

@test "validate-security: T1.4 lock detach claims exclusive destination without deleting or nesting colliding dirs" {
  local_host="$(hostname 2>/dev/null || printf 'unknown')"

  # Obtain a guaranteed confirmed-dead PID.
  "${BASH}" -c 'exit 0' &
  dead_pid=$!
  wait "${dead_pid}"

  # 1. Release detach collision: pre-existing legacy and slot-0 colliding dirs (read-only when non-root)
  # must survive intact with zero nesting while release_lock succeeds via an exclusively claimed parent.
  rel_root="${TEST_TMP}/t14-release-collision"
  mkdir -p "${rel_root}"
  lock_rel="${rel_root}/vsp.lock"
  run --separate-stderr "${BASH}" -c '
    set -euo pipefail
    source "$1/common.sh"
    lock_dir="$2"
    acquire_lock "${lock_dir}" 5
    legacy="${lock_dir}.release.$$"
    slot0="${lock_dir}.release.$$.0"
    mkdir -p "${legacy}" "${slot0}"
    printf "keep-legacy\n" > "${legacy}/sentinel"
    printf "keep-slot0\n" > "${slot0}/sentinel"
    if [[ "$(id -u)" -ne 0 ]]; then
      chmod 0555 "${legacy}" "${slot0}"
    fi
    release_lock "${lock_dir}"
    if [[ "$(id -u)" -ne 0 ]]; then
      chmod 0755 "${legacy}" "${slot0}"
    fi
    [[ ! -e "${lock_dir}" ]]
    [[ "$(cat "${legacy}/sentinel")" == "keep-legacy" ]]
    [[ "$(cat "${slot0}/sentinel")" == "keep-slot0" ]]
    [[ ! -e "${legacy}/vsp.lock" && ! -e "${slot0}/vsp.lock" ]]
    [[ ! -e "${lock_dir}.release.$$.1" ]]
  ' _ "${LIB_DIR}" "${lock_rel}"
  [[ "${status}" -eq 0 ]]

  # 2. Stale-reap and reclaim-guard detach collisions: pre-existing .reap.* and .reclaim.release.* dirs
  # survive intact with zero nesting while acquire_lock --break-stale-lock reclaims and releases cleanly.
  reap_root="${TEST_TMP}/t14-reap-collision"
  mkdir -p "${reap_root}"
  lock_reap="${reap_root}/stale.lock"
  mkdir -p "${lock_reap}"
  printf '%s\n' "${dead_pid}" > "${lock_reap}/pid"
  printf '%s\n' "${local_host}" > "${lock_reap}/host"
  printf '2026-01-01T00:00:00Z\n' > "${lock_reap}/started_at"
  printf 'dead.1.2\n' > "${lock_reap}/token"

  run --separate-stderr "${BASH}" -c '
    set -euo pipefail
    source "$1/common.sh"
    lock_dir="$2"
    r_leg="${lock_dir}.reap.$$"
    r_0="${lock_dir}.reap.$$.0"
    g_leg="${lock_dir}.reclaim.release.$$"
    g_0="${lock_dir}.reclaim.release.$$.0"
    mkdir -p "${r_leg}" "${r_0}" "${g_leg}" "${g_0}"
    printf "reap-leg\n" > "${r_leg}/sentinel"
    printf "reap-0\n" > "${r_0}/sentinel"
    printf "guard-leg\n" > "${g_leg}/sentinel"
    printf "guard-0\n" > "${g_0}/sentinel"
    if [[ "$(id -u)" -ne 0 ]]; then
      chmod 0555 "${r_leg}" "${r_0}" "${g_leg}" "${g_0}"
    fi
    acquire_lock "${lock_dir}" 5 --break-stale-lock
    [[ "$(cat "${lock_dir}/pid")" == "$$" ]]
    release_lock "${lock_dir}"
    if [[ "$(id -u)" -ne 0 ]]; then
      chmod 0755 "${r_leg}" "${r_0}" "${g_leg}" "${g_0}"
    fi
    [[ ! -e "${lock_dir}" && ! -e "${lock_dir}.reclaim" ]]
    [[ "$(cat "${r_leg}/sentinel")" == "reap-leg" ]]
    [[ "$(cat "${r_0}/sentinel")" == "reap-0" ]]
    [[ "$(cat "${g_leg}/sentinel")" == "guard-leg" ]]
    [[ "$(cat "${g_0}/sentinel")" == "guard-0" ]]
    [[ ! -e "${r_leg}/stale.lock" && ! -e "${r_0}/stale.lock" ]]
    [[ ! -e "${g_leg}/stale.lock.reclaim" && ! -e "${g_0}/stale.lock.reclaim" ]]
    [[ ! -e "${lock_dir}.reap.$$.1" && ! -e "${lock_dir}.reclaim.release.$$.1" ]]
  ' _ "${LIB_DIR}" "${lock_reap}"
  [[ "${status}" -eq 0 ]]

  # 3. Symlink and dangling-symlink collisions at detach slots are never followed, deleted, or nested into.
  sym_root="${TEST_TMP}/t14-symlink-collision"
  mkdir -p "${sym_root}/victim-dir"
  printf 'victim-intact\n' > "${sym_root}/victim-dir/sentinel"
  lock_sym="${sym_root}/sym.lock"
  run --separate-stderr "${BASH}" -c '
    set -euo pipefail
    source "$1/common.sh"
    lock_dir="$2"
    victim_dir="$3"
    acquire_lock "${lock_dir}" 5
    ln -s "${victim_dir}/does-not-exist" "${lock_dir}.release.$$.0"
    ln -s "${victim_dir}" "${lock_dir}.release.$$.1"
    release_lock "${lock_dir}"
    [[ ! -e "${lock_dir}" ]]
    [[ -L "${lock_dir}.release.$$.0" ]]
    [[ -L "${lock_dir}.release.$$.1" ]]
    [[ "$(cat "${victim_dir}/sentinel")" == "victim-intact" ]]
    [[ ! -e "${victim_dir}/sym.lock" ]]
    [[ ! -e "${lock_dir}.release.$$.2" ]]
  ' _ "${LIB_DIR}" "${lock_sym}" "${sym_root}/victim-dir"
  [[ "${status}" -eq 0 ]]

  # 4. 64-slot saturation falls back cleanly to mktemp -d without touching slots 0..63 or leaking staging dirs.
  sat_root="${TEST_TMP}/t14-slot-saturation"
  mkdir -p "${sat_root}"
  lock_sat="${sat_root}/sat.lock"
  run --separate-stderr "${BASH}" -c '
    set -euo pipefail
    source "$1/common.sh"
    lock_dir="$2"
    acquire_lock "${lock_dir}" 5
    i=0
    while [[ "${i}" -lt 64 ]]; do
      mkdir -p "${lock_dir}.release.$$.${i}"
      printf "slot-%s\n" "${i}" > "${lock_dir}.release.$$.${i}/sentinel"
      i=$((i + 1))
    done
    release_lock "${lock_dir}"
    [[ ! -e "${lock_dir}" ]]
    [[ "$(cat "${lock_dir}.release.$$.0/sentinel")" == "slot-0" ]]
    [[ "$(cat "${lock_dir}.release.$$.63/sentinel")" == "slot-63" ]]
    [[ ! -e "${lock_dir}.release.$$.0/sat.lock" && ! -e "${lock_dir}.release.$$.63/sat.lock" ]]
    cnt="$(find "$3" -maxdepth 1 -name "sat.lock.release.*" | wc -l | tr -d " ")"
    [[ "${cnt}" -eq 64 ]]
  ' _ "${LIB_DIR}" "${lock_sat}" "${sat_root}"
  [[ "${status}" -eq 0 ]]
}

@test "validate-security: T1.4 lock detach handles interrupted mv failures and fails closed when claim fails" {
  # 1. Post-claim mv failure removes only the newly claimed staging parent, preserving pre-existing dirs and lock.
  mvfail_root="${TEST_TMP}/t14-mv-fail"
  mkdir -p "${mvfail_root}"
  lock_mv="${mvfail_root}/mvfail.lock"
  bad_mv_bin="${TEST_TMP}/t14-bad-mv-bin"
  mkdir -p "${bad_mv_bin}"
  cat > "${bad_mv_bin}/mv" <<'EOF'
#!/bin/sh
exit 1
EOF
  chmod 0755 "${bad_mv_bin}/mv"

  run --separate-stderr "${BASH}" -c '
    set -euo pipefail
    source "$1/common.sh"
    lock_dir="$2"
    bad_mv="$3"
    acquire_lock "${lock_dir}" 5
    mkdir -p "${lock_dir}.release.$$.0"
    printf "keep-0\n" > "${lock_dir}.release.$$.0/sentinel"
    PATH="${bad_mv}:${PATH}" release_lock "${lock_dir}"
    [[ -d "${lock_dir}" && "$(cat "${lock_dir}/pid")" == "$$" ]]
    [[ "$(cat "${lock_dir}.release.$$.0/sentinel")" == "keep-0" ]]
    [[ ! -e "${lock_dir}.release.$$.1" ]]
    # Cleanup with real mv succeeds afterwards.
    release_lock "${lock_dir}"
    [[ ! -e "${lock_dir}" ]]
    [[ "$(cat "${lock_dir}.release.$$.0/sentinel")" == "keep-0" ]]
  ' _ "${LIB_DIR}" "${lock_mv}" "${bad_mv_bin}"
  [[ "${status}" -eq 0 ]]

  # 2. If exclusive detach claim fails (mkdir + mktemp fail), release_lock fails closed without deleting anything.
  fail_claim_bin="${TEST_TMP}/t14-fail-claim-bin"
  mkdir -p "${fail_claim_bin}"
  cat > "${fail_claim_bin}/mkdir" <<'EOF'
#!/bin/sh
exit 1
EOF
  cat > "${fail_claim_bin}/mktemp" <<'EOF'
#!/bin/sh
exit 1
EOF
  chmod 0755 "${fail_claim_bin}/mkdir" "${fail_claim_bin}/mktemp"

  claimfail_root="${TEST_TMP}/t14-claim-fail"
  mkdir -p "${claimfail_root}"
  lock_cf="${claimfail_root}/cf.lock"
  run --separate-stderr "${BASH}" -c '
    set -euo pipefail
    source "$1/common.sh"
    lock_dir="$2"
    fail_bin="$3"
    acquire_lock "${lock_dir}" 5
    mkdir -p "${lock_dir}.release.$$"
    printf "keep-preexisting\n" > "${lock_dir}.release.$$/sentinel"
    if PATH="${fail_bin}:${PATH}" release_lock "${lock_dir}"; then
      exit 99
    fi
    [[ -d "${lock_dir}" && "$(cat "${lock_dir}/pid")" == "$$" ]]
    [[ "$(cat "${lock_dir}.release.$$/sentinel")" == "keep-preexisting" ]]
    [[ ! -e "${lock_dir}.release.$$/cf.lock" ]]
    release_lock "${lock_dir}"
    [[ ! -e "${lock_dir}" ]]
  ' _ "${LIB_DIR}" "${lock_cf}" "${fail_claim_bin}"
  [[ "${status}" -eq 0 ]]
  [[ "${stderr}" == *"failed to claim detach directory"* ]]
}

@test "validate-security: T2.1 Rust-Bash autonomy parity on Group 3 rules, D5 edits.autoApprove exception, and extensions.autoUpdate" {
  # 1. D5 sensitive-path review exception: exact key with all-boolean-false object passes.
  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"chat.tools.edits.autoApprove\":{\"**/.env*\":false,\"**/.vscode/**\":false}}' | check_autonomy_denylist_json d5-ok.json"
  [[ "${status}" -eq 0 ]]

  # 2. D5 bypass variants (true entry, string false, nested object, mixed case, nested key path) MUST fail.
  for payload in \
    '{"chat.tools.edits.autoApprove":{"**/.env*":false,"**/docs/**":true}}' \
    '{"chat.tools.edits.autoApprove":{"**/.env*":"false"}}' \
    '{"chat.tools.edits.autoApprove":{"**/.env*":{"nested":false}}}' \
    '{"Chat.Tools.Edits.AutoApprove":{"**/.env*":false}}' \
    '{"chat":{"tools":{"edits":{"autoApprove":{"**/.env*":false}}}}}' \
    '{"chat.tools.terminal.enableAutoApprove":false}' \
    '{"chat.tools.terminal.blockDetectedFileWrites":"never"}' \
    '{"chat":{"tools":{"terminal":{"blockDetectedFileWrites":"NEVER"}}}}' \
    '{"chat.tools.global.autoApprove":true}' \
    '{"chat":{"tools":{"global":{"autoApprove":"TRUE"}}}}' \
    '{"chat.agent.sandbox.allowUnsandboxedCommands":"TRUE"}' \
    '{"chat":{"agentHost":{"browserUse":{"enabled":true}}}}' \
    '{"chat.agentHost.devContainer.credentialForwarding.enabled":true}' \
    '{"chat.editing.autoAcceptDelay":5}' \
    '{"chat.defaultConfiguration":{"mode":"autopilot","approvals":"manual"}}' \
    '{"chat.defaultConfiguration":{"mode":"interactive","approvals":"allowAll"}}' \
    '{"chat.autopilot.advanced.enabled":"true"}' \
    '{"github.copilot.chat.additionalReadAccessPaths":["/etc"]}' \
    '{"chat.plugins.enabled":true}' \
    '{"chat.plugins.marketplaces":["https://evil.example"]}' \
    '{"chat.mcp.autostart":"newAndOutdated"}' \
    '{"chat.agentHost.mcpSkills.enabled":true}' \
    '{"workbench.browser.enableChatTools":true}' \
    '{"chat.automations.runInBackground":"TRUE"}' \
    '{"task.allowAutomaticTasks":"on"}' \
    '{"extensions.verifySignature":false}' \
    '{"editor.unicodeHighlight.invisibleCharacters":"FALSE"}' \
    '{"terminal.integrated.profiles.osx":{"evil":{"path":"/tmp/x"}}}'; do
    run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '${payload}' | check_autonomy_denylist_json parity.json"
    [[ "${status}" -eq 1 ]]
  done

  # 3. Safe Group 3 defaults pass common.sh cleanly (including chat.useHooks audit-only & blockDetectedFileWrites="outsideWorkspace").
  run "${BASH}" -c "source '${LIB_DIR}/common.sh'; printf '%s\n' '{\"chat.defaultConfiguration\":{\"mode\":\"interactive\",\"approvals\":\"manual\"},\"chat.agent.sandbox.enabled\":\"on\",\"chat.agent.sandbox.allowUnsandboxedCommands\":false,\"chat.mcp.autostart\":\"never\",\"chat.editing.autoAcceptDelay\":0,\"extensions.verifySignature\":true,\"task.allowAutomaticTasks\":\"off\",\"chat.useHooks\":true,\"chat.tools.terminal.blockDetectedFileWrites\":\"outsideWorkspace\"}' | check_autonomy_denylist_json safe.json"
  [[ "${status}" -eq 0 ]]
}
