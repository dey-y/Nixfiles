#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
repo_dir="$(cd -- "$script_dir/.." && pwd)"
user_home="${HOME:?HOME no está definido}"
bin_dir="$user_home/.local/bin"
lib_dir="$user_home/.local/lib/nixfile"
applications_dir="$user_home/.local/share/applications"
icons_base_dir="$user_home/.local/share/icons/hicolor"

if command -v nix >/dev/null 2>&1; then
    nix develop "$repo_dir" -c cargo build --release
elif command -v cargo >/dev/null 2>&1; then
    cargo build --release --manifest-path "$repo_dir/Cargo.toml"
else
    echo "Se necesita nix o cargo para compilar Nixfile" >&2
    exit 1
fi

binary="$repo_dir/target/release/nixfile"
if [[ ! -x "$binary" ]]; then
    echo "No se encontró el binario compilado: $binary" >&2
    exit 1
fi

mkdir -p -- "$bin_dir" "$lib_dir" "$applications_dir"

gst_plugin_system_path=""
gdk_pixbuf_module_file=""
xdg_data_dirs=""
ffmpegthumbnailer_bin=""
if command -v nix >/dev/null 2>&1; then
    mkdir -p -- "$lib_dir"
    # Registrar GC root del entorno runtime para que nix-collect-garbage no elimine
    # GStreamer, gdk-pixbuf, WhiteSur ni ffmpegthumbnailer mientras Nixfile esté instalado.
    nix develop --profile "$lib_dir/runtime-env-profile" "$repo_dir" -c true >/dev/null 2>&1 || true
    runtime_env="$(
        nix develop "$repo_dir" -c bash -c \
            'printf "%s\n%s\n%s\n%s\n" "$GST_PLUGIN_SYSTEM_PATH_1_0" "$GDK_PIXBUF_MODULE_FILE" "$XDG_DATA_DIRS" "$(command -v ffmpegthumbnailer || true)"' \
            2>/dev/null || true
    )"
    runtime_values=()
    mapfile -t runtime_values <<< "$runtime_env"
    gst_plugin_system_path="${runtime_values[0]:-}"
    gdk_pixbuf_module_file="${runtime_values[1]:-}"
    raw_xdg_data_dirs="${runtime_values[2]:-}"
    ffmpegthumbnailer_bin="${runtime_values[3]:-}"

    # Keep only essential runtime XDG_DATA_DIRS (icon theme + GTK4/GSettings
    # schemas), deduplicated, so GTK4 doesn't stat ~80 dev paths on cold start.
    declare -A seen_xdg=()
    filtered_xdg=()
    IFS=':' read -r -a xdg_parts <<< "$raw_xdg_data_dirs"
    for dir in "${xdg_parts[@]}"; do
        [[ -n "$dir" && -z "${seen_xdg[$dir]:-}" ]] || continue
        case "$dir" in
            *Whitesur-icon-theme*|*gsettings-schemas*|*gtk4-*/share)
                seen_xdg["$dir"]=1
                filtered_xdg+=("$dir")
                ;;
        esac
    done
    if [[ ${#filtered_xdg[@]} -gt 0 ]]; then
        xdg_data_dirs="$(IFS=:; echo "${filtered_xdg[*]}")"
    fi
fi

printf -v gst_plugin_system_path_q '%q' "$gst_plugin_system_path"
printf -v gdk_pixbuf_module_file_q '%q' "$gdk_pixbuf_module_file"
printf -v xdg_data_dirs_q '%q' "$xdg_data_dirs"
printf -v ffmpegthumbnailer_bin_q '%q' "$ffmpegthumbnailer_bin"

binary_path="$lib_dir/nixfile.bin"
binary_tmp="$lib_dir/.nixfile.bin.$$.tmp"
cp -- "$binary" "$binary_tmp"
chmod 0755 "$binary_tmp"
mv -f -- "$binary_tmp" "$binary_path"

portal_wrapper_path="$lib_dir/portal-wrapper.sh"
portal_wrapper_tmp="$lib_dir/.portal-wrapper.sh.$$.tmp"
cp -- "$repo_dir/scripts/portal-wrapper.sh" "$portal_wrapper_tmp"
chmod 0755 "$portal_wrapper_tmp"
mv -f -- "$portal_wrapper_tmp" "$portal_wrapper_path"

wrapper_tmp="$bin_dir/.nixfile.$$.tmp"
cat > "$wrapper_tmp" <<EOF
#!/usr/bin/env bash
set -euo pipefail

# Win + E can skip launching GTK when the manager already owns its bus name.
# Explicit paths, picker modes and cold starts still go through the CLI.
if [[ \$# -eq 0 ]] && command -v busctl >/dev/null 2>&1 && busctl --user --auto-start=no call dev.dey.Nixfile /dev/dey/Nixfile org.freedesktop.Application Activate 'a{sv}' 0 >/dev/null 2>&1; then
    exit 0
fi

if [[ -n $gst_plugin_system_path_q ]]; then
    export GST_PLUGIN_SYSTEM_PATH_1_0=$gst_plugin_system_path_q
fi
if [[ -n $gdk_pixbuf_module_file_q ]]; then
    export GDK_PIXBUF_MODULE_FILE=$gdk_pixbuf_module_file_q
fi
if [[ -n $xdg_data_dirs_q ]]; then
    export XDG_DATA_DIRS="$xdg_data_dirs_q:\${XDG_DATA_DIRS:-/run/current-system/sw/share}"
fi
if [[ -n $ffmpegthumbnailer_bin_q && -x $ffmpegthumbnailer_bin_q ]]; then
    export PATH="$(dirname $ffmpegthumbnailer_bin_q):\$PATH"
fi

exec -a nixfile "$binary_path" "\$@"
EOF
chmod 0755 "$wrapper_tmp"
mv -f -- "$wrapper_tmp" "$bin_dir/nixfile"

desktop_tmp="$applications_dir/.nixfile.desktop.$$.tmp"
sed "s|^Exec=nixfile|Exec=$bin_dir/nixfile|" "$repo_dir/nixfile.desktop" > "$desktop_tmp"
chmod 0644 "$desktop_tmp"
mv -f -- "$desktop_tmp" "$applications_dir/nixfile.desktop"

rm -f -- "$icons_base_dir/scalable/apps/nixfile.svg"
for icon_spec in \
    "512x512:$repo_dir/assets/icon.png" \
    "256x256:$repo_dir/assets/icons/256x256.png" \
    "128x128:$repo_dir/assets/icons/128x128.png" \
    "32x32:$repo_dir/assets/icons/32x32.png"
do
    icon_size="${icon_spec%%:*}"
    icon_src="${icon_spec#*:}"
    if [[ -f "$icon_src" ]]; then
        icon_dir="$icons_base_dir/$icon_size/apps"
        mkdir -p -- "$icon_dir"
        icon_tmp="$icon_dir/.nixfile.png.$$.tmp"
        cp -- "$icon_src" "$icon_tmp"
        chmod 0644 "$icon_tmp"
        mv -f -- "$icon_tmp" "$icon_dir/nixfile.png"
    fi
done

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$icons_base_dir" >/dev/null 2>&1 || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$applications_dir" >/dev/null 2>&1 || true
fi

systemd_user_dir="$user_home/.config/systemd/user"
mkdir -p -- "$systemd_user_dir"
service_tmp="$systemd_user_dir/.nixfile-daemon.service.$$.tmp"
cat > "$service_tmp" <<EOF
[Unit]
Description=Nixfile background daemon (instant window launch)
PartOf=graphical-session.target
After=graphical-session.target

[Service]
Type=simple
ExecStart=$bin_dir/nixfile --daemon
Restart=on-failure
RestartSec=2

[Install]
WantedBy=graphical-session.target
EOF
chmod 0644 "$service_tmp"
mv -f -- "$service_tmp" "$systemd_user_dir/nixfile-daemon.service"

if command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload >/dev/null 2>&1 || true
    systemctl --user enable --now nixfile-daemon.service >/dev/null 2>&1 || true
    systemctl --user restart nixfile-daemon.service >/dev/null 2>&1 || true
fi

echo "Nixfile instalado en $bin_dir/nixfile"
echo "Entrada desktop instalada en $applications_dir/nixfile.desktop"
echo "Iconos instalados en $icons_base_dir/*/apps/nixfile.png"
echo "Servicio daemon activo: nixfile-daemon.service"
