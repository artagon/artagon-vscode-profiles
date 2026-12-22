#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

@test "compose: rust profile includes core-editor + AI suite (Antigravity default) + rust extensions" {
  require_bin jq
  run vsp_run show rust --json
  [[ "${status}" -eq 0 ]]
  ids="$(printf '%s\n' "${output}" | jq -r '.extensions[]')"
  grep -Fxq "rust-lang.rust-analyzer" <<<"${ids}"
  grep -Fxq "google.google-antigravity" <<<"${ids}"
  grep -Fxq "anthropic.claude-code" <<<"${ids}"
  grep -Fxq "openai.chatgpt" <<<"${ids}"
  grep -Fxq "github.copilot-chat" <<<"${ids}"
  ! grep -Fxqi "jscearcy.rust-doc-viewer" <<<"${ids}"
}

@test "compose: ai-copilot pack contains ONLY github.copilot-chat (no Antigravity/Claude/Codex/legacy copilot)" {
  require_bin jq
  run bash -c "LC_ALL=C awk -f '${LIB_DIR}/jsonc-strip.awk' '${REPO_ROOT}/packs/ai-copilot.jsonc' | jq -r '(.extensions.workspace + .extensions.profile)[]'"
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == "github.copilot-chat" ]]
}

@test "compose: ai-agents pack makes Google Antigravity default-first alongside Claude, Codex, and Copilot Chat" {
  require_bin jq
  run bash -c "LC_ALL=C awk -f '${LIB_DIR}/jsonc-strip.awk' '${REPO_ROOT}/packs/ai-agents.jsonc' | jq -r '.extensions.profile[0]'"
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == "google.google-antigravity" ]]
  run bash -c "LC_ALL=C awk -f '${LIB_DIR}/jsonc-strip.awk' '${REPO_ROOT}/packs/ai-agents.jsonc' | jq -r '.extensions.profile | sort | join(\",\")'"
  [[ "${status}" -eq 0 ]]
  [[ "${output}" == "anthropic.claude-code,github.copilot-chat,google.google-antigravity,openai.chatgpt" ]]
}

@test "compose: rust toolchain pack declares zero AI extensions" {
  require_bin jq
  run bash -c "LC_ALL=C awk -f '${LIB_DIR}/jsonc-strip.awk' '${REPO_ROOT}/packs/rust.jsonc' | jq -r '(.extensions.workspace + .extensions.profile)[]'"
  [[ "${status}" -eq 0 ]]
  ! grep -qiE 'copilot|claude|chatgpt|antigravity|gemini' <<<"${output}"
}

@test "compose: composed profile extensions contain zero duplicates" {
  require_bin jq
  run vsp_run show ai-plus --json
  [[ "${status}" -eq 0 ]]
  cnt="$(printf '%s\n' "${output}" | jq '[.extensions[] | select(. == "github.copilot-chat")] | length')"
  [[ "${cnt}" -eq 1 ]]
  total="$(printf '%s\n' "${output}" | jq '.extensions | length')"
  uniq_total="$(printf '%s\n' "${output}" | jq '.extensions | unique | length')"
  [[ "${total}" -eq "${uniq_total}" ]]
}

@test "compose: missing preset/pack exits 2" {
  run vsp_run show nonexistent-flavor
  [[ "${status}" -eq 2 ]]
}

@test "compose: all 15 exported bundles match vsp show --json extensions identically" {
  require_bin jq
  out_dir="${TEST_TMP}/compose-exports"
  run vsp_run export --out "${out_dir}"
  [[ "${status}" -eq 0 ]]
  for flavor in ai ai-copilot ai-plus astro cpp-clangd cpp-intellisense general general-minimal github-workflows java-gradle java-maven java-spring python rust shell; do
    bundle_set="$(jq -S '.extensions.enabled | sort | unique' "${out_dir}/${flavor}.code-profile")"
    show_set="$(vsp_run show "${flavor}" --json | jq -S '.extensions | sort | unique')"
    [[ "${bundle_set}" = "${show_set}" ]] || {
      echo "set mismatch for ${flavor}:" >&2
      diff -u <(printf '%s\n' "${bundle_set}") <(printf '%s\n' "${show_set}") >&2
      false
    }
  done
}

@test "compose: DX group extensions (rainbow-csv and dx-pro bookmarks) are present in general and ai-plus" {
  require_bin jq
  run vsp_run show general --json
  [[ "${status}" -eq 0 ]]
  printf '%s\n' "${output}" | jq -e '.extensions | index("mechatroner.rainbow-csv") != null' >/dev/null

  run vsp_run show ai-plus --json
  [[ "${status}" -eq 0 ]]
  printf '%s\n' "${output}" | jq -e '.extensions | index("alefragnani.bookmarks") != null' >/dev/null
  printf '%s\n' "${output}" | jq -e '.extensions | index("mechatroner.rainbow-csv") != null' >/dev/null
}

@test "compose: vsp sync --user --dry-run plans extensions without invoking code CLI" {
  install_code_mock "${TEST_TMP}/bin"
  run vsp_run sync --user --dry-run --json
  [[ "${status}" -eq 0 ]]
  [[ ! -f "${CODE_LOG}" ]]
}
