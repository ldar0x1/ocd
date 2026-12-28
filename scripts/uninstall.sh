#!/usr/bin/env bash
# Removes the ocd that scripts/install.sh installed for the current user (no root needed):
#
#   curl -fsSL https://raw.githubusercontent.com/sphinxid/ocd/main/scripts/uninstall.sh | bash
#   wget -qO- https://raw.githubusercontent.com/sphinxid/ocd/main/scripts/uninstall.sh | bash
#
# It stops the background service, deletes the binary from ~/.local/bin and takes the PATH lines the install
# script added back out of your shell's startup files (only when nothing else is left in that folder).
# Sessions, credentials, config and caches stay: they are in opencode's folders, which opencode uses too.
#
# Settings (environment variables, or flags after `bash -s --`):
#   OCD_INSTALL_DIR=<dir>     --dir <dir>        remove ocd from there instead of ~/.local/bin
#   OCD_NO_MODIFY_PATH=1      --no-modify-path   don't touch shell startup files
#   OCD_NO_STOP=1             --no-stop          don't stop the background service
#   OCD_DRY_RUN=1             --dry-run          say what would be removed and change nothing
#
# Everything runs from main() at the bottom, so a download cut short runs nothing.

set -euo pipefail

REPO="sphinxid/ocd"
DRY=0

info() { printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

# is_ocd <file>: whether the file is an ocd binary. One that cannot run here (a build for another system, or for a
# newer glibc) still counts, by the release address every ocd carries.
is_ocd() {
  local reported
  reported="$("$1" --version </dev/null 2>/dev/null)" || reported=""
  case "$reported" in "ocd v"*) return 0 ;; esac
  LC_ALL=C grep -q -a -F "$REPO" "$1" 2>/dev/null
}

# The startup files the install script may have written to, whichever shell was in use then.
shell_rcs() {
  printf '%s\n' \
    "${ZDOTDIR:-$HOME}/.zshrc" \
    "$HOME/.bashrc" \
    "$HOME/.bash_profile" \
    "$HOME/.profile" \
    "${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish"
}

