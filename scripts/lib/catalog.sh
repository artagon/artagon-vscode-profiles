# shellcheck shell=bash
# catalog.sh — Dynamic queries over catalog/{extensions,publishers,defaults,setting-scopes}.json
# plus shared parsed-config autonomy deny-list checker.
# Sourced library: pure Bash 3.2 + jq, NEVER mutates caller shell options.

catalog_dir() {
  local root="${1:-$(vsp_repo_root)}"
  printf '%s/catalog\n' "${root}"
}

catalog_extensions_file() {
  printf '%s/extensions.json\n' "$(catalog_dir "${1:-}")"
}

catalog_publishers_file() {
  printf '%s/publishers.json\n' "$(catalog_dir "${1:-}")"
}

catalog_defaults_file() {
  printf '%s/defaults.json\n' "$(catalog_dir "${1:-}")"
}

catalog_setting_scopes_file() {
  printf '%s/setting-scopes.json\n' "$(catalog_dir "${1:-}")"
}

# Print status of extension ID (active|superseded|removed|compromised|retired), or empty if unknown.
catalog_extension_status() {
  local id="$1"
  local root="${2:-$(vsp_repo_root)}"
  local ext_file
  ext_file="$(catalog_extensions_file "${root}")"
  [[ -f "${ext_file}" ]] || return 1
  jq -r --arg id "${id}" '
    ($id | ascii_downcase) as $k
    | .extensions[$k].status // empty
  ' "${ext_file}"
}

# Print replacedBy target for a superseded extension ID (or empty).
catalog_extension_replaced_by() {
  local id="$1"
  local root="${2:-$(vsp_repo_root)}"
  local ext_file
  ext_file="$(catalog_extensions_file "${root}")"
  [[ -f "${ext_file}" ]] || return 1
  jq -r --arg id "${id}" '
    ($id | ascii_downcase) as $k
    | .extensions[$k].replacedBy // empty
  ' "${ext_file}"
}

# Print extension group from catalog/extensions.json, defaulting to "General".
catalog_extension_group() {
  local id="$1"
  local root="${2:-$(vsp_repo_root)}"
  local ext_file
  ext_file="$(catalog_extensions_file "${root}")"
  if [[ ! -f "${ext_file}" ]]; then
    printf 'General\n'
    return 0
  fi
  jq -r --arg id "${id}" '
    ($id | ascii_downcase) as $k
    | .extensions[$k].group // "General"
  ' "${ext_file}"
}

# Return 0 if ID is either a top-level key in catalog/extensions.json OR a declared packMember.
catalog_is_known_for_uninstall() {
  local id="$1"
  local root="${2:-$(vsp_repo_root)}"
  local ext_file
  ext_file="$(catalog_extensions_file "${root}")"
  [[ -f "${ext_file}" ]] || return 1
  jq -e --arg id "${id}" '
    ($id | ascii_downcase) as $k
    | (.extensions | has($k))
      or ([.extensions[].packMembers[]? | ascii_downcase] | index($k) != null)
  ' "${ext_file}" >/dev/null 2>&1
}

# Print newline-separated packMembers[] for an extension ID.
catalog_pack_members() {
  local id="$1"
  local root="${2:-$(vsp_repo_root)}"
  local ext_file
  ext_file="$(catalog_extensions_file "${root}")"
  [[ -f "${ext_file}" ]] || return 0
  jq -r --arg id "${id}" '
    ($id | ascii_downcase) as $k
    | .extensions[$k].packMembers[]?
  ' "${ext_file}"
}

# Print newline-separated extension IDs with a given status.
catalog_ids_by_status() {
  local status="$1"
  local root="${2:-$(vsp_repo_root)}"
  local ext_file
  ext_file="$(catalog_extensions_file "${root}")"
  [[ -f "${ext_file}" ]] || return 1
  jq -r --arg s "${status}" '
    .extensions | to_entries[] | select(.value.status == $s) | .key
  ' "${ext_file}" | LC_ALL=C sort
}

