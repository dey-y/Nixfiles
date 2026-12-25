# Nixfile

Gestor de archivos y selector del sistema **2-en-1** en **Rust + GTK4 + CSS** para NixOS + Hyprland + Caelestia.

## Desarrollo en NixOS

```bash
nix develop -c cargo test
nix develop -c cargo run -- ~
```

## Modos CLI

```bash
# Modo gestor
nixfile [ruta]

# Modo selector (para xdg-desktop-portal-termfilechooser)
nixfile --pick-file --out /tmp/choice
nixfile --pick-files --out /tmp/choice
nixfile --pick-dir --out /tmp/choice
nixfile --save archivo.txt --out /tmp/choice --start-dir ~/Descargas
```

## Personalización visual

Nixfile lee automáticamente `~/.local/state/caelestia/scheme.json` y aplica encima tu hoja de estilos personal en `~/.config/nixfile/style.css` si existe.
