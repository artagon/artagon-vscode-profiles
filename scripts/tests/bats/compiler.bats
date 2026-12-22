#!/usr/bin/env bats

bats_require_minimum_version 1.5.0
load test_helper

@test "compiler: Astro ESLint+Prettier -> Biome switch removes stale Prettier/ESLint workspace settings keys" {
  ws="$(make_workspace astro-switch package.json astro.config.mjs)"

  # First apply: Astro defaults to ts-eslint-prettier.
  run vspcli apply --target=workspace --check-compat=off "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ "$(jq -r '."[typescript]"."editor.defaultFormatter"' "${ws}/.vscode/settings.json")" == "esbenp.prettier-vscode" ]]
  [[ "$(jq -r '."[typescript]"."editor.codeActionsOnSave"."source.fixAll.eslint"' "${ws}/.vscode/settings.json")" == "explicit" ]]
  [[ "$(jq 'has("eslint.validate")' "${ws}/.vscode/settings.json")" == "true" ]]
  jq -e '.recommendations | index("esbenp.prettier-vscode") != null' "${ws}/.vscode/extensions.json"

  # Second apply: switch to Biome (--with biome --without ts-eslint-prettier).
  run vspcli apply --target=workspace --check-compat=off --with biome --without ts-eslint-prettier "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ "$(jq -r '."[typescript]"."editor.defaultFormatter"' "${ws}/.vscode/settings.json")" == "biomejs.biome" ]]
  [[ "$(jq 'has("eslint.validate")' "${ws}/.vscode/settings.json")" == "false" ]]
  [[ "$(jq '."[typescript]"."editor.codeActionsOnSave" | has("source.fixAll.eslint")' "${ws}/.vscode/settings.json")" == "false" ]]
  [[ "$(jq -r '."[typescript]"."editor.codeActionsOnSave"."source.fixAll.biome"' "${ws}/.vscode/settings.json")" == "explicit" ]]
  jq -e '.recommendations | index("biomejs.biome") != null' "${ws}/.vscode/extensions.json"
  jq -e '.recommendations | index("esbenp.prettier-vscode") == null' "${ws}/.vscode/extensions.json"
}

@test "compiler: general-minimal sets chat.disableAIFeatures=true; returning to AI-enabled profile clears it" {
  install_code_mock "${TEST_TMP}/bin"

  # Step 1: apply general-minimal to a named VS Code profile.
  run vsp_run sync -p dev-test --preset general-minimal --allow-unlocked
  [[ "${status}" -eq 0 ]]
  prof_settings="$(find "${VSCODE_USER_DIR}/profiles" -name settings.json | head -n 1)"
  [[ -f "${prof_settings}" ]]
  [[ "$(jq -r '."chat.disableAIFeatures"' "${prof_settings}")" == "true" ]]

  # Step 2: switch same profile to AI-enabled 'rust' -> chat.disableAIFeatures MUST be removed!
  run vsp_run sync -p dev-test --preset rust --allow-unlocked
  [[ "${status}" -eq 0 ]]
  [[ "$(jq 'has("chat.disableAIFeatures")' "${prof_settings}")" == "false" ]]
  [[ "$(jq -r '."chat.agent.enabled"' "${prof_settings}")" == "true" ]]
}

@test "compiler: Python workspace uses portable venv defaults (no uv machine-scope key); profile gets alwaysUseUv=true" {
  ws="$(make_workspace py-ws pyproject.toml)"
  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  [[ "$(jq -r '."python.languageServer"' "${ws}/.vscode/settings.json")" == "None" ]]
  [[ "$(jq -r '."[python]"."editor.tabSize"' "${ws}/.vscode/settings.json")" -eq 4 ]]
  [[ "$(jq -r '."python-envs.defaultEnvManager"' "${ws}/.vscode/settings.json")" == "ms-python.python:venv" ]]
  # Machine-scoped python-envs.alwaysUseUv must NOT appear in workspace settings.
  [[ "$(jq 'has("python-envs.alwaysUseUv")' "${ws}/.vscode/settings.json")" == "false" ]]

  # Compiled python profile DOES contain machine-scoped python-envs.alwaysUseUv=true.
  out_dir="${TEST_TMP}/py-export"
  run vsp_run export python --out "${out_dir}"
  [[ "${status}" -eq 0 ]]
  [[ "$(jq -r '.settings."python-envs.alwaysUseUv"' "${out_dir}/python.code-profile")" == "true" ]]
}

