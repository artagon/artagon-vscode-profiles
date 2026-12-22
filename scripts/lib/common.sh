# shellcheck shell=bash
# common.sh — Pure Bash 3.2 + POSIX foundation helpers for artagon-vscode-profiles.
# Sourced library: NEVER mutates caller shell options (set/shopt/IFS/trap).

# Resolve repository root reliably even when sourced from any working directory.
vsp_repo_root() {
  if [[ -n "${VSPCLI_ROOT:-}" ]]; then
    printf '%s\n' "${VSPCLI_ROOT}"
    return 0
  fi
  local dir
  dir="$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
  printf '%s\n' "${dir}"
}

# Lowercase ASCII string (Bash 3.2 safe; avoids Bash 4 lowercase expansion).
to_lower() {
  printf '%s' "${1}" | LC_ALL=C tr '[:upper:]' '[:lower:]'
}

# Portable SHA-256 hex digest of a file (or stdin when arg is "-").
sha256_for_file() {
  local target="${1}"
  local raw="" digest=""

  if [[ "${target}" != "-" ]]; then
    if [[ ! -r "${target}" || -d "${target}" ]]; then
      printf 'error: sha256_for_file: cannot read file: %s\n' "${target}" >&2
      return 1
    fi
  fi

  if command -v sha256sum >/dev/null 2>&1; then
    if [[ "${target}" == "-" ]]; then
      raw="$(sha256sum)" || return 1
    else
      raw="$(sha256sum < "${target}")" || return 1
    fi
  elif command -v shasum >/dev/null 2>&1; then
    if [[ "${target}" == "-" ]]; then
      raw="$(shasum -a 256)" || return 1
    else
      raw="$(shasum -a 256 < "${target}")" || return 1
    fi
  else
    echo "error: sha256sum or shasum is required" >&2
    return 1
  fi

  raw="${raw#"${raw%%[![:space:]]*}"}"
  digest="${raw%%[[:space:]]*}"
  digest="$(printf '%s' "${digest}" | LC_ALL=C tr '[:upper:]' '[:lower:]')"
  if [[ ! "${digest}" =~ ^[0-9a-f]{64}$ ]]; then
    printf 'error: sha256_for_file: invalid digest output for %s\n' "${target}" >&2
    return 1
  fi
  printf '%s\n' "${digest}"
  return 0
}

# Portable 8-hex-character random ID (zero Python dependency, zero SIGPIPE head).
rand_hex_8() {
  local id=""
  if command -v openssl >/dev/null 2>&1; then
    id="$(openssl rand -hex 4 2>/dev/null || true)"
  fi
  if [[ ! "${id}" =~ ^[0-9a-f]{8}$ ]]; then
    id="$(dd if=/dev/urandom bs=1 count=4 2>/dev/null | od -An -tx1 | tr -d '[:space:]')"
  fi
  if [[ ! "${id}" =~ ^[0-9a-f]{8}$ ]]; then
    echo "error: unable to generate 8-hex random ID" >&2
    return 1
  fi
  printf '%s\n' "${id}"
}

# Portable octal file mode reader (BSD macOS stat -f %Lp vs GNU stat -c %a).
file_mode() {
  local target="${1}"
  [[ -e "${target}" ]] || return 1
  local mode=""
  if mode="$(stat -f '%Lp' "${target}" 2>/dev/null)" && [[ "${mode}" =~ ^[0-7]{3,4}$ ]]; then
    printf '%s\n' "${mode}"
    return 0
  fi
  if mode="$(stat -c '%a' "${target}" 2>/dev/null)" && [[ "${mode}" =~ ^[0-7]{3,4}$ ]]; then
    printf '%s\n' "${mode}"
    return 0
  fi
  return 1
}

