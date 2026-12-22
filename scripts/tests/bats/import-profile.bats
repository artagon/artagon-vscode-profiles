#!/usr/bin/env bats
# bats file_tags=no-parallel

bats_require_minimum_version 1.5.0
load test_helper

setup() {
  setup_hermetic_env
  install_code_mock "${TEST_TMP}/bin"
}

teardown() {
  if [[ -n "${VSIX_SRV_PID:-}" ]]; then
    kill "${VSIX_SRV_PID}" 2>/dev/null || true
    wait "${VSIX_SRV_PID}" 2>/dev/null || true
    unset VSIX_SRV_PID
  fi
  unset ARTAGON_VSCODE_DEPRECATION_SEEN ARTAGON_VSCODE_DEPRECATION_ACK \
        ARTAGON_VSCODE_DEPRECATION_SUMMARY ARTAGON_VSCODE_DEPRECATION_COUNT \
        ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER ARTAGON_VSCODE_BYPASS_PINS \
        ARTAGON_VSCODE_ALLOW_TEST_PIN_URL ARTAGON_VSCODE_ALLOW_UNLOCKED \
        ARTAGON_VSCODE_MARKETPLACE_API_URL ARTAGON_VSCODE_PINS_FILE \
        FAILING_EXTS VSCODE_USER_DIR VSCODE_USER_DATA_DIR VSPCLI_ROOT \
        VSCODE_VSIX_CACHE_DIR VSCODE_BATCH_INSTALL VSP_COMPAT_VSPCLI \
        VSP_FORCE_BASH VSP_USE_RUST_SHIM CODE_MOCK_STATE_DIR CODE_LOG
  export PATH="${REAL_ORIG_PATH}"
  if [[ -n "${TEST_TMP:-}" ]] && [[ "${TEST_TMP}" != "${BATS_TEST_TMPDIR:-}" ]]; then
    rm -rf "${TEST_TMP}"
  fi
}

profile_settings() {
  local prof_dir
  prof_dir="$(find "${VSCODE_USER_DIR}/profiles" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
  [[ -n "${prof_dir}" ]] || return 1
  printf '%s\n' "${prof_dir}/settings.json"
}

# ---------------------------------------------------------------------------
# Graceful theme fallback (all 4 cases + preferredDarkColorTheme)
# ---------------------------------------------------------------------------

@test "graceful-defaults: strips colorTheme AND preferredDarkColorTheme when theme extension fails" {
  bundle="${TEST_TMP}/with-tokyo.code-profile"
  make_bundle "${bundle}" \
    "workbench.colorTheme=Tokyo Night" \
    "workbench.preferredDarkColorTheme=Tokyo Night" \
    -- enkia.tokyo-night github.copilot-chat
  FAILING_EXTS="enkia.tokyo-night" run import_profile test-profile "${bundle}"
  [[ "${status}" -ne 0 ]]
  settings="$(profile_settings)"
  [[ "$(jq 'has("workbench.colorTheme")' "${settings}")" == "false" ]]
  [[ "$(jq 'has("workbench.preferredDarkColorTheme")' "${settings}")" == "false" ]]
}

@test "graceful-defaults: strips iconTheme and productIconTheme independently when respective extensions fail" {
  bundle="${TEST_TMP}/with-both.code-profile"
  make_bundle "${bundle}" \
    "workbench.colorTheme=Tokyo Night" \
    "workbench.iconTheme=catppuccin-mocha" \
    "workbench.productIconTheme=fluent-icons" \
    -- enkia.tokyo-night catppuccin.catppuccin-vsc-icons miguelsolorio.fluent-icons
  FAILING_EXTS="catppuccin.catppuccin-vsc-icons,miguelsolorio.fluent-icons" run import_profile test-profile "${bundle}"
  [[ "${status}" -ne 0 ]]
  settings="$(profile_settings)"
  [[ "$(jq 'has("workbench.iconTheme")' "${settings}")" == "false" ]]
  [[ "$(jq 'has("workbench.productIconTheme")' "${settings}")" == "false" ]]
  [[ "$(jq -r '."workbench.colorTheme"' "${settings}")" == "Tokyo Night" ]]
}

@test "graceful-defaults: preserves built-in theme name when an unrelated extension fails" {
  bundle="${TEST_TMP}/with-builtin.code-profile"
  make_bundle "${bundle}" \
    "workbench.colorTheme=Default Dark Modern" \
    -- github.copilot-chat enkia.tokyo-night
  FAILING_EXTS="github.copilot-chat" run import_profile test-profile "${bundle}"
  [[ "${status}" -ne 0 ]]
  settings="$(profile_settings)"
  [[ "$(jq -r '."workbench.colorTheme"' "${settings}")" == "Default Dark Modern" ]]
}