@test "compiler: jq 1.7.1 scalar_leaves detects object-vs-leaf prefix collision across jointly selectable packs" {
  fixture="${TEST_TMP}/collision-repo"
  mkdir -p "${fixture}/catalog" "${fixture}/packs"
  cp "${REPO_ROOT}/catalog/extensions.jsonc" "${REPO_ROOT}/catalog/policy.jsonc" "${fixture}/catalog/"
  cp "${REPO_ROOT}/presets.jsonc" "${REPO_ROOT}/vsp.lock.json" "${fixture}/"
  cp "${REPO_ROOT}/packs/core-editor.jsonc" "${REPO_ROOT}/packs/crisp.jsonc" "${REPO_ROOT}/packs/retina.jsonc" "${fixture}/packs/"

  cat > "${fixture}/packs/pack-a.jsonc" <<'EOF'
{
  "version": 2,
  "id": "pack-a",
  "kind": "capability",
  "settings": { "workspace": { "custom.ns": { "sub": 1 } }, "profile": null }
}
EOF
  cat > "${fixture}/packs/pack-b.jsonc" <<'EOF'
{
  "version": 2,
  "id": "pack-b",
  "kind": "capability",
  "settings": { "workspace": { "custom.ns": "scalar-leaf" }, "profile": null }
}
EOF

  run env VSPCLI_ROOT="${fixture}" "${BASH}" "${SCRIPTS_DIR}/validate-json.sh"
  [[ "${status}" -eq 1 ]]
  [[ "${output}" == *"object-vs-leaf collision"* ]]
  [[ "${output}" == *"custom.ns"* ]]
}

@test "compiler: Java Maven + Spring layers cleanly without conflict and preserves machine-scoped gradle args in profile only" {
  ws="$(make_workspace mvn-spring pom.xml)"
  mkdir -p "${ws}/src/main/java"
  printf '@SpringBootApplication\nclass App {}\n' > "${ws}/src/main/java/AppApplication.java"

  run vspcli apply --target=workspace "${ws}"
  [[ "${status}" -eq 0 ]]
  jq -e '.recommendations | index("vscjava.vscode-maven") != null' "${ws}/.vscode/extensions.json"
  jq -e '.recommendations | index("vmware.vscode-spring-boot") != null' "${ws}/.vscode/extensions.json"
  [[ "$(jq -r '."java.jdt.ls.lombokSupport.enabled"' "${ws}/.vscode/settings.json")" == "true" ]]
  [[ "$(jq 'has("java.import.gradle.arguments")' "${ws}/.vscode/settings.json")" == "false" ]]
  [[ "$(jq 'has("java.import.gradle.jvmArguments")' "${ws}/.vscode/settings.json")" == "false" ]]
  [[ "$(jq -r '."files.associations"."application*.yml"' "${ws}/.vscode/settings.json")" == "spring-boot-properties-yaml" ]]

  out_dir="${TEST_TMP}/jg-export"
  run vsp_run export java-gradle --out "${out_dir}"
  [[ "${status}" -eq 0 ]]
  [[ "$(jq -r '.settings."java.import.gradle.arguments"' "${out_dir}/java-gradle.code-profile")" == *"--parallel"* ]]
  [[ "$(jq -r '.settings."java.import.gradle.jvmArguments"' "${out_dir}/java-gradle.code-profile")" == *"-Xmx2G"* ]]
}