# Lexically collapse "." and ".." segments on an absolute path (pure Bash 3.2).
_normalize_lexical_path() {
  local raw="${1}"
  local rest="${raw#/}"
  local stack=()
  local seg
  while [[ -n "${rest}" ]]; do
    if [[ "${rest}" == */* ]]; then
      seg="${rest%%/*}"
      rest="${rest#*/}"
    else
      seg="${rest}"
      rest=""
    fi
    case "${seg}" in
      ""|".") continue ;;
      "..")
        if [[ "${#stack[@]}" -gt 0 ]]; then
          unset "stack[$(( ${#stack[@]} - 1 ))]"
          if [[ "${#stack[@]}" -gt 0 ]]; then
            stack=("${stack[@]}")
          else
            stack=()
          fi
        fi
        ;;
      *)
        stack+=("${seg}")
        ;;
    esac
  done
  if [[ "${#stack[@]}" -eq 0 ]]; then
    printf '/\n'
  else
    local out=""
    for seg in "${stack[@]}"; do
      out="${out}/${seg}"
    done
    printf '%s\n' "${out}"
  fi
}

# Pure Bash 3.2 + POSIX canonical path resolution with bounded 40-hop symlink loop.
# Resolves both existing and dangling intermediate symlinks AND collapses lexical `..`
# across non-existent path tails so symlink + `x/../../escape` can NEVER bypass checks.
canonical_path() {
  local p="${1}"
  local hops="${2:-0}"
  if [[ -z "${p}" ]]; then
    return 1
  fi
  # Make relative paths absolute against physical PWD.
  case "${p}" in
    /*) ;;
    *)  p="$(pwd -P)/${p}" ;;
  esac

  while [[ "${p}" != "/" && "${p}" == */ ]]; do
    p="${p%/}"
  done

  local dir base link
  while [[ -L "${p}" ]]; do
    hops=$((hops + 1))
    if [[ "${hops}" -gt 40 ]]; then
      echo "error: symlink loop detected (exceeded 40 hops): ${1}" >&2
      return 1
    fi
    dir="$(dirname -- "${p}")"
    if [[ -d "${dir}" ]]; then
      dir="$(CDPATH='' cd -P -- "${dir}" 2>/dev/null && pwd -P)" || return 1
    else
      dir="$(canonical_path "${dir}" "${hops}")" || return 1
    fi
    link="$(readlink "${p}")" || return 1
    case "${link}" in
      /*) p="${link}" ;;
      *)  p="${dir}/${link}" ;;
    esac
    while [[ "${p}" != "/" && "${p}" == */ ]]; do
      p="${p%/}"
    done
  done

  if [[ -d "${p}" ]]; then
    CDPATH='' cd -P -- "${p}" 2>/dev/null && pwd -P
    return $?
  fi

  dir="$(dirname -- "${p}")"
  base="$(basename -- "${p}")"
  if [[ -d "${dir}" ]]; then
    dir="$(CDPATH='' cd -P -- "${dir}" 2>/dev/null && pwd -P)" || return 1
    if [[ "${dir}" == "/" ]]; then
      _normalize_lexical_path "/${base}"
    else
      _normalize_lexical_path "${dir}/${base}"
    fi
    return 0
  fi

  # Parent does not exist yet: walk up to deepest existing dir OR dangling symlink,
  # then join and lexically normalize every `.` and `..` component!
  local tail="${base}"
  local cur="${dir}"
  while [[ "${cur}" != "/" && "${cur}" != "." && ! -d "${cur}" ]]; do
    if [[ -L "${cur}" ]]; then
      local resolved_cur
      resolved_cur="$(canonical_path "${cur}" "$((hops + 1))")" || return 1
      canonical_path "$(_normalize_lexical_path "${resolved_cur}/${tail}")" "$((hops + 1))"
      return $?
    fi
    tail="$(basename -- "${cur}")/${tail}"
    cur="$(dirname -- "${cur}")"
  done
  if [[ -d "${cur}" ]]; then
    cur="$(CDPATH='' cd -P -- "${cur}" 2>/dev/null && pwd -P)" || return 1
    local joined
    if [[ "${cur}" == "/" ]]; then
      joined="/${tail}"
    else
      joined="${cur}/${tail}"
    fi
    local norm
    norm="$(_normalize_lexical_path "${joined}")"
    # If normalization jumped back onto an existing path or symlink (e.g. x/../real), re-resolve!
    if [[ "${norm}" != "${p}" && ( -L "${norm}" || -e "${norm}" ) ]]; then
      canonical_path "${norm}" "$((hops + 1))"
      return $?
    fi
    printf '%s\n' "${norm}"
    return 0
  fi
  _normalize_lexical_path "${p}"
}

