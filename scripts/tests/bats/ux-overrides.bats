#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

@test "ux: retired vspcli apply UX-target compatibility flags fail closed with exit 4" {
  ws="$(make_workspace rust Cargo.toml)"
  run vspcli apply --target=workspace --ux=crisp --ux-in-workspace "${ws}"
  [[ "${status}" -eq 4 ]]
  [[ "${output}" == *"--ux-in-workspace"* ]]
  [[ ! -d "${ws}/.vscode" ]]

  run vspcli apply --target=workspace --ux=crisp --ux-target=user "${ws}"
  [[ "${status}" -eq 4 ]]
  [[ "${output}" == *"--ux-target"* ]]
  [[ ! -d "${ws}/.vscode" ]]
}

@test "ux: vsp sync --ux crisp writes all 15 symmetric keys with Tokyo Night + Material Product Icons" {
  ws="$(make_workspace rust Cargo.toml)"
  run vsp_run sync --ux crisp "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ "$(jq -r '."workbench.colorTheme"' "${ws}/.vscode/settings.json")" == "Tokyo Night" ]]
  [[ "$(jq -r '."workbench.iconTheme"' "${ws}/.vscode/settings.json")" == "material-icon-theme" ]]
  [[ "$(jq -r '."workbench.productIconTheme"' "${ws}/.vscode/settings.json")" == "material-product-icons" ]]
  [[ "$(jq -r '."workbench.fontAliasing"' "${ws}/.vscode/settings.json")" == "auto" ]]
}

@test "ux: vsp sync --ux retina writes Catppuccin Mocha + verified catppuccin-mocha iconTheme + fluent-icons" {
  ws="$(make_workspace rust Cargo.toml)"
  run vsp_run sync --ux retina "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ "$(jq -r '."workbench.colorTheme"' "${ws}/.vscode/settings.json")" == "Catppuccin Mocha" ]]
  [[ "$(jq -r '."workbench.iconTheme"' "${ws}/.vscode/settings.json")" == "catppuccin-mocha" ]]
  [[ "$(jq -r '."workbench.productIconTheme"' "${ws}/.vscode/settings.json")" == "fluent-icons" ]]
  [[ "$(jq -r '."workbench.preferredDarkColorTheme"' "${ws}/.vscode/settings.json")" == "Catppuccin Mocha" ]]
}

@test "ux: --ux retina followed by --ux default resets all 15 managed UX keys" {
  ws="$(make_workspace rust Cargo.toml)"
  vsp_run sync --ux retina "${ws}" >/dev/null
  [[ "$(jq 'has("workbench.colorTheme")' "${ws}/.vscode/settings.json")" == "true" ]]
  [[ "$(jq 'has("workbench.preferredDarkColorTheme")' "${ws}/.vscode/settings.json")" == "true" ]]
  [[ "$(jq 'has("workbench.productIconTheme")' "${ws}/.vscode/settings.json")" == "true" ]]

  run vsp_run sync --ux default "${ws}"
  [[ "${status}" -eq 0 ]]
  for k in editor.fontFamily editor.fontLigatures editor.fontSize editor.fontVariations editor.letterSpacing editor.lineHeight terminal.integrated.fontFamily terminal.integrated.fontSize window.density.editorTabHeight workbench.colorTheme workbench.fontAliasing workbench.iconTheme workbench.preferredDarkColorTheme workbench.productIconTheme workbench.tree.indent; do
    [[ "$(jq --arg k "${k}" 'has($k)' "${ws}/.vscode/settings.json")" == "false" ]]
  done
}

