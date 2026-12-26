#!/usr/bin/env bash
set -euo pipefail

# xdg-desktop-portal-termfilechooser expands its command template as:
#   %m %d %s %f %o
# (multiple, directory, save, start directory, output file).
multiple="${1:-0}"
directory="${2:-0}"
save="${3:-0}"
start_dir="${4:-}"
out_file="${5:-}"
save_name="${6:-${NIXFILE_SAVE_NAME:-archivo}}"

is_true() {
    case "${1:-}" in
        1|true|TRUE|yes|YES|on|ON) return 0 ;;
        *) return 1 ;;
    esac
}

if [[ -n "$start_dir" ]]; then
    # A few portal configurations pass a file as the initial location. The
    # CLI accepts a directory, so use its parent in that case.
    if [[ -f "$start_dir" ]]; then
        start_dir="$(dirname -- "$start_dir")"
    elif is_true "$save" && [[ ! -d "$start_dir" ]]; then
        save_name="$(basename -- "$start_dir")"
        start_dir="$(dirname -- "$start_dir")"
    fi
fi

args=()
if is_true "$directory"; then
    args+=(--pick-dir)
elif is_true "$save"; then
    args+=(--save "$save_name")
elif is_true "$multiple"; then
    args+=(--pick-files)
else
    args+=(--pick-file)
fi

if [[ -n "$start_dir" ]]; then
    args+=(--start-dir "$start_dir")
fi

if [[ -n "$out_file" ]]; then
    args+=(--out "$out_file")
fi

exec "${NIXFILE_BIN:-nixfile}" "${args[@]}"