# Check that target (after canonical + lexical resolution) stays strictly inside root.
check_path_contained() {
  local root_canon="${1}"
  local target="${2}"
  local target_canon
  target_canon="$(canonical_path "${target}")" || return 1
  case "/${target_canon}/" in
    *"/../"*)
      echo "error: unnormalized parent traversal in resolved path: ${target} -> ${target_canon}" >&2
      return 1
      ;;
  esac
  if [[ "${root_canon}" == "/" ]]; then
    [[ "${target_canon}" == /* ]] && return 0
  elif [[ "${target_canon}" == "${root_canon}" || "${target_canon}" == "${root_canon}/"* ]]; then
    return 0
  fi
  echo "error: path escapes boundary '${root_canon}': ${target} -> ${target_canon}" >&2
  return 1
}

# XDG Base Directory Spec compliant resolvers (ignore relative paths).
resolve_xdg_config_home() {
  if [[ -n "${XDG_CONFIG_HOME:-}" && "${XDG_CONFIG_HOME}" == /* ]]; then
    printf '%s\n' "${XDG_CONFIG_HOME%/}"
  else
    printf '%s/.config\n' "${HOME%/}"
  fi
}

resolve_xdg_state_home() {
  if [[ -n "${XDG_STATE_HOME:-}" && "${XDG_STATE_HOME}" == /* ]]; then
    printf '%s\n' "${XDG_STATE_HOME%/}"
  else
    printf '%s/.local/state\n' "${HOME%/}"
  fi
}

# Resolve VS Code User directory (honors VSCODE_USER_DATA_DIR or VSCODE_USER_DIR).
detect_code_user_dir() {
  if [[ -n "${VSCODE_USER_DIR:-}" ]]; then
    printf '%s\n' "${VSCODE_USER_DIR%/}"
    return 0
  fi
  if [[ -n "${VSCODE_USER_DATA_DIR:-}" ]]; then
    printf '%s/User\n' "${VSCODE_USER_DATA_DIR%/}"
    return 0
  fi
  case "$(uname -s)" in
    Darwin)
      printf '%s/Library/Application Support/Code/User\n' "${HOME%/}"
      ;;
    Linux)
      printf '%s/Code/User\n' "$(resolve_xdg_config_home)"
      ;;
    *)
      printf '%s/.config/Code/User\n' "${HOME%/}"
      ;;
  esac
}

# Verify and emit `--user-data-dir <root>` (newline-separated tokens) when a custom
# VS Code store override is active, guaranteeing that `<root>/User` is the exact
# same physical directory as `detect_code_user_dir`.
# Sets globals: CODE_STORE_USER_DIR, CODE_STORE_DATA_ROOT.
resolve_code_store() {
  CODE_STORE_USER_DIR="$(detect_code_user_dir)"
  CODE_STORE_DATA_ROOT=""

  if [[ -n "${VSCODE_USER_DATA_DIR:-}" ]]; then
    CODE_STORE_DATA_ROOT="${VSCODE_USER_DATA_DIR%/}"
    local expected_user="${CODE_STORE_DATA_ROOT}/User"
    local c_expected c_actual
    c_expected="$(canonical_path "${expected_user}")" || return 1
    c_actual="$(canonical_path "${CODE_STORE_USER_DIR}")" || return 1
    if [[ "${c_expected}" != "${c_actual}" ]]; then
      echo "error: VSCODE_USER_DIR (${CODE_STORE_USER_DIR}) disagrees with VSCODE_USER_DATA_DIR/User (${expected_user})" >&2
      return 4
    fi
    return 0
  fi

  if [[ -n "${VSCODE_USER_DIR:-}" ]]; then
    local base parent
    base="$(basename -- "${CODE_STORE_USER_DIR}")"
    parent="$(dirname -- "${CODE_STORE_USER_DIR}")"
    if [[ "${base}" == "User" ]]; then
      CODE_STORE_DATA_ROOT="${parent}"
      return 0
    fi
    # Legacy VSCODE_USER_DIR without trailing /User: warn and refuse silent split-brain
    # when CLI mutation explicitly requires a data root unless caller permits direct mode.
    if [[ "${1:-}" == "--require-data-root" ]]; then
      echo "error: VSCODE_USER_DIR='${CODE_STORE_USER_DIR}' does not end in '/User'; set VSCODE_USER_DIR='<root>/User' or VSCODE_USER_DATA_DIR='<root>' so VS Code CLI and storage.json target the same store" >&2
      return 4
    fi
  fi
  return 0
}

# Prune timestamped backups `<file>.bak.*`, retaining the newest N (default 5).
prune_backups() {
  local target="${1}"
  local keep="${2:-5}"
  local dir base
  dir="$(dirname -- "${target}")"
  base="$(basename -- "${target}")"
  [[ -d "${dir}" ]] || return 0
  local backups=()
  local f
  while IFS= read -r f; do
    [[ -n "${f}" ]] && backups+=("${f}")
  done < <(LC_ALL=C find "${dir}" -maxdepth 1 -type f -name "${base}.bak.*" -print 2>/dev/null | LC_ALL=C sort)
  local total="${#backups[@]}"
  if [[ "${total}" -le "${keep}" ]]; then
    return 0
  fi
  local drop_count=$((total - keep))
  local idx=0
  while [[ "${idx}" -lt "${drop_count}" ]]; do
    rm -f "${backups[${idx}]}"
    idx=$((idx + 1))
  done
}

# Create a bounded timestamped 0600 backup before modifying a user-owned file.
backup_user_file() {
  local target="${1}"
  local keep="${2:-5}"
  [[ -f "${target}" ]] || return 0
  local ts bak
  ts="$(date -u '+%Y%m%dT%H%M%SZ')"
  bak="${target}.bak.${ts}.$$"
  cp -p "${target}" "${bak}" || return 1
  chmod 0600 "${bak}" 2>/dev/null || true
  prune_backups "${target}" "${keep}"
  return 0
}

# Atomic write helper.
# Usage: atomic_write_file [--no-follow] [--preserve-mode] <dest> <src_file> <default_mode>
atomic_write_file() {
  local no_follow=0
  local preserve_mode=0
  while [[ $# -gt 0 ]]; do
    case "${1}" in
      --no-follow)     no_follow=1; shift ;;
      --preserve-mode) preserve_mode=1; shift ;;
      --)              shift; break ;;
      *)               break ;;
    esac
  done
  local dest="${1}"
  local src="${2}"
  local mode="${3:-0644}"

  local write_path="${dest}"
  if [[ "${no_follow}" -eq 0 && -L "${dest}" ]]; then
    write_path="$(canonical_path "${dest}")" || return 1
  fi

  local effective_mode="${mode}"
  if [[ "${preserve_mode}" -eq 1 && -f "${write_path}" ]]; then
    local existing_mode
    if existing_mode="$(file_mode "${write_path}" 2>/dev/null)"; then
      # Never widen permissions compared to existing file; preserve existing mode.
      effective_mode="${existing_mode}"
    fi
  fi

  local dir
  dir="$(dirname -- "${write_path}")"
  mkdir -p "${dir}" || return 1
  local tmp
  tmp="$(mktemp "${dir}/.tmp.atomic.XXXXXX")" || return 1
  if ! cp "${src}" "${tmp}"; then
    rm -f "${tmp}"
    return 1
  fi
  if ! chmod "${effective_mode}" "${tmp}"; then
    rm -f "${tmp}"
    return 1
  fi
  if ! mv -f "${tmp}" "${write_path}"; then
    rm -f "${tmp}"
    return 1
  fi
  return 0
}

# Atomically create a directory and claim exclusive ownership via Bash's
# builtin O_CREAT|O_EXCL noclobber redirect inside a subshell (never mutates
# caller options). Defends against Ubuntu 26.04 uutils coreutils 0.10.0 mkdir(1)
# (LP #2171333 / uutils/coreutils#13970), which exits 0 on concurrent EEXIST.
_try_claim_dir() {
  local dir="${1}"
  local claim_name="${2}"
  mkdir "${dir}" 2>/dev/null || return 1
  if ! ( set -C; : > "${dir}/${claim_name}" ) 2>/dev/null; then
    return 1
  fi
  return 0
}

# Populate lock metadata for a directory whose exclusive `pid` claim we won.
# Replaces `pid` atomically via rename (never leaving a gap where `pid` is absent),
# then writes `started_at` and `token`, and publishes `host` LAST via atomic rename
# so stale-reclaimers (requiring non-empty `pid` and `host`) never see partial state.
_write_lock_metadata() {
  local lock_dir="${1}"
  local host_name
  printf '%s\n' "$$" > "${lock_dir}/.pid.$$" || return 1
  mv -f "${lock_dir}/.pid.$$" "${lock_dir}/pid" || { rm -f "${lock_dir}/.pid.$$"; return 1; }
  date -u '+%Y-%m-%dT%H:%M:%SZ' > "${lock_dir}/started_at" || return 1
  printf '%s.%s.%s\n' "$$" "${RANDOM:-0}" "${RANDOM:-0}" > "${lock_dir}/token" || return 1
  host_name="$(hostname 2>/dev/null || true)"
  printf '%s\n' "${host_name:-unknown}" > "${lock_dir}/.host.$$" || return 1
  mv -f "${lock_dir}/.host.$$" "${lock_dir}/host" || { rm -f "${lock_dir}/.host.$$"; return 1; }
}

# Return 0 ONLY when target_pid is positively confirmed dead on the local host.
# Fail-closed (return 1 = treat as alive/unknown) on invalid PID, self PID,
# live PID (including EPERM owned by another user), broken `ps`, or transient `ps` error.
_pid_confirmed_dead() {
  local target_pid="${1}"
  [[ "${target_pid}" =~ ^[1-9][0-9]*$ ]] || return 1
  [[ "${target_pid}" != "$$" ]] || return 1

  # Atomic kernel check (Bash builtin, zero forks): exit 0 means definitely alive.
  if kill -0 "${target_pid}" 2>/dev/null; then
    return 1
  fi

  # Single-invocation POSIX `ps` snapshot querying BOTH self ($$) and target_pid
  # (portable across GNU/procps-ng and macOS BSD `ps`). Requiring exit 0 AND $$
  # present in output proves THIS exact `ps` scan succeeded (fails closed on broken
  # `ps` stubs and transient procps-ng /proc reap failures), and catches another
  # user's live PID where `kill -0` returned EPERM.
  local ps_out=""
  if ! ps_out="$(ps -p "$$,${target_pid}" -o pid= 2>/dev/null)"; then
    return 1
  fi

  local saw_self=0
  local saw_target=0
  local line
  while IFS= read -r line; do
    line="${line#"${line%%[![:space:]]*}"}"
    line="${line%"${line##*[![:space:]]}"}"
    if [[ "${line}" == "$$" ]]; then
      saw_self=1
    fi
    if [[ "${line}" == "${target_pid}" ]]; then
      saw_target=1
    fi
  done <<EOF
${ps_out}
EOF

  [[ "${saw_self}" -eq 1 && "${saw_target}" -eq 0 ]]
}

# Exclusively claim a fresh staging parent directory on the same filesystem as
# the target lock directory using atomic `mkdir` + O_CREAT|O_EXCL claim file
# (`_try_claim_dir`). Moving a lock directory to `"${stage_dir}/lock"` guarantees
# the leaf destination does not exist (so POSIX `mv` can never nest the lock inside
# a pre-existing directory) and never runs `rm -rf` on an unowned path.
_claim_detach_parent() {
  local base_prefix="${1}"
  [[ -n "${base_prefix}" && "${base_prefix}" != "/" ]] || return 1
  local attempt=0
  local candidate=""
  while [[ "${attempt}" -lt 64 ]]; do
    candidate="${base_prefix}.${attempt}"
    if [[ ! -e "${candidate}" && ! -L "${candidate}" ]] \
       && _try_claim_dir "${candidate}" ".detach_claim"; then
      printf '%s\n' "${candidate}"
      return 0
    fi
    attempt=$((attempt + 1))
  done
  candidate="$(mktemp -d "${base_prefix}.XXXXXX" 2>/dev/null || true)"
  if [[ -n "${candidate}" && -d "${candidate}" && ! -L "${candidate}" ]]; then
    printf '%s\n' "${candidate}"
    return 0
  fi
  return 1
}

# Atomically detach and remove a lock directory only when owned by $$.
# Pass allow_uninit=1 ONLY from acquire_lock rollback after _try_claim_dir succeeded
# and _write_lock_metadata failed before pid was populated.
_cleanup_owned_lock_dir() {
  local lock_dir="${1}"
  local allow_uninit="${2:-0}"
  while [[ "${lock_dir}" == */ && "${lock_dir}" != "/" ]]; do
    lock_dir="${lock_dir%/}"
  done
  [[ -n "${lock_dir}" && "${lock_dir}" != "/" ]] || return 1
  [[ -d "${lock_dir}" && ! -L "${lock_dir}" ]] || return 0
  local cur_pid
  cur_pid="$(cat "${lock_dir}/pid" 2>/dev/null || true)"
  if [[ -n "${cur_pid}" ]]; then
    [[ "${cur_pid}" == "$$" ]] || return 0
  elif [[ "${allow_uninit}" -ne 1 ]]; then
    return 0
  fi
  local rel_stage=""
  if ! rel_stage="$(_claim_detach_parent "${lock_dir}.release.$$")"; then
    printf 'warning: lock: failed to claim detach directory for %s\n' "${lock_dir}" >&2
    return 1
  fi
  local rel_dir="${rel_stage}/lock"
  if mv "${lock_dir}" "${rel_dir}" 2>/dev/null; then
    local moved_pid
    moved_pid="$(cat "${rel_dir}/pid" 2>/dev/null || true)"
    if [[ "${moved_pid}" == "$$" ]] || [[ -z "${moved_pid}" && "${allow_uninit}" -eq 1 ]]; then
      rm -rf "${rel_stage}"
    else
      printf 'warning: lock: unexpected owner pid=%s during release cleanup of %s\n' \
        "${moved_pid:-unknown}" "${lock_dir}" >&2
      if [[ ! -e "${lock_dir}" && ! -L "${lock_dir}" ]] && mv "${rel_dir}" "${lock_dir}" 2>/dev/null; then
        rm -rf "${rel_stage}" 2>/dev/null || true
      fi
    fi
  else
    rm -rf "${rel_stage}" 2>/dev/null || true
  fi
}