# without_path_lines <file> <dir>: prints <file> without the install script's `# ocd` line, the PATH line for <dir>
# under it and the blank line before them. Exits 3 when the file has no such lines.
without_path_lines() {
  local shown="$2"
  case "$2" in "$HOME"/*) shown="\$HOME/${2#"$HOME"/}" ;; esac
  OCD_EXPORT="export PATH=\"$shown:\$PATH\"" OCD_FISH="fish_add_path \"$shown\"" awk '
    { line[NR] = $0 }
    END {
      n = 0
      for (i = 1; i <= NR; i++) {
        if (line[i] == "# ocd" && i < NR && (line[i + 1] == ENVIRON["OCD_EXPORT"] || line[i + 1] == ENVIRON["OCD_FISH"])) {
          if (n > 0 && out[n] == "") n--
          i++
          found = 1
          continue
        }
        out[++n] = line[i]
      }
      for (i = 1; i <= n; i++) print out[i]
      exit found ? 0 : 3
    }' "$1"
}

# remove_from_path <dir> <keep>: takes the install script's PATH lines for <dir> out of the startup files, or with
# <keep> = 1 only says where they are.
remove_from_path() {
  local dir="$1" keep="$2" rc tmp
  tmp="$(mktemp "${TMPDIR:-/tmp}/ocd-uninstall.XXXXXX")"
  # shellcheck disable=SC2064 # expand $tmp now
  trap "rm -f '$tmp'" EXIT
  while IFS= read -r rc; do
    [ -f "$rc" ] || continue
    without_path_lines "$rc" "$dir" >"$tmp" || continue
    if [ "$keep" = 1 ]; then
      info "left $dir on PATH in $rc: other programs are in that folder (the lines under '# ocd' add it)"
    elif [ "$DRY" = 1 ]; then
      info "would remove the PATH lines under '# ocd' from $rc"
    else
      # Written through the file, so a startup file that is a link stays one.
      cat "$tmp" >"$rc"
      info "removed the PATH lines under '# ocd' from $rc"
    fi
  done <<EOF
$(shell_rcs)
EOF
}

main() {
  local dir="${OCD_INSTALL_DIR:-}"
  local modify_path=1 stop=1
  [ -z "${OCD_NO_MODIFY_PATH:-}" ] || modify_path=0
  [ -z "${OCD_NO_STOP:-}" ] || stop=0
  [ -z "${OCD_DRY_RUN:-}" ] || DRY=1
  while [ $# -gt 0 ]; do
    case "$1" in
      --dir) dir="${2:?--dir needs a directory}"; shift 2 ;;
      --no-modify-path) modify_path=0; shift ;;
      --no-stop) stop=0; shift ;;
      --dry-run) DRY=1; shift ;;
      -h | --help)
        info "usage: uninstall.sh [--dir <dir>] [--no-modify-path] [--no-stop] [--dry-run]"
        return 0
        ;;
      *) die "unknown option $1" ;;
    esac
  done
  [ -n "${HOME:-}" ] || die "HOME is not set"
  case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*) die "on Windows, stop the service with 'ocd service stop' and delete ocd.exe from where you put it" ;;
  esac
  [ -n "$dir" ] || dir="$HOME/.local/bin"
  case "$dir" in /*) ;; *) dir="$PWD/$dir" ;; esac
  [ "$dir" = "/" ] || dir="${dir%/}"

  local bin="$dir/ocd" removed=0
  if [ -d "$bin" ] && [ ! -L "$bin" ]; then
    die "$bin is a folder, not the ocd binary"
  elif [ -e "$bin" ] || [ -L "$bin" ]; then
    is_ocd "$bin" || die "$bin does not look like ocd, so it was left alone; delete it yourself if it should go"
    if [ "$stop" = 1 ]; then
      # A binary that cannot run here has no service to stop.
      local state
      state="$("$bin" service status </dev/null 2>/dev/null)" || state="stopped"
      if [ "$state" != "stopped" ]; then
        if [ "$DRY" = 1 ]; then
          info "would stop the ocd service"
        elif "$bin" service stop </dev/null >/dev/null 2>&1; then
          info "stopped the ocd service"
        else
          warn "could not stop the ocd service; it keeps running until it is stopped or the machine restarts"
        fi
      fi
    fi
    if [ "$DRY" = 1 ]; then
      info "would remove $bin"
    else
      rm -f "$bin" || die "could not remove $bin"
      info "removed $bin"
    fi
    removed=1
  else
    info "no ocd in $dir"
  fi

  # What an interrupted install or upgrade left next to the binary.
  local left
  for left in "$dir"/ocd.new.* "$dir"/.ocd.upgrade-*; do
    [ -f "$left" ] || continue
    if [ "$DRY" = 1 ]; then
      info "would remove $left"
    else
      rm -f "$left" && info "removed $left"
    fi
  done

  if [ "$modify_path" = 1 ]; then
    # Other programs in the folder still need it on PATH. A dry run counts the binary as gone.
    local others
    # shellcheck disable=SC2010 # names only, matched whole
    others="$(ls -A "$dir" 2>/dev/null | grep -v -x -e 'ocd\.new\..*' -e '\.ocd\.upgrade-.*' || true)"
    [ "$DRY" = 0 ] || others="$(printf '%s\n' "$others" | grep -v -x 'ocd' || true)"
    if [ -n "$others" ]; then
      remove_from_path "$dir" 1
    else
      remove_from_path "$dir" 0
    fi
  fi

  # Another copy elsewhere on PATH is not this script's to remove.
  hash -r 2>/dev/null || true
  local resolved
  resolved="$(command -v ocd 2>/dev/null || true)"
  if [ -n "$resolved" ] && [ "$resolved" != "$bin" ]; then
    warn "\`ocd\` still runs $resolved; to remove that one too, run this again with --dir $(dirname "$resolved")"
  fi

  if [ "$removed" = 1 ]; then
    local -a data=()
    local d
    for d in "${XDG_DATA_HOME:-$HOME/.local/share}" "${XDG_CONFIG_HOME:-$HOME/.config}" "${XDG_STATE_HOME:-$HOME/.local/state}" "${XDG_CACHE_HOME:-$HOME/.cache}"; do
      [ ! -d "$d/opencode" ] || data+=("$d/opencode")
    done
    info ""
    if [ "$DRY" = 1 ]; then
      info "dry run: nothing was changed"
    else
      info "ocd is uninstalled"
    fi
    # (bash 3.2 on macOS treats an empty array as unset under `set -u`.)
    if [ "${#data[@]}" -gt 0 ]; then
      info "sessions, credentials, config and caches were left in opencode's folders, which opencode uses too:"
      for d in "${data[@]}"; do
        info "  $d"
      done
      info "delete them only if you want opencode's data gone as well"
    fi
  fi
}

main "$@"
