#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

@test "rust-docs: rust workspace preserves locked hover defaults, enables closureCaptureHints, and configures Coverage Gutters" {
  require_bin jq
  ws="$(make_workspace rust Cargo.toml)"
  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]

  # Locked rust-analyzer@0.4.3134 manifest defaults are true, so the rust pack omits redundant
  # overrides while guaranteeing the workspace never sets them to false.
  inv="${REPO_ROOT}/catalog/settings-inventory.json"
  for k in \
    "rust-analyzer.hover.actions.enable" \
    "rust-analyzer.hover.documentation.enable" \
    "rust-analyzer.hover.links.enable" \
    "rust-analyzer.signatureInfo.documentation.enable"; do
    [[ "$(jq -r --arg k "${k}" '.extensions["rust-lang.rust-analyzer"].settings[$k].default' "${inv}")" == "true" ]]
    [[ "$(jq -r --arg k "${k}" 'has($k)' "${ws}/.vscode/settings.json")" == "false" ]]
  done

  # Non-default and pinnedByIntent workspace keys emitted cleanly.
  [[ "$(jq -r '."rust-analyzer.hover.actions.references.enable"' "${ws}/.vscode/settings.json")" == "true" ]]
  [[ "$(jq -r '."rust-analyzer.inlayHints.closureCaptureHints.enable"' "${ws}/.vscode/settings.json")" == "true" ]]
  [[ "$(jq -r '."rust-analyzer.diagnostics.experimental.enable"' "${ws}/.vscode/settings.json")" == "false" ]]
  [[ "$(jq -r '."coverage-gutters.manualCoverageFilePaths"[0]' "${ws}/.vscode/settings.json")" == "target/lcov.info" ]]
  [[ "$(jq -r '."editor.hover.enabled"' "${ws}/.vscode/settings.json")" == "on" ]]
  [[ "$(jq -r '."editor.hover.delay"' "${ws}/.vscode/settings.json")" -eq 200 ]]
  [[ "$(jq -r '."[rust]"."editor.hover.delay"' "${ws}/.vscode/settings.json")" -eq 300 ]]
  [[ "$(jq -r '."editor.parameterHints.enabled"' "${ws}/.vscode/settings.json")" == "true" ]]
  [[ "$(jq -r '."files.watcherExclude"."**/target/**"' "${ws}/.vscode/settings.json")" == "true" ]]
}

@test "rust-docs: default workspace tasks.json uses portable plain cargo doc and coverage commands" {
  require_bin jq
  ws="$(make_workspace rust Cargo.toml)"
  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ -f "${ws}/.vscode/tasks.json" ]]

  doc_cmd="$(jq -r '.tasks[] | select(.label == "rust: doc") | .command' "${ws}/.vscode/tasks.json")"
  [[ "${doc_cmd}" == "cargo doc --workspace --all-features --no-deps" ]]
  strict_cmd="$(jq -r '.tasks[] | select(.label == "rust: doc strict") | .command' "${ws}/.vscode/tasks.json")"
  [[ "${strict_cmd}" == 'env RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps' ]]
  cov_cmd="$(jq -r '.tasks[] | select(.label == "rust: coverage") | .command' "${ws}/.vscode/tasks.json")"
  [[ "${cov_cmd}" == "cargo llvm-cov --workspace --all-features --lcov --output-path target/lcov.info" ]]
}

@test "rust-docs: --rtk-in-workspace rewrites cargo doc and coverage tasks to rtk-prefixed commands" {
  require_bin jq
  ws="$(make_workspace rust-rtk Cargo.toml)"
  run vspcli apply --target=workspace --rtk-in-workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ -f "${ws}/.vscode/tasks.json" ]]

  doc_cmd="$(jq -r '.tasks[] | select(.label == "rust: doc") | .command' "${ws}/.vscode/tasks.json")"
  [[ "${doc_cmd}" == "rtk cargo doc --workspace --all-features --no-deps" ]]
  strict_cmd="$(jq -r '.tasks[] | select(.label == "rust: doc strict") | .command' "${ws}/.vscode/tasks.json")"
  [[ "${strict_cmd}" == 'rtk env RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps' ]]
  cov_cmd="$(jq -r '.tasks[] | select(.label == "rust: coverage") | .command' "${ws}/.vscode/tasks.json")"
  [[ "${cov_cmd}" == "rtk cargo llvm-cov --workspace --all-features --lcov --output-path target/lcov.info" ]]
}

@test "rust-docs: non-rust workspace omits rust-analyzer keys and tasks.json" {
  require_bin jq
  ws="$(make_workspace astro package.json astro.config.mjs)"
  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  count="$(jq '[keys[] | select(startswith("rust-analyzer"))] | length' "${ws}/.vscode/settings.json")"
  [[ "${count}" -eq 0 ]]
  [[ ! -f "${ws}/.vscode/tasks.json" ]]
}
