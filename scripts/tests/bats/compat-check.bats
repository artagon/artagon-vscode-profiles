#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

# Start a one-shot/multi-request local Ruby HTTP mock server serving a JSON file.
# Sets MOCK_MP_URL and MOCK_MP_PID.
start_mock_marketplace() {
  local resp_file="${1}"
  local port_file="${TEST_TMP}/mp-port.$$"
  ruby -rsocket -e '
    resp = File.read(ARGV[0])
    port_file = ARGV[1]
    srv = TCPServer.new("127.0.0.1", 0)
    File.write(port_file, srv.addr[1].to_s)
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
      body = resp
      sock.write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}")
      sock.close
    end
  ' "${resp_file}" "${port_file}" >/dev/null 2>&1 &
  MOCK_MP_PID=$!
  local i=0
  while [[ ! -s "${port_file}" && "${i}" -lt 50 ]]; do
    sleep 0.05
    i=$((i + 1))
  done
  local port
  port="$(cat "${port_file}")"
  MOCK_MP_URL="http://127.0.0.1:${port}"
}

stop_mock_marketplace() {
  if [[ -n "${MOCK_MP_PID:-}" ]]; then
    kill "${MOCK_MP_PID}" 2>/dev/null || true
    wait "${MOCK_MP_PID}" 2>/dev/null || true
    unset MOCK_MP_PID
  fi
}

teardown() {
  stop_mock_marketplace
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

@test "compat: vspcli apply --check-compat=off succeeds offline and guides users to vsp dev compat" {
  ws="$(make_workspace rust Cargo.toml)"
  run --separate-stderr vspcli apply --target=workspace --check-compat=off "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ "${stderr}" == *"vsp dev compat"* ]]
  [[ -f "${ws}/.vscode/extensions.json" ]]
}

@test "compat: vsp dev compat stable-first selection, prerelease-only fallback, incompatible engine exit 1, and NOT_FOUND" {
  require_bin ruby
  resp="${TEST_TMP}/mp-resp.json"
  cat > "${resp}" <<'EOF'
{
  "results": [{
    "extensions": [
      {
        "publisher": {"publisherName": "rust-lang"},
        "extensionName": "rust-analyzer",
        "versions": [
          {"version": "0.5.0-pre", "properties": [
            {"key": "Microsoft.VisualStudio.Code.PreRelease", "value": "true"},
            {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.999.0"}
          ]},
          {"version": "0.4.1", "properties": [
            {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.90.0"}
          ]}
        ]
      },
      {
        "publisher": {"publisherName": "astral-sh"},
        "extensionName": "ty",
        "versions": [
          {"version": "0.0.1-pre", "properties": [
            {"key": "Microsoft.VisualStudio.Code.PreRelease", "value": "true"},
            {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.95.0"}
          ]}
        ]
      },
      {
        "publisher": {"publisherName": "future"},
        "extensionName": "too-new",
        "versions": [
          {"version": "2.0.0", "properties": [
            {"key": "Microsoft.VisualStudio.Code.Engine", "value": ">=1.200.0"}
          ]}
        ]
      }
    ]
  }]
}
EOF
  start_mock_marketplace "${resp}"

  # Case 1: stable-first (rust-analyzer picks 0.4.1) + prerelease-only fallback (astral-sh.ty) -> exit 0!
  ext_ok="${TEST_TMP}/ok-exts.json"
  printf '[{"identifier":{"id":"rust-lang.rust-analyzer"}},{"identifier":{"id":"astral-sh.ty"}}]\n' > "${ext_ok}"
  VSP_MARKETPLACE_API_URL="${MOCK_MP_URL}" \
    run vsp_run dev compat --extensions-file "${ext_ok}" --vscode-version 1.151.0 --json
  [[ "${status}" -eq 0 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.summary.incompatible')" -eq 0 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.summary.not_found')" -eq 0 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.extensions[] | select(.id == "rust-lang.rust-analyzer") | .version')" == "0.4.1" ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.extensions[] | select(.id == "rust-lang.rust-analyzer") | .prerelease')" == "false" ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.extensions[] | select(.id == "astral-sh.ty") | .prerelease')" == "true" ]]

  # Case 2: incompatible engine (>=1.200.0 vs 1.151.0) + missing NOT_FOUND -> exit 1!
  ext_bad="${TEST_TMP}/bad-exts.json"
  printf '[{"identifier":{"id":"future.too-new"}},{"identifier":{"id":"ghost.missing-ext"}}]\n' > "${ext_bad}"
  VSP_MARKETPLACE_API_URL="${MOCK_MP_URL}" \
    run vsp_run dev compat --extensions-file "${ext_bad}" --vscode-version 1.151.0 --json
  [[ "${status}" -eq 1 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.summary.incompatible')" -eq 1 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.summary.not_found')" -eq 1 ]]
}

@test "compat: handles partial responses, deduplicates mixed-case IDs, and fails closed (exit 7) when Marketplace is unreachable" {
  require_bin ruby
  ext_canary="${TEST_TMP}/canary.json"
  printf '[{"identifier":{"id":"rust-lang.rust-analyzer"}}]\n' > "${ext_canary}"

  # Unreachable Marketplace URL must fail closed with exit 7 (IncompleteObservation).
  VSP_MARKETPLACE_API_URL="http://127.0.0.1:1" \
    run vsp_run dev compat --extensions-file "${ext_canary}" --vscode-version 1.151.0 --json
  [[ "${status}" -eq 7 ]]

  resp="${TEST_TMP}/partial-mp.json"
  cat > "${resp}" <<'EOF'
{
  "results": [{
    "extensions": [
      {
        "publisher": {"publisherName": "rust-lang"},
        "extensionName": "rust-analyzer",
        "versions": [{"version": "0.3.3130", "properties": [{"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.144.0"}]}]
      },
      {
        "publisher": {"publisherName": "unrelated"},
        "extensionName": "extra",
        "versions": [{"version": "1.0.0", "properties": [{"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.0.0"}]}]
      }
    ]
  }]
}
EOF
  start_mock_marketplace "${resp}"

  ext_dup="${TEST_TMP}/dup.json"
  printf '[{"identifier":{"id":"rust-lang.rust-analyzer"}},{"identifier":{"id":"RUST-LANG.RUST-ANALYZER"}},{"identifier":{"id":"missing.one"}}]\n' > "${ext_dup}"
  VSP_MARKETPLACE_API_URL="${MOCK_MP_URL}" \
    run vsp_run dev compat --extensions-file "${ext_dup}" --vscode-version 1.151.0 --json
  [[ "${status}" -eq 1 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.summary.total')" -eq 2 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.summary.compatible')" -eq 1 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.summary.not_found')" -eq 1 ]]
}

@test "compat: malformed extensions file and unknown profile fail closed cleanly" {
  bad_ext="${TEST_TMP}/broken-exts.json"
  printf '[{"identifier":{"id":"rust-lang.rust-analyzer"}}] trailing\n' > "${bad_ext}"
  run vsp_run dev compat --extensions-file "${bad_ext}" --vscode-version 1.151.0
  [[ "${status}" -ne 0 ]]

  run vsp_run dev compat --vscode-version 1.151.0 nonexistent-profile-xyz
  [[ "${status}" -eq 2 ]]
}
