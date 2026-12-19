# POSIX sh helper sourced by bin/exactory and bin/exactory-hook.
# Expects SCRIPT_DIR and PLUGIN_ROOT to be resolved physical directory paths.
# Only EXACTORY_RESOLVED_BIN contains a path. The source and failure labels
# are fixed strings for hook diagnostics, even on early returns.

EXACTORY_RESOLVED_BIN=""
EXACTORY_RESOLUTION_SOURCE=none
EXACTORY_RESOLUTION_FAILURE=invalid_script_dir

if [ -z "${SCRIPT_DIR:-}" ]; then
  return 1
fi
_exactory_script_phys=$(CDPATH= cd -- "$SCRIPT_DIR" 2>/dev/null && pwd -P) || return 1
EXACTORY_RESOLUTION_FAILURE=not_found

_exactory_canonicalize_file() {
  _exactory_cur="$1"
  _exactory_hops=0
  while :; do
    case "$_exactory_cur" in
      -*) _exactory_cur="./$_exactory_cur" ;;
    esac
    [ -L "$_exactory_cur" ] || break
    _exactory_hops=$((_exactory_hops + 1))
    if [ "$_exactory_hops" -gt 40 ]; then
      return 1
    fi
    _exactory_dir=$(dirname -- "$_exactory_cur") || return 1
    _exactory_phys_dir=$(CDPATH= cd -- "$_exactory_dir" 2>/dev/null && pwd -P) || return 1
    _exactory_link=$(readlink "$_exactory_cur" 2>/dev/null) || return 1
    [ -n "$_exactory_link" ] || return 1
    case "$_exactory_link" in
      /*) _exactory_cur="$_exactory_link" ;;
      *) _exactory_cur="${_exactory_phys_dir%/}/$_exactory_link" ;;
    esac
  done
  case "$_exactory_cur" in
    ""|*/) return 1 ;;
  esac
  _exactory_dir=$(dirname -- "$_exactory_cur") || return 1
  _exactory_base=$(basename -- "$_exactory_cur") || return 1
  case "$_exactory_base" in
    ""|"/"|"."|"..") return 1 ;;
  esac
  _exactory_phys_dir=$(CDPATH= cd -- "$_exactory_dir" 2>/dev/null && pwd -P) || return 1
  printf '%s/%s\n' "${_exactory_phys_dir%/}" "$_exactory_base"
}

_exactory_is_self_wrapper() {
  # Compare file identity to catch hard links and case-insensitive paths.
  # Legacy symlinks to exactory are already resolved by canonicalization.
  for _exactory_name in exactory exactory-hook exactory-check exactory-cohort \
    exactory-derive exactory-draft exactory-lab exactory-math exactory-problem \
    exactory-research exactory-review; do
    _exactory_wrapper="${_exactory_script_phys%/}/$_exactory_name"
    if [ ! -L "$_exactory_wrapper" ] && [ "$1" -ef "$_exactory_wrapper" ]; then
      return 0
    fi
  done
  return 1
}

_exactory_try_candidate() {
  _exactory_cand="$1"
  if [ ! -f "$_exactory_cand" ] || [ ! -x "$_exactory_cand" ]; then
    return 1
  fi
  if ! _exactory_canon=$(_exactory_canonicalize_file "$_exactory_cand"); then
    return 1
  fi
  if [ ! -f "$_exactory_canon" ] || [ ! -x "$_exactory_canon" ]; then
    return 1
  fi
  if _exactory_is_self_wrapper "$_exactory_canon"; then
    return 1
  fi
  EXACTORY_RESOLVED_BIN="$_exactory_canon"
  EXACTORY_RESOLUTION_SOURCE="$2"
  EXACTORY_RESOLUTION_FAILURE=none
  return 0
}

if [ "${EXACTORY_BIN+x}" = x ]; then
  if _exactory_try_candidate "$EXACTORY_BIN" override; then
    return 0
  fi
  EXACTORY_RESOLUTION_SOURCE=override
  EXACTORY_RESOLUTION_FAILURE=invalid_override
  return 1
fi

if [ -n "${PLUGIN_ROOT:-}" ]; then
  if _exactory_try_candidate "${PLUGIN_ROOT%/}/bin/exactory-native" plugin; then
    return 0
  fi
  if _exactory_try_candidate "${PLUGIN_ROOT%/}/target/release/exactory" release; then
    return 0
  fi
fi

if [ -n "${HOME:-}" ]; then
  if _exactory_try_candidate "${HOME%/}/.local/bin/exactory" home; then
    return 0
  fi
fi

_exactory_path_rest="${PATH:-}"
if [ -n "$_exactory_path_rest" ]; then
  _exactory_has_more=1
  while [ "$_exactory_has_more" -eq 1 ]; do
    case "$_exactory_path_rest" in
      *:*)
        _exactory_entry="${_exactory_path_rest%%:*}"
        _exactory_path_rest="${_exactory_path_rest#*:}"
        ;;
      *)
        _exactory_entry="$_exactory_path_rest"
        _exactory_path_rest=""
        _exactory_has_more=0
        ;;
    esac

    case "$_exactory_entry" in
      /*) ;;
      *) continue ;;
    esac

    if _exactory_try_candidate "${_exactory_entry%/}/exactory" path; then
      return 0
    fi
  done
fi

return 1
