#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

@test "workspace: Rust-only emits exact parsed workspace recommendations, jscearcy unwanted, and zero AI/UX leakage" {
  require_bin jq
  ws="$(make_workspace rust Cargo.toml)"
  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ -f "${ws}/.vscode/extensions.json" ]]
  [[ -f "${ws}/.vscode/settings.json" ]]

  # Exact workspace recommendations: core-editor (4) + markdown (4) + shell (6) + rust (4) = 18
  expected_recs='["bierner.markdown-mermaid","bierner.markdown-preview-github-styles","bmalehorn.vscode-fish","davidanson.vscode-markdownlint","dotenv.dotenv-vscode","editorconfig.editorconfig","fill-labs.dependi","jeff-hykin.better-shellscript-syntax","kherring.bats-test-runner","mads-hartmann.bash-ide-vscode","mkhl.shfmt","redhat.vscode-yaml","rust-lang.rust-analyzer","ryanluker.vscode-coverage-gutters","timonwong.shellcheck","tombi-toml.tombi","vadimcn.vscode-lldb","yzhang.markdown-all-in-one"]'
  [[ "$(jq -S -c '.recommendations | sort' "${ws}/.vscode/extensions.json")" == "${expected_recs}" ]]

  # jscearcy.rust-doc-viewer is in unwantedRecommendations; github.copilot (profile-only ai-agents) is NOT leaked!
  expected_unwanted='["barbosshack.crates-io","dustypomerleau.rust-syntax","foxundermoon.shell-format","jetmartin.bats","jscearcy.rust-doc-viewer","mikestead.dotenv","panicbit.cargo","serayuzgur.crates","shd101wyy.markdown-preview-enhanced","swellaby.vscode-rust-test-adapter","tamasfe.even-better-toml"]'
  [[ "$(jq -S -c '.unwantedRecommendations | sort' "${ws}/.vscode/extensions.json")" == "${expected_unwanted}" ]]

  # Zero AI extensions and zero personal UX keys in workspace files.
  ! grep -qiE 'claude-code|openai\.chatgpt|copilot|antigravity|gemini|tokyo-night|catppuccin|fluent-icons|material-product-icons' "${ws}/.vscode/extensions.json"
  [[ "$(jq 'has("workbench.colorTheme") or has("workbench.iconTheme") or has("workbench.productIconTheme") or has("editor.fontFamily")' "${ws}/.vscode/settings.json")" == "false" ]]
}

@test "workspace: Rust + .github/workflows stacks github-workflows additively" {
  require_bin jq
  ws="$(make_workspace rust-gha Cargo.toml)"
  mkdir -p "${ws}/.github/workflows"
  : > "${ws}/.github/workflows/ci.yml"

  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  jq -e '.recommendations | index("rust-lang.rust-analyzer") != null' "${ws}/.vscode/extensions.json"
  jq -e '.recommendations | index("github.vscode-github-actions") != null' "${ws}/.vscode/extensions.json"
}

@test "workspace: workflow-only repo emits github.vscode-github-actions without language toolchains" {
  require_bin jq
  ws="$(make_workspace gha-only)"
  mkdir -p "${ws}/.github/workflows"
  : > "${ws}/.github/workflows/release.yaml"

  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  jq -e '.recommendations | index("github.vscode-github-actions") != null' "${ws}/.vscode/extensions.json"
  jq -e '.recommendations | index("rust-lang.rust-analyzer") == null' "${ws}/.vscode/extensions.json"
}

