# Nixfile — Reglas locales del repositorio

La documentación viva (arquitectura, roadmap, ADRs y estado actual) vive **únicamente** en el vault (SSOT):
`/home/dey/Workspace/MyVault/01_Proyectos/Nixfile/`

No crear carpetas `docs/`, planes ni diarios paralelos dentro de este repositorio.

## Reglas de arquitectura y colaboración (Modo Equipo en Relay)
1. **Separación estricta `core/` vs `ui/`:**
   - `src/core/` es **Rust puro sin dependencia de `gtk4`** y debe poder probarse con `cargo test` sin display Wayland/X11.
   - `src/ui/` contiene únicamente la capa **GTK4 + CSS** y nunca ejecuta E/S bloqueante de disco en el hilo principal.
2. **Principio Rustyfiles (hilo UI nunca bloqueado):**
   - Listado de carpetas, miniaturas, búsquedas y operaciones de archivo corren siempre en hilos worker fuera del loop principal de GTK4.
   - Usar modelos virtualizados (`gio::ListStore` + `gtk4::ListView` / `GridView`) para listar archivos.
3. **Contrato 2-en-1:**
   - Respetar los flags CLI de `src/core/cli.rs` (`--pick-file`, `--pick-files`, `--pick-dir`, `--save`, `--out`, `--start-dir`) para compatibilidad con `xdg-desktop-portal-termfilechooser`.
4. **Validación mínima antes de cerrar cambios:**
   - `nix develop -c cargo test`
   - `nix develop -c cargo clippy --all-targets`