@test "graceful-defaults: byte-identical settings on happy path; explicit ID stripped on failure" {
  bundle="${TEST_TMP}/happy.code-profile"
  make_bundle "${bundle}" "workbench.colorTheme=Tokyo Night" -- enkia.tokyo-night
  run import_profile happy-prof "${bundle}"
  [[ "${status}" -eq 0 ]]
  settings="$(profile_settings)"
  diff -u <(jq -S '.settings' "${bundle}") <(jq -S . "${settings}")

  rm -rf "${VSCODE_USER_DIR}/profiles" "${VSCODE_USER_DIR}/globalStorage/storage.json"
  bundle2="${TEST_TMP}/explicit-id.code-profile"
  make_bundle "${bundle2}" "workbench.colorTheme=enkia.tokyo-night" -- enkia.tokyo-night
  FAILING_EXTS="enkia.tokyo-night" run import_profile explicit-prof "${bundle2}"
  [[ "${status}" -ne 0 ]]
  settings2="$(profile_settings)"
  [[ "$(jq 'has("workbench.colorTheme")' "${settings2}")" == "false" ]]
}

# ---------------------------------------------------------------------------
# Pre-v2 bundle migration, settings-only, malformed types, --no-ai, autonomy deny-list
# ---------------------------------------------------------------------------

@test "import: real pre-v2 general.code-profile fixture skips superseded/retired/removed cleanly" {
  fixture="${REPO_ROOT}/scripts/tests/bats/fixtures/pre-v2-general.code-profile"
  [[ -f "${fixture}" ]]
  run --separate-stderr import_profile legacy-gen "${fixture}"
  [[ "${status}" -eq 0 ]]
  ! grep -q 'ext=foxundermoon.shell-format' "${CODE_LOG}"
  ! grep -q 'ext=mikestead.dotenv' "${CODE_LOG}"
  ! grep -q 'ext=mutantdino.resourcemonitor' "${CODE_LOG}"
  ! grep -q 'ext=oderwat.indent-rainbow' "${CODE_LOG}"
  ! grep -q 'ext=tamasfe.even-better-toml' "${CODE_LOG}"
  grep -q 'ext=enkia.tokyo-night' "${CODE_LOG}"
  grep -q 'ext=redhat.vscode-yaml' "${CODE_LOG}"
}

@test "import: skips compromised extension with security warning and never installs it" {
  bundle="${TEST_TMP}/comp.code-profile"
  make_bundle "${bundle}" -- JScearcy.rust-doc-viewer enkia.tokyo-night
  run import_profile comp-prof "${bundle}"
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"compromised"* ]]
  ! grep -qi 'jscearcy.rust-doc-viewer' "${CODE_LOG}"
  grep -q 'ext=enkia.tokyo-night' "${CODE_LOG}"
}

@test "import: supports settings-only bundle and rejects malformed .settings / .extensions.enabled types" {
  s_only="${TEST_TMP}/settings-only.code-profile"
  printf '{"settings":{"editor.tabSize":4}}\n' > "${s_only}"
  run import_profile settings-only-prof "${s_only}"
  [[ "${status}" -eq 0 ]]

  bad_s="${TEST_TMP}/bad-settings.code-profile"
  printf '{"settings":"oops"}\n' > "${bad_s}"
  run import_profile bad-s-prof "${bad_s}"
  [[ "${status}" -ne 0 ]]

  bad_e="${TEST_TMP}/bad-ext.code-profile"
  printf '{"settings":{},"extensions":{"enabled":"not-an-array"}}\n' > "${bad_e}"
  run import_profile bad-e-prof "${bad_e}"
  [[ "${status}" -ne 0 ]]
}