@test "workspace: XDG_STATE_HOME provenance removes deselected managed IDs while preserving user-owned IDs" {
  require_bin jq
  ws="$(make_workspace rust-prov Cargo.toml)"
  mkdir -p "${ws}/.vscode"
  # User already owns timonwong.shellcheck and existing.foo BEFORE first vspcli run!
  cat > "${ws}/.vscode/extensions.json" <<'EOF'
{
  "recommendations": ["existing.foo", "timonwong.shellcheck"],
  "unwantedRecommendations": ["unwanted.bar"]
}
EOF

  # First apply includes shell (which also lists timonwong.shellcheck + mkhl.shfmt).
  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  jq -e '.recommendations | index("mkhl.shfmt") != null' "${ws}/.vscode/extensions.json"
  jq -e '.recommendations | index("timonwong.shellcheck") != null' "${ws}/.vscode/extensions.json"
  jq -e '.recommendations | index("existing.foo") != null' "${ws}/.vscode/extensions.json"
  jq -e '.unwantedRecommendations | index("unwanted.bar") != null' "${ws}/.vscode/extensions.json"

  # Second apply excludes shell: vspcli-added mkhl.shfmt MUST be pruned, while user-owned timonwong.shellcheck + existing.foo MUST remain!
  run vspcli apply --target=workspace --without shell "${ws}"
  [[ "${status}" -eq 0 ]]
  jq -e '.recommendations | index("mkhl.shfmt") == null' "${ws}/.vscode/extensions.json"
  jq -e '.recommendations | index("timonwong.shellcheck") != null' "${ws}/.vscode/extensions.json"
  jq -e '.recommendations | index("existing.foo") != null' "${ws}/.vscode/extensions.json"
}

@test "workspace: idempotent rerun produces identical recommendations and settings" {
  require_bin jq
  ws="$(make_workspace rust Cargo.toml)"
  vspcli apply --target=workspace "${ws}" >/dev/null
  snap1="$(jq -S . "${ws}/.vscode/extensions.json")"
  vspcli apply --target=workspace "${ws}" >/dev/null
  snap2="$(jq -S . "${ws}/.vscode/extensions.json")"
  [[ "${snap1}" == "${snap2}" ]]
}

@test "workspace: dry-run emits would-be writes without creating .vscode/" {
  ws="$(make_workspace rust Cargo.toml)"
  run vspcli apply --target=workspace --dry-run "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ ! -d "${ws}/.vscode" ]]
}

@test "workspace: vsp sync --dry-run is strictly offline and side-effect free for workspace and profile targets" {
  ws="$(make_workspace rust-dry-compat Cargo.toml)"
  net_log="${TEST_TMP}/net-calls.log"
  no_net_bin="${TEST_TMP}/no-net-bin"
  mkdir -p "${no_net_bin}"
  cat > "${no_net_bin}/curl" <<EOF
#!/usr/bin/env bash
printf 'curl:%s\n' "\$*" >> '${net_log}'
exit 99
EOF
  chmod 0755 "${no_net_bin}/curl"

  # Workspace --dry-run makes zero network calls and creates no .vscode/.
  PATH="${no_net_bin}:${PATH}" run vsp_run --dry-run sync "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ ! -s "${net_log}" ]]
  [[ ! -d "${ws}/.vscode" ]]

  # Profile --dry-run also makes zero network calls and writes nothing.
  PATH="${no_net_bin}:${PATH}" run vsp_run --dry-run sync -p rust --allow-unlocked
  [[ "${status}" -eq 0 ]]
  [[ ! -s "${net_log}" ]]
}

@test "workspace: workspace sync never leaks literal HOME paths and rejects retired --rtk-in-workspace" {
  require_bin jq
  ws="$(make_workspace rust-rtk-home Cargo.toml)"

  # Retired --rtk-in-workspace compatibility flag fails closed with exit 4.
  run vspcli apply --target=workspace --rtk-in-workspace "${ws}"
  [[ "${status}" -eq 4 ]]
  [[ ! -d "${ws}/.vscode" ]]

  # Standard workspace sync keeps .vscode/settings.json and tasks.json portable with zero literal $HOME leaks.
  XDG_CONFIG_HOME="${HOME}/.config" ZDOTDIR="${HOME}/.zsh-custom" \
    run vsp_run sync "${ws}"
  [[ "${status}" -eq 0 ]]
  ! grep -Fq "${HOME}" "${ws}/.vscode/settings.json"
  [[ "$(jq -r '.tasks[] | select(.label == "rust: doc") | .command' "${ws}/.vscode/tasks.json")" == "cargo doc --workspace --all-features --no-deps" ]]
}