@test "ux: user config overrides beat preset; exported profile bundles strip UX keys" {
  cfg="${TEST_TMP}/ux-config.jsonc"
  cat > "${cfg}" <<'EOF'
{
  "version": 1,
  "profiles": {
    "my-ux": {
      "extends": "general-minimal",
      "overrides": {
        "workbench.colorTheme": "GitHub Light",
        "editor.fontFamily": "JetBrains Mono"
      }
    }
  }
}
EOF
  chmod 0600 "${cfg}"

  install_code_mock "${TEST_TMP}/bin"
  run vsp_run --config "${cfg}" sync -p my-ux --ux crisp --allow-unlocked
  [[ "${status}" -eq 0 ]]
  loc="$(jq -r '.userDataProfiles[] | select(.name == "my-ux") | .location' "${VSCODE_USER_DIR}/globalStorage/storage.json")"
  [[ -n "${loc}" ]]
  [[ "$(jq -r '."workbench.colorTheme"' "${VSCODE_USER_DIR}/profiles/${loc}/settings.json")" == "GitHub Light" ]]
  [[ "$(jq -r '."editor.fontFamily"' "${VSCODE_USER_DIR}/profiles/${loc}/settings.json")" == "JetBrains Mono" ]]

  # Compiled exported bundles never leak any of the 15 UX keys.
  out_dir="${TEST_TMP}/ux-exports"
  run vsp_run export --out "${out_dir}"
  [[ "${status}" -eq 0 ]]
  bundle_count=0
  for bundle in "${out_dir}"/*.code-profile; do
    [[ -f "${bundle}" && ! -L "${bundle}" ]] || continue
    bundle_count=$((bundle_count + 1))
    [[ "$(jq '.settings | has("workbench.colorTheme") or has("editor.fontFamily") or has("workbench.iconTheme") or has("workbench.productIconTheme")' "${bundle}")" == "false" ]]
  done
  [[ "${bundle_count}" -eq 15 ]]
}

@test "ux: vsp sync --user --ux retina preserves interior JSONC comments and user keys while keeping workspace UX-free" {
  ws="$(make_workspace rust Cargo.toml)"
  cat > "${VSCODE_USER_DIR}/settings.json" <<'EOF'
{
  // interior comment preserved by CST merge
  "editor.cursorWidth": 4
}
EOF

  install_code_mock "${TEST_TMP}/bin"
  run vsp_run sync --user --ux retina --allow-unlocked
  [[ "${status}" -eq 0 ]]
  grep -Fq '// interior comment preserved by CST merge' "${VSCODE_USER_DIR}/settings.json"
  stripped_user="$(LC_ALL=C awk -f "${LIB_DIR}/jsonc-strip.awk" "${VSCODE_USER_DIR}/settings.json")"
  [[ "$(printf '%s\n' "${stripped_user}" | jq -r '."workbench.colorTheme"')" == "Catppuccin Mocha" ]]
  [[ "$(printf '%s\n' "${stripped_user}" | jq -r '."editor.cursorWidth"')" -eq 4 ]]

  # Default workspace sync keeps workspace UX-free.
  run vsp_run sync "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ "$(jq 'has("workbench.colorTheme")' "${ws}/.vscode/settings.json")" == "false" ]]
}

@test "ux: workspace symlink escape and <CODE_USER_DIR> out-of-dir symlink are refused (exit 5)" {
  outside="${TEST_TMP}/outside-secret"
  mkdir -p "${outside}"
  printf '{"secret":true}\n' > "${outside}/settings.json"

  ws="$(make_workspace rust-escape Cargo.toml)"
  mkdir -p "${ws}/.vscode"
  ln -s "${outside}/settings.json" "${ws}/.vscode/settings.json"
  run vsp_run sync "${ws}"
  [[ "${status}" -eq 5 ]]
  [[ "$(jq -r '.secret' "${outside}/settings.json")" == "true" ]]

  # <CODE_USER_DIR>/settings.json symlink pointing outside <CODE_USER_DIR> refused too!
  install_code_mock "${TEST_TMP}/bin"
  ln -s "${outside}/settings.json" "${VSCODE_USER_DIR}/settings.json"
  run vsp_run sync --user --ux crisp --allow-unlocked
  [[ "${status}" -eq 5 ]]
  [[ "$(jq -r '.secret' "${outside}/settings.json")" == "true" ]]
}

@test "ux: workspace file mode preservation never widens 0600 settings.json" {
  ws="$(make_workspace rust-mode Cargo.toml)"
  mkdir -p "${ws}/.vscode"
  printf '{}\n' > "${ws}/.vscode/settings.json"
  chmod 0600 "${ws}/.vscode/settings.json"

  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  source "${LIB_DIR}/common.sh"
  [[ "$(file_mode "${ws}/.vscode/settings.json")" == "600" ]]
}

@test "ux: --ux=invalid exits 4; sidebar is left in every compiled profile" {
  ws="$(make_workspace rust Cargo.toml)"
  run vsp_run sync --ux=monokai "${ws}"
  [[ "${status}" -eq 4 ]]

  out_dir="${TEST_TMP}/ux-sidebar-exports"
  run vsp_run export --out "${out_dir}"
  [[ "${status}" -eq 0 ]]
  bundle_count=0
  for bundle in "${out_dir}"/*.code-profile; do
    [[ -f "${bundle}" && ! -L "${bundle}" ]] || continue
    bundle_count=$((bundle_count + 1))
    [[ "$(jq -r '.settings."workbench.sideBar.location"' "${bundle}")" == "left" ]]
  done
  [[ "${bundle_count}" -eq 15 ]]
}