@test "import: --no-ai strips AI extensions (including Antigravity), chat/inlineChat keys, restores quickSuggestions, and sets chat.disableAIFeatures=true" {
  bundle="${TEST_TMP}/ai-bundle.code-profile"
  jq -n '{
    settings: {
      "editor.tabSize": 2,
      "editor.inlineSuggest.enabled": true,
      "editor.inlineSuggest.fontFamily": "Monaspace Krypton NF",
      "editor.quickSuggestions": { "other": "offWhenInlineCompletions", "comments": "off", "strings": "off" },
      "chat.agent.enabled": true,
      "chat.mcp.customUnenumerated": true,
      "inlineChat.holdToSpeech": false,
      "antigravity.enableInlineDiff": true,
      "claudeCode.preferredLocation": "sidebar"
    },
    extensions: {
      enabled: ["enkia.tokyo-night", "google.google-antigravity", "anthropic.claude-code", "openai.chatgpt", "github.copilot-chat"]
    }
  }' > "${bundle}"
  run import_profile --no-ai no-ai-prof "${bundle}"
  [[ "${status}" -eq 0 ]]
  ! grep -qE 'ext=(google\.google-antigravity|anthropic\.claude-code|openai\.chatgpt|github\.copilot-chat)$' "${CODE_LOG}"
  grep -q 'ext=enkia.tokyo-night' "${CODE_LOG}"
  settings="$(profile_settings)"
  [[ "$(jq -r '."chat.disableAIFeatures"' "${settings}")" == "true" ]]
  [[ "$(jq -r '."editor.quickSuggestions".other' "${settings}")" == "on" ]]
  [[ "$(jq -r '."editor.inlineSuggest.enabled"' "${settings}")" == "true" ]]
  [[ "$(jq 'has("chat.agent.enabled") or has("chat.mcp.customUnenumerated") or has("inlineChat.holdToSpeech") or has("editor.inlineSuggest.fontFamily") or has("antigravity.enableInlineDiff") or has("claudeCode.preferredLocation")' "${settings}")" == "false" ]]
}

@test "import: rejects unsafe autonomy keys in bundle .settings (exit 5) unless --allow-unsafe-settings is passed" {
  bundle="${TEST_TMP}/unsafe.code-profile"
  jq -n '{
    settings: { "chat.tools.terminal.autoApprove": true },
    extensions: { enabled: ["enkia.tokyo-night"] }
  }' > "${bundle}"

  run --separate-stderr import_profile unsafe-prof "${bundle}"
  [[ "${status}" -eq 5 ]]
  [[ "${stderr}" == *"deny-list"* ]]
  [[ ! -d "${VSCODE_USER_DIR}/profiles" ]]

  run import_profile --allow-unsafe-settings unsafe-prof "${bundle}"
  [[ "${status}" -eq 0 ]]
}

# ---------------------------------------------------------------------------
# storage.json safety (running VS Code, duplicate names, malformed storage)
# ---------------------------------------------------------------------------

@test "import: refuses storage.json mutation while VS Code is running (exit 5) unless --force" {
  bundle="${TEST_TMP}/run-guard.code-profile"
  make_bundle "${bundle}" -- enkia.tokyo-night

  ARTAGON_VSCODE_TEST_RUNNING=1 run --separate-stderr import_profile guard-prof "${bundle}"
  [[ "${status}" -eq 5 ]]
  [[ "${stderr}" == *"VS Code appears to be running"* ]]

  ARTAGON_VSCODE_TEST_RUNNING=1 run import_profile --force guard-prof "${bundle}"
  [[ "${status}" -eq 0 ]]
}

@test "import: rejects duplicate profile entries and malformed storage.json cleanly" {
  bundle="${TEST_TMP}/dup.code-profile"
  make_bundle "${bundle}" -- enkia.tokyo-night

  printf '{"userDataProfiles":[{"name":"dup","location":"aaaa1111"},{"name":"dup","location":"bbbb2222"}]}\n' \
    > "${VSCODE_USER_DIR}/globalStorage/storage.json"
  run --separate-stderr import_profile dup "${bundle}"
  [[ "${status}" -ne 0 ]]
  [[ "${stderr}" == *"duplicate"* ]]

  printf 'not json\n' > "${VSCODE_USER_DIR}/globalStorage/storage.json"
  run --separate-stderr import_profile broken "${bundle}"
  [[ "${status}" -ne 0 ]]
}

# ---------------------------------------------------------------------------
# SHA256SUMS, publisher allowlist, and case-insensitive VSIX pins
# ---------------------------------------------------------------------------