# Print newline-separated themeLabels[] for an extension ID (case-insensitive ID match).
catalog_theme_labels() {
  local id="$1"
  local root="${2:-$(vsp_repo_root)}"
  local ext_file
  ext_file="$(catalog_extensions_file "${root}")"
  [[ -f "${ext_file}" ]] || return 0
  jq -r --arg id "${id}" '
    ($id | ascii_downcase) as $k
    | .extensions[$k].themeLabels[]?
  ' "${ext_file}"
}

# Print default capability IDs (one per line) from catalog/defaults.json.
catalog_default_capabilities() {
  local root="${1:-$(vsp_repo_root)}"
  local def_file
  def_file="$(catalog_defaults_file "${root}")"
  [[ -f "${def_file}" ]] || return 1
  jq -r '.capabilities[]?' "${def_file}"
}

# Print default UX preset name from catalog/defaults.json.
catalog_default_ux() {
  local root="${1:-$(vsp_repo_root)}"
  local def_file
  def_file="$(catalog_defaults_file "${root}")"
  [[ -f "${def_file}" ]] || { printf 'crisp\n'; return 0; }
  jq -r '.ux // "crisp"' "${def_file}"
}

# Shared parsed-config autonomy/exec deny-list check over a JSON object on stdin.
# Prints matching violation descriptions (one per line) and returns 1 if ANY violation exists.
# Used by BOTH scripts/validate-json.sh and scripts/import-profile.sh.
check_autonomy_denylist_json() {
  local label="${1:-stdin}"
  local hits
  hits="$(jq -r '
    def norm_bool:
      if type == "boolean" then .
      elif type == "string" then
        (ascii_downcase) as $s
        | if $s == "true" then true
          elif $s == "false" then false
          else . end
      else . end;
    def is_non_empty:
      if type == "array" then (length > 0)
      elif type == "object" then (length > 0)
      elif type == "string" then ((gsub("^[[:space:]]+|[[:space:]]+$"; "")) | length > 0)
      else false end;
    def is_positive_num:
      if type == "number" then (. > 0)
      elif type == "string" then
        (gsub("^[[:space:]]+|[[:space:]]+$"; "")) as $t
        | if ($t | test("^[+]?([0-9]+(\\.[0-9]+)?|\\.[0-9]+)$")) then
            (($t | tonumber) > 0)
          else false end
      else false end;
    def matches_key($k; $path; $target):
      ($target | ascii_downcase) as $t
      | ($k | ascii_downcase) as $kl
      | ($path | ascii_downcase) as $pl
      | ($kl == $t) or ($pl == $t) or ($pl | endswith("." + $t));
    def matches_prefix($k; $path; $prefix):
      ($prefix | ascii_downcase) as $p
      | ($k | ascii_downcase) as $kl
      | ($path | ascii_downcase) as $pl
      | any([$kl, $pl][]; . == $p or startswith($p + ".") or endswith("." + $p) or contains("." + $p + "."));
    def is_safe_edits_autoapprove($k; $v):
      ($k == "chat.tools.edits.autoApprove")
      and (($v | type) == "object")
      and (($v | to_entries | all((.value | type) == "boolean" and .value == false)));
    def exec_override_keys:
      [
        "claudeCode.claudeProcessWrapper",
        "claudeCode.environmentVariables",
        "antigravity.serverArgs",
        "antigravity.releaseBaseUrl",
        "antigravity.caCertificates",
        "chatgpt.cliExecutable"
      ];
    def exec_override_prefixes:
      [
        "terminal.integrated.profiles",
        "terminal.integrated.env",
        "terminal.integrated.automationProfile",
        "terminal.integrated.defaultProfile"
      ];
    def deny_true_keys:
      [
        "claudeCode.allowDangerouslySkipPermissions",
        "geminicodeassist.agentYoloMode",
        "chat.tools.terminal.ignoreDefaultAutoApproveRules",
        "chat.autopilot.advanced.enabled",
        "chat.agent.sandbox.allowUnsandboxedCommands",
        "chat.agentHost.browserUse.enabled",
        "chat.agentHost.devContainer.credentialForwarding.enabled",
        "chat.plugins.enabled",
        "chat.agentHost.mcpSkills.enabled",
        "workbench.browser.enableChatTools",
        "chat.automations.runInBackground"
      ];
    def deny_false_keys:
      [
        "extensions.verifySignature",
        "editor.unicodeHighlight.invisibleCharacters",
        "editor.unicodeHighlight.ambiguousCharacters",
        "editor.unicodeHighlight.nonBasicASCII"
      ];
    def deny_non_empty_keys:
      [
        "github.copilot.chat.additionalReadAccessPaths",
        "chat.plugins.marketplaces",
        "chat.plugins.paths"
      ];
    def deny_positive_number_keys:
      [
        "chat.editing.autoAcceptDelay"
      ];
    def inspect($p):
      if type == "object" then
        to_entries[] as $e
        | ($p + [$e.key]) as $np
        | ($np | join(".")) as $path
        | ($e.value | norm_bool) as $val
        | (
            if (is_safe_edits_autoapprove($e.key; $e.value) | not)
               and (($e.key | test("^chat\\.tools\\..*autoapprov"; "i")) or ($path | test("(^|\\.)chat\\.tools\\..*autoapprov"; "i"))) then
              "forbidden autonomy key: \($path)"
            elif ($val == true) and any(deny_true_keys[]; matches_key($e.key; $path; .)) then
              "forbidden autonomy setting: \($path)=true"
            elif ($val == false) and any(deny_false_keys[]; matches_key($e.key; $path; .)) then
              "forbidden autonomy setting: \($path)=false"
            elif matches_key($e.key; $path; "claudeCode.initialPermissionMode")
                 and (($e.value | type) == "string")
                 and ((($e.value | ascii_downcase) == "bypasspermissions") or (($e.value | ascii_downcase) == "acceptedits")) then
              "forbidden autonomy setting: \($path)=\($e.value)"
            elif matches_key($e.key; $path; "task.allowAutomaticTasks")
                 and (($e.value | type) == "string")
                 and (($e.value | ascii_downcase) == "on") then
              "forbidden autonomy setting: \($path)=on"
            elif matches_key($e.key; $path; "chat.tools.terminal.blockDetectedFileWrites")
                 and (($e.value | type) == "string")
                 and (($e.value | ascii_downcase) == "never") then
              "forbidden autonomy setting: \($path)=never"
            elif matches_key($e.key; $path; "chat.mcp.autostart")
                 and (((($e.value | type) != "string") or (($e.value | ascii_downcase) != "never"))) then
              "forbidden autonomy setting: \($path)=\($e.value | tojson)"
            elif ($e.value | is_non_empty) and any(deny_non_empty_keys[]; matches_key($e.key; $path; .)) then
              "forbidden non-empty autonomy setting: \($path)"
            elif ($e.value | is_positive_num) and any(deny_positive_number_keys[]; matches_key($e.key; $path; .)) then
              "forbidden positive autonomy delay/count: \($path)=\($e.value)"
            elif matches_key($e.key; $path; "chat.defaultConfiguration.approvals")
                 and (($e.value | type) == "string")
                 and (($e.value | ascii_downcase) == "allowall") then
              "forbidden autonomy object field: \($path)=allowAll"
            elif matches_key($e.key; $path; "chat.defaultConfiguration.mode")
                 and (($e.value | type) == "string")
                 and (($e.value | ascii_downcase) == "autopilot") then
              "forbidden autonomy object field: \($path)=autopilot"
            elif any(exec_override_prefixes[]; matches_prefix($e.key; $path; .))
                 or any(exec_override_keys[]; matches_key($e.key; $path; .)) then
              "forbidden exec-override key: \($path)"
            else empty end
          ),
          (if is_safe_edits_autoapprove($e.key; $e.value) then empty else ($e.value | inspect($np)) end)
      elif type == "array" then
        .[] | inspect($p)
      elif type == "string" then
        if test("bypassPermissions|--dangerously-skip-permissions"; "i") then
          "forbidden bypassPermissions value at: \($p | join("."))"
        else empty end
      else empty end;
    inspect([])
  ')" || return 2

  if [[ -n "${hits}" ]]; then
    local line
    while IFS= read -r line; do
      [[ -n "${line}" ]] || continue
      printf 'Error: autonomy deny-list violation in %s: %s\n' "${label}" "${line}" >&2
    done <<< "${hits}"
    return 1
  fi
  return 0
}
