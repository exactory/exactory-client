# POSIX sh helper sourced by bin/exactory and bin/exactory-hook.
# Expects SCRIPT_DIR and PLUGIN_ROOT to be resolved physical directory paths.
# Sets EXACTORY_RESOLVED_BIN to a canonical executable path and returns 0 when found, or returns 1 otherwise.

EXACTORY_RESOLVED_BIN=""

if [ -z "${SCRIPT_DIR:-}" ]; then
  return 1
fi
_exactory_script_phys=$(CDPATH= cd -- "$SCRIPT_DIR" 2>/dev/null && pwd -P) || return 1
_exactory_self_cli="${_exactory_script_phys%/}/exactory"
_exactory_self_hook="${_exactory_script_phys%/}/exactory-hook"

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
  [ "$1" = "$_exactory_self_cli" ] || [ "$1" = "$_exactory_self_hook" ]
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
  return 0
}

if [ -n "${EXACTORY_BIN:-}" ]; then
  if _exactory_try_candidate "$EXACTORY_BIN"; then
    return 0
  fi
  return 1
fi

if [ -n "${PLUGIN_ROOT:-}" ]; then
  if _exactory_try_candidate "${PLUGIN_ROOT%/}/bin/exactory-native"; then
    return 0
  fi
  if _exactory_try_candidate "${PLUGIN_ROOT%/}/target/release/exactory"; then
    return 0
  fi
fi

if [ -n "${HOME:-}" ]; then
  if _exactory_try_candidate "${HOME%/}/.local/bin/exactory"; then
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

    if _exactory_try_candidate "${_exactory_entry%/}/exactory"; then
      return 0
    fi
  done
fi

return 1