@test "sha256sums: match passes cleanly, mismatch fails closed (exit 5) before write, missing/unlisted warns" {
  bundle_dir="${TEST_TMP}/exports"
  mkdir -p "${bundle_dir}"
  bundle="${bundle_dir}/rust.code-profile"
  make_bundle "${bundle}" -- enkia.tokyo-night

  # Missing manifest -> warn & proceed
  run import_profile p1 "${bundle}"
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"SHA256SUMS not found"* ]]

  # Mismatch -> hard fail (exit 5) before any write
  rm -rf "${VSCODE_USER_DIR}/profiles" "${VSCODE_USER_DIR}/globalStorage/storage.json"
  printf '%s  %s\n' "0000000000000000000000000000000000000000000000000000000000000000" "rust.code-profile" > "${bundle_dir}/SHA256SUMS"
  run --separate-stderr import_profile p2 "${bundle}"
  [[ "${status}" -eq 5 ]]
  [[ "${stderr}" == *"SHA256SUMS mismatch"* || "${stderr}" == *"SHA-256 mismatch"* ]]
  [[ ! -d "${VSCODE_USER_DIR}/profiles" ]]

  # Unlisted -> warn & proceed
  printf '%s  %s\n' "0000000000000000000000000000000000000000000000000000000000000000" "other.code-profile" > "${bundle_dir}/SHA256SUMS"
  run import_profile p3 "${bundle}"
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == *"not listed in"* && "${output}" == *"SHA256SUMS"* ]]

  # Exact match -> no checksum warning
  source "${LIB_DIR}/common.sh"
  h="$(sha256_for_file "${bundle}")"
  printf '%s  %s\n' "${h}" "rust.code-profile" > "${bundle_dir}/SHA256SUMS"
  run import_profile p4 "${bundle}"
  [[ "${status}" -eq 0 ]]
  [[ "${output}" != *"SHA256SUMS not found"* && "${output}" != *"mismatch"* ]]
}

@test "publisher-allowlist: rejects unknown publisher before storage write (exit 5); env override bypasses with warning" {
  bundle="${TEST_TMP}/typosquat.code-profile"
  make_bundle "${bundle}" -- evilco.bad-actor

  run --separate-stderr import_profile p-evil "${bundle}"
  [[ "${status}" -eq 5 ]]
  [[ "${stderr}" == *"evilco"* && "${stderr}" == *"allowlist"* ]]
  [[ ! -d "${VSCODE_USER_DIR}/profiles" ]]

  ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER=1 run --separate-stderr import_profile p-ok "${bundle}"
  [[ "${status}" -eq 0 ]]
  [[ "${stderr}" == *"ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER=1"* ]]
}

@test "vsix-pin: case-insensitive lookup verifies SHA-256 VSIX and fails closed (exit 5) on hash mismatch" {
  require_bin ruby
  vsix_payload="${TEST_TMP}/fake-tokyo.vsix"
  printf 'FAKE-VSIX-BINARY-CONTENT-V1\n' > "${vsix_payload}"
  source "${LIB_DIR}/common.sh"
  good_sha="$(sha256_for_file "${vsix_payload}")"

  port_file="${TEST_TMP}/vsix-port.$$"
  ruby -rsocket -e '
    data = File.binread(ARGV[0])
    port_file = ARGV[1]
    srv = TCPServer.new("127.0.0.1", 0)
    File.write(port_file, srv.addr[1].to_s)
    loop do
      sock = srv.accept
      while (line = sock.gets)
        break if line == "\r\n" || line == "\n"
      end
      sock.write("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: #{data.bytesize}\r\nConnection: close\r\n\r\n")
      sock.write(data)
      sock.close
    end
  ' "${vsix_payload}" "${port_file}" >/dev/null 2>&1 &
  VSIX_SRV_PID=$!
  i=0
  while [[ ! -s "${port_file}" && "${i}" -lt 50 ]]; do sleep 0.05; i=$((i + 1)); done
  vsix_url="http://127.0.0.1:$(cat "${port_file}")/enkia.tokyo-night.vsix"

  # Uppercase extension ID in bundle matches lowercase pin key!
  bundle="${TEST_TMP}/pinned.code-profile"
  make_bundle "${bundle}" -- ENKIA.Tokyo-Night
  pins="${TEST_TMP}/pins.json"
  jq -n --arg sha "${good_sha}" --arg url "${vsix_url}" \
    '{version:1, pins:{"enkia.tokyo-night":{version:"1.1.2", sha256:$sha, vsix_url:$url}}}' \
    > "${pins}"

  ARTAGON_VSCODE_PINS_FILE="${pins}" ARTAGON_VSCODE_ALLOW_TEST_PIN_URL=1 \
    run import_profile pin-ok "${bundle}"
  [[ "${status}" -eq 0 ]]
  grep -q 'target=.*\.vsix$' "${CODE_LOG}"

  # Hash mismatch must fail closed (exit 5) with zero installs!
  bad_pins="${TEST_TMP}/bad-pins.json"
  jq -n --arg url "${vsix_url}" \
    '{version:1, pins:{"enkia.tokyo-night":{version:"1.1.2", sha256:"0000000000000000000000000000000000000000000000000000000000000000", vsix_url:$url}}}' \
    > "${bad_pins}"
  : > "${CODE_LOG}"
  ARTAGON_VSCODE_PINS_FILE="${bad_pins}" ARTAGON_VSCODE_ALLOW_TEST_PIN_URL=1 \
    run --separate-stderr import_profile pin-bad "${bundle}"
  [[ "${status}" -eq 5 ]]
  [[ "${stderr}" == *"SHA-256 mismatch"* || "${stderr}" == *"sha256 mismatch"* ]]
  ! grep -q 'action=install' "${CODE_LOG}"
}