@test "compiler: Project Explorer nesting, Antigravity default AI, Markdown hard breaks, and GitHub Actions YAML handoff compile cleanly" {
  out_dir="${TEST_TMP}/exported-bundles"
  run vsp_run export --out "${out_dir}"
  [[ "${status}" -eq 0 ]]

  # Compiled AI profile includes Project Explorer file nesting, completion ergonomics, and Antigravity default settings.
  [[ "$(jq -r '.settings."explorer.fileNesting.enabled"' "${out_dir}/ai.code-profile")" == "true" ]]
  [[ "$(jq -r '.settings."explorer.fileNesting.patterns"."Cargo.toml"' "${out_dir}/ai.code-profile")" == *"Cargo.lock"* ]]
  [[ "$(jq -r '.settings."editor.suggestSelection"' "${out_dir}/ai.code-profile")" == "recentlyUsedByPrefix" ]]
  [[ "$(jq -r '.settings."antigravity.autoAcceptOnChat"' "${out_dir}/ai.code-profile")" == "false" ]]
  [[ "$(jq -r '.settings."github.copilot.enable"."markdown"' "${out_dir}/ai.code-profile")" == "false" ]]
  [[ "$(jq -r '.settings."[markdown]"."files.trimTrailingWhitespace"' "${out_dir}/ai.code-profile")" == "false" ]]

  # Rust profile uses isolated RA targetDir and stable formatOnSaveMode.
  [[ "$(jq -r '.settings."rust-analyzer.cargo.targetDir"' "${out_dir}/rust.code-profile")" == "true" ]]
  [[ "$(jq -r '.settings."[rust]"."editor.formatOnSaveMode"' "${out_dir}/rust.code-profile")" == "file" ]]

  # GitHub workflows pack lets github-actions-workflow own workflows without files.associations override.
  [[ "$(LC_ALL=C awk -f "${LIB_DIR}/jsonc-strip.awk" "${REPO_ROOT}/packs/github-workflows.jsonc" | jq '(.settings.workspace // {}) | has("files.associations")')" == "false" ]]
  [[ "$(jq -r '.settings."[github-actions-workflow]"."editor.defaultFormatter"' "${out_dir}/github-workflows.code-profile")" == "redhat.vscode-yaml" ]]

  # Tier 1 IntelliJ-style DX settings + dx-pro in ai-plus + opt-in intellij-keybindings resolve cleanly.
  [[ "$(jq -r '.settings."editor.suggest.insertMode"' "${out_dir}/ai.code-profile")" == "replace" ]]
  [[ "$(jq -r '.settings."editor.suggest.matchOnWordStartOnly"' "${out_dir}/ai.code-profile")" == "false" ]]
  [[ "$(jq -r '.settings."editor.occurrencesHighlight"' "${out_dir}/ai.code-profile")" == "multiFile" ]]
  [[ "$(jq -r '.settings."debug.inlineValues"' "${out_dir}/ai.code-profile")" == "on" ]]
  [[ "$(jq -r '.settings."workbench.editor.limit.value"' "${out_dir}/ai.code-profile")" -eq 10 ]]
  [[ "$(jq -r '.settings."bookmarks.navigateThroughAllFiles"' "${out_dir}/ai-plus.code-profile")" == "true" ]]
  jq -e '.extensions.enabled | index("buenon.scratchpads") != null' "${out_dir}/ai-plus.code-profile" >/dev/null
  jq -e '.extensions.enabled | index("chadalen.vscode-jetbrains-icon-theme") != null' "${out_dir}/ai-plus.code-profile" >/dev/null
  # intellij-keybindings stays opt-in (absent from default ai-plus unless --with intellij-keybindings).
  ! jq -e '.extensions.enabled | index("k--kato.intellij-idea-keybindings") != null' "${out_dir}/ai-plus.code-profile" >/dev/null

  # Every one of the 15 compiled bundles includes shell LSP/linter/formatter + JSON/YAML/TOML/XML/CSV tooling.
  bundle_count=0
  for bundle in "${out_dir}"/*.code-profile; do
    [[ -f "${bundle}" ]] || continue
    bundle_count=$((bundle_count + 1))
    [[ "$(jq -r '.settings."bashIde.includeAllWorkspaceSymbols"' "${bundle}")" == "true" ]]
    [[ "$(jq -r '.settings."shellcheck.enable"' "${bundle}")" == "true" ]]
    [[ "$(jq -r '.settings."json.validate.enable"' "${bundle}")" == "true" ]]
    [[ "$(jq -r '.settings."yaml.validate"' "${bundle}")" == "true" ]]
    [[ "$(jq -r '.settings."yaml.schemaStore.enable"' "${bundle}")" == "true" ]]
    [[ "$(jq -r '.settings."[toml]"."editor.defaultFormatter"' "${bundle}")" == "tombi-toml.tombi" ]]
    [[ "$(jq '.settings | has("evenBetterToml.schema.enabled")' "${bundle}")" == "false" ]]
    [[ "$(jq -r '.settings."xml.server.preferBinary"' "${bundle}")" == "true" ]]
    [[ "$(jq -r '.settings."redhat.telemetry.enabled"' "${bundle}")" == "false" ]]
    [[ "$(jq '.settings | has("[json]") and has("[jsonc]") and has("[yaml]") and has("[toml]") and has("[xml]")' "${bundle}")" == "true" ]]
    for req_ext in \
      "tombi-toml.tombi" \
      "mads-hartmann.bash-ide-vscode" \
      "timonwong.shellcheck" \
      "mkhl.shfmt" \
      "redhat.vscode-yaml" \
      "redhat.vscode-xml" \
      "mechatroner.rainbow-csv"; do
      jq -e --arg id "${req_ext}" '.extensions.enabled | index($id) != null' "${bundle}" >/dev/null
    done
  done
  [[ "${bundle_count}" -eq 15 ]]
}