# ABA-free fail-closed directory lock (NEVER silently auto-evicts stale locks).
# Usage: acquire_lock <lock_dir> [timeout_secs] [--break-stale-lock]
acquire_lock() {
  local lock_dir="${1}"
  while [[ "${lock_dir}" == */ && "${lock_dir}" != "/" ]]; do
    lock_dir="${lock_dir%/}"
  done
  [[ -n "${lock_dir}" && "${lock_dir}" != "/" ]] || return 1
  local timeout="${2:-10}"
  local break_stale=0
  if [[ "${3:-}" == "--break-stale-lock" || "${ARTAGON_VSCODE_BREAK_STALE_LOCK:-0}" == "1" ]]; then
    break_stale=1
  fi

  local parent
  parent="$(dirname -- "${lock_dir}")"
  mkdir -p "${parent}" || return 1

  local reclaim_guard="${lock_dir}.reclaim"
  local waited=0
  while true; do
    if _try_claim_dir "${lock_dir}" "pid"; then
      if ! _write_lock_metadata "${lock_dir}"; then
        _cleanup_owned_lock_dir "${lock_dir}" 1 || true
        return 1
      fi
      return 0
    fi

    if [[ "${break_stale}" -eq 1 && ! -L "${lock_dir}" && -s "${lock_dir}/pid" && -s "${lock_dir}/host" ]]; then
      # Serialize stale-lock reclamation atomically under a secondary reclaim guard
      # so two concurrent reclaimers can never race and move a newly acquired owner's lock.
      if _try_claim_dir "${reclaim_guard}" "owner"; then
        local acquired_after_reap=0
        local owner_pid owner_host owner_ts owner_tok my_host
        if [[ ! -L "${lock_dir}" && -s "${lock_dir}/pid" && -s "${lock_dir}/host" ]]; then
          owner_pid="$(cat "${lock_dir}/pid" 2>/dev/null || true)"
          owner_host="$(cat "${lock_dir}/host" 2>/dev/null || true)"
          owner_ts="$(cat "${lock_dir}/started_at" 2>/dev/null || true)"
          owner_tok="$(cat "${lock_dir}/token" 2>/dev/null || true)"
          my_host="$(hostname 2>/dev/null || true)"
          my_host="${my_host:-unknown}"
          # Only reap confirmed-dead local-host PID via atomic kill -0 + single-call ps snapshot.
          if [[ -n "${owner_host}" && "${owner_host}" == "${my_host}" ]] \
             && _pid_confirmed_dead "${owner_pid}"; then
            # Re-verify lock identity AFTER confirming owner_pid is dead. A dead PID cannot
            # release the lock, so if metadata still matches, no live owner replaced it between
            # our initial read and the liveness check.
            local recheck_pid recheck_host recheck_ts recheck_tok
            recheck_pid="$(cat "${lock_dir}/pid" 2>/dev/null || true)"
            recheck_host="$(cat "${lock_dir}/host" 2>/dev/null || true)"
            recheck_ts="$(cat "${lock_dir}/started_at" 2>/dev/null || true)"
            recheck_tok="$(cat "${lock_dir}/token" 2>/dev/null || true)"
            if [[ "${recheck_pid}" == "${owner_pid}" \
               && "${recheck_host}" == "${owner_host}" \
               && "${recheck_ts}" == "${owner_ts}" \
               && "${recheck_tok}" == "${owner_tok}" ]]; then
              local reap_stage=""
              if reap_stage="$(_claim_detach_parent "${lock_dir}.reap.$$")"; then
                local reap_dir="${reap_stage}/lock"
                if mv "${lock_dir}" "${reap_dir}" 2>/dev/null; then
                  local reaped_pid reaped_host reaped_ts reaped_tok
                  reaped_pid="$(cat "${reap_dir}/pid" 2>/dev/null || true)"
                  reaped_host="$(cat "${reap_dir}/host" 2>/dev/null || true)"
                  reaped_ts="$(cat "${reap_dir}/started_at" 2>/dev/null || true)"
                  reaped_tok="$(cat "${reap_dir}/token" 2>/dev/null || true)"
                  if [[ "${reaped_pid}" == "${owner_pid}" \
                     && "${reaped_host}" == "${owner_host}" \
                     && "${reaped_ts}" == "${owner_ts}" \
                     && "${reaped_tok}" == "${owner_tok}" ]]; then
                    # Re-claim lock_dir BEFORE deleting reap_stage to minimize the empty-slot window.
                    if _try_claim_dir "${lock_dir}" "pid"; then
                      if _write_lock_metadata "${lock_dir}"; then
                        acquired_after_reap=1
                      else
                        _cleanup_owned_lock_dir "${lock_dir}" 1 || true
                      fi
                    fi
                    echo "lock: removing confirmed-dead stale lock (pid=${owner_pid}): ${lock_dir}" >&2
                    rm -rf "${reap_stage}"
                  else
                    # External actor replaced lock_dir between recheck and mv; never nest reap_dir
                    # inside an existing replacement lock_dir.
                    printf 'warning: lock: unexpected owner during stale reclaim (expected pid=%s, moved pid=%s): %s\n' \
                      "${owner_pid}" "${reaped_pid:-unknown}" "${lock_dir}" >&2
                    if [[ ! -e "${lock_dir}" && ! -L "${lock_dir}" ]] && mv "${reap_dir}" "${lock_dir}" 2>/dev/null; then
                      rm -rf "${reap_stage}" 2>/dev/null || true
                    fi
                  fi
                else
                  rm -rf "${reap_stage}" 2>/dev/null || true
                fi
              else
                printf 'warning: lock: failed to claim reap detach directory for %s\n' "${lock_dir}" >&2
              fi
            fi
          fi
        fi
        # Atomically detach reclaim_guard with `owner` still intact before removing it,
        # so a delayed non-exclusive mkdir loser can never claim a half-torn-down guard.
        local guard_stage=""
        if guard_stage="$(_claim_detach_parent "${reclaim_guard}.release.$$")"; then
          mv "${reclaim_guard}" "${guard_stage}/lock" 2>/dev/null || true
          rm -rf "${guard_stage}" 2>/dev/null || true
        else
          printf 'warning: lock: failed to claim detach directory for reclaim guard %s\n' \
            "${reclaim_guard}" >&2
        fi
        if [[ "${acquired_after_reap}" -eq 1 ]]; then
          return 0
        fi
        break_stale=0
      fi
    fi

    if [[ "${waited}" -ge "${timeout}" ]]; then
      local lpid lhost lts
      lpid="$(cat "${lock_dir}/pid" 2>/dev/null || true)"
      lhost="$(cat "${lock_dir}/host" 2>/dev/null || true)"
      lts="$(cat "${lock_dir}/started_at" 2>/dev/null || true)"
      printf 'error: lock busy after %ss: %s (pid=%s host=%s started=%s)\n' \
        "${timeout}" "${lock_dir}" "${lpid:-unknown}" "${lhost:-unknown}" "${lts:-unknown}" >&2
      printf 'hint: if pid %s is dead, rerun with --break-stale-lock or remove %s manually\n' \
        "${lpid:-unknown}" "${lock_dir}" >&2
      return 1
    fi
    sleep 1
    waited=$((waited + 1))
  done
}