@test "import: batched install runs in one code invocation and falls back cleanly on single-extension failure" {
  bundle="${TEST_TMP}/batch.code-profile"
  make_bundle "${bundle}" "workbench.colorTheme=Tokyo Night" -- enkia.tokyo-night github.copilot-chat editorconfig.editorconfig

  # Happy path: all 3 extensions installed in a SINGLE batched `code` invocation!
  run import_profile batch-ok "${bundle}"
  [[ "${status}" -eq 0 ]]
  [[ "$(grep -c 'action=install_call count=3 ' "${CODE_LOG}")" -eq 1 ]]

  # Single-extension failure in batch falls back cleanly to per-extension attribution & strips dangling theme.
  rm -rf "${VSCODE_USER_DIR}/profiles" "${VSCODE_USER_DIR}/globalStorage/storage.json"
  : > "${CODE_LOG}"
  FAILING_EXTS="enkia.tokyo-night" run import_profile batch-fallback "${bundle}"
  [[ "${status}" -ne 0 ]]
  settings="$(profile_settings)"
  [[ "$(jq 'has("workbench.colorTheme")' "${settings}")" == "false" ]]
  grep -q 'action=install .*ext=github.copilot-chat ' "${CODE_LOG}"
  grep -q 'action=install .*ext=editorconfig.editorconfig ' "${CODE_LOG}"
}

@test "common: is_vscode_running detects macOS & Linux VS Code binaries while ignoring out/cli.js and unrelated commands" {
  stub_bin="${TEST_TMP}/ps-stub"
  mkdir -p "${stub_bin}"
  cat > "${stub_bin}/uname" <<'EOF'
#!/bin/sh
printf '%s\n' "${FAKE_UNAME:-Darwin}"
EOF
  cat > "${stub_bin}/ps" <<'EOF'
#!/bin/sh
printf '%s\n' "${FAKE_PS_OUT}"
EOF
  chmod 0755 "${stub_bin}/uname" "${stub_bin}/ps"

  # 1. macOS desktop binary Contents/MacOS/Code => detected (exit 0).
  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Darwin" \
    FAKE_PS_OUT="/Applications/Visual Studio Code.app/Contents/MacOS/Code" \
    run "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 0 ]]

  # 2. macOS transient CLI out/cli.js => NOT detected (exit 1).
  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Darwin" \
    FAKE_PS_OUT="/Applications/Visual Studio Code.app/Contents/MacOS/Code /Applications/Visual Studio Code.app/Contents/Resources/app/out/cli.js --profile ai --install-extension foo.bar" \
    run "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 1 ]]

  # 3. macOS unrelated command mentioning VS Code path in argv[1+] => NOT detected (exit 1).
  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Darwin" \
    FAKE_PS_OUT="codesign -dv /Applications/Visual Studio Code.app/Contents/MacOS/Code" \
    run "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 1 ]]

  # 4. Linux desktop binary /usr/share/code/code => detected (exit 0), out/cli.js & ls /home/u/code => NOT detected (exit 1).
  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Linux" \
    FAKE_PS_OUT="/usr/share/code/code --unity-launch" \
    run "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 0 ]]

  PATH="${stub_bin}:${PATH}" ARTAGON_VSCODE_TEST_RUNNING="" FAKE_UNAME="Linux" \
    FAKE_PS_OUT="ls /home/user/code
/usr/share/code/code /usr/share/code/resources/app/out/cli.js --install-extension foo.bar" \
    run "${BASH}" -c "source '${LIB_DIR}/common.sh'; is_vscode_running"
  [[ "${status}" -eq 1 ]]
}
