#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

@test "legacy: rust-profile-crisp resolves to preset rust + ux crisp" {
  run vsp_run diff --json -p rust-profile-crisp
  [[ "${status}" -eq 0 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.target.profile')" == "rust" ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.target.ux')" == "crisp" ]]
}

@test "legacy: web-astro-retina resolves to preset astro + ux retina" {
  run vsp_run diff --json -p web-astro-retina
  [[ "${status}" -eq 0 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.target.profile')" == "astro" ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.target.ux')" == "retina" ]]
}

@test "legacy: ai-profile-{crisp,retina} strictly resolve to ai-copilot (never upgraded to full AI suite)" {
  for pair in "ai-profile-crisp:crisp" "ai-profile-retina:retina"; do
    alias_name="${pair%%:*}"
    ux_name="${pair#*:}"
    run vsp_run diff --json -p "${alias_name}"
    [[ "${status}" -eq 0 ]]
    [[ "$(printf '%s\n' "${output}" | jq -r '.target.profile')" == "ai-copilot" ]]
    [[ "$(printf '%s\n' "${output}" | jq -r '.target.ux')" == "${ux_name}" ]]
    printf '%s\n' "${output}" | jq -e '.extension_changes | any(.id == "github.copilot-chat")' >/dev/null
    printf '%s\n' "${output}" | jq -e '.extension_changes | any(.id == "google.google-antigravity" or .id == "anthropic.claude-code" or .id == "openai.chatgpt") | not' >/dev/null
  done
}

@test "legacy: java-profile-crisp aliases to java-maven + crisp" {
  run vsp_run diff --json -p java-profile-crisp
  [[ "${status}" -eq 0 ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.target.profile')" == "java-maven" ]]
  [[ "$(printf '%s\n' "${output}" | jq -r '.target.ux')" == "crisp" ]]
}

@test "migration: repository has 15 canonical presets and zero modules/ or profiles/ directories" {
  [[ ! -d "${REPO_ROOT}/modules" ]]
  [[ ! -d "${REPO_ROOT}/profiles" ]]
  run vsp_run list presets
  [[ "${status}" -eq 0 ]]
  count="$(printf '%s\n' "${output}" | wc -l | tr -d ' ')"
  [[ "${count}" -eq 15 ]]
}

@test "migration: vsp dev dist materializes all 15 canonical + 22 legacy aliases with ai-profile-* matching ai-copilot" {
  dist_dir="${TEST_TMP}/dist-out"
  run vsp_run dev dist --out "${dist_dir}"
  [[ "${status}" -eq 0 ]]
  [[ "$(wc -l < "${dist_dir}/SHA256SUMS" | tr -d ' ')" -eq 37 ]]
  cmp -s "${dist_dir}/rust.code-profile" "${dist_dir}/rust-profile-crisp.code-profile"
  cmp -s "${dist_dir}/ai-copilot.code-profile" "${dist_dir}/ai-profile-crisp.code-profile"
  cmp -s "${dist_dir}/ai-copilot.code-profile" "${dist_dir}/ai-profile-retina.code-profile"
}

@test "migration: legacy vspcli --migrate-catalog exits 4 with completion guidance" {
  run --separate-stderr vspcli --migrate-catalog
  [[ "${status}" -eq 4 ]]
  [[ "${stderr}" == *"not available in vsp 3"* ]]
}