# Atomically detach and remove lock directory only when owned by this PID.
release_lock() {
  local lock_dir="${1}"
  while [[ "${lock_dir}" == */ && "${lock_dir}" != "/" ]]; do
    lock_dir="${lock_dir%/}"
  done
  [[ -n "${lock_dir}" && "${lock_dir}" != "/" ]] || return 1
  [[ -d "${lock_dir}" && ! -L "${lock_dir}" ]] || return 0
  local owner_pid
  owner_pid="$(cat "${lock_dir}/pid" 2>/dev/null || true)"
  if [[ "${owner_pid}" == "$$" ]]; then
    _cleanup_owned_lock_dir "${lock_dir}" 0
  fi
}

# Detect whether VS Code desktop app is currently running (skip when tests opt out).
is_vscode_running() {
  if [[ "${ARTAGON_VSCODE_TEST_RUNNING:-}" == "1" ]]; then
    return 0
  fi
  if [[ "${ARTAGON_VSCODE_TEST_RUNNING:-}" == "0" ]]; then
    return 1
  fi
  case "$(uname -s)" in
    Darwin)
      local ps_out=""
      if ! ps_out="$(ps -eo args= 2>/dev/null)"; then
        echo "warning: ps process scan failed; treating VS Code as running (fail-closed)" >&2
        return 0
      fi
      # Drain ps output via awk so large process tables never trigger SIGPIPE (141) under pipefail.
      # VS Code 1.147+ on macOS runs as Contents/MacOS/Code (older releases used Contents/MacOS/Electron);
      # match absolute paths including spaces in parent directories while rejecting unrelated commands
      # referencing the path in argv[1+], and exclude transient CLI out/cli.js invocations.
      printf '%s\n' "${ps_out}" | LC_ALL=C awk '
        {
          line = $0
          sub(/^[[:space:]]+/, "", line)
          if (line ~ /out\/cli\.js/) next
          if (match(line, /\/Visual Studio Code(\.app)?\/Contents\/MacOS\/(Code|Electron)([[:space:]]|$)/)) {
            prefix = substr(line, 1, RSTART - 1)
            if (prefix == "" || (prefix ~ /^\// && prefix !~ /[[:space:]]\//)) {
              found = 1
            }
          }
        }
        END { exit (found ? 0 : 1) }
      ' && return 0
      return 1
      ;;
    Linux)
      local ps_out=""
      if ! ps_out="$(ps -eo args= 2>/dev/null)"; then
        echo "warning: ps process scan failed; treating VS Code as running (fail-closed)" >&2
        return 0
      fi
      # Anchor argv[0] to .../code and exclude transient CLI (out/cli.js) and remote-cli invocations.
      printf '%s\n' "${ps_out}" | LC_ALL=C awk '
        /^[[:space:]]*[^[:space:]]*\/code([[:space:]]|$)/ && !/out\/cli\.js/ && !/\/remote-cli\// { found = 1 }
        END { exit (found ? 0 : 1) }
      ' && return 0
      return 1
      ;;
    *)
      return 1
      ;;
  esac
}

# Shared parsed-config autonomy/exec deny-list check over a JSON object on stdin.
# Prints matching violation descriptions (one per line) and returns 1 if ANY violation exists.
# Used by scripts/validate-json.sh and security regression tests (pure Bash 3.2 + jq).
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
