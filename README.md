<p align="center">
  <img src="assets/nixfile-banner.png" alt="Nixfile" width="100%" />
</p>

<h1 align="center">Nixfile</h1>

<p align="center">
  <strong>Gestor de archivos y selector del sistema 2-en-1 escrito en Rust + GTK4 + CSS, diseñado para NixOS + Hyprland + Caelestia.</strong>
</p>

> **Nota sobre el desarrollo:** Este proyecto fue **desarrollado íntegramente con inteligencia artificial**, dirigido, probado e iterado por mí en vivo mediante agentes de IA (`agy` y `codex` coordinados en [Relay](https://github.com/dey-y/Relay)).

---

## ¿Por qué existe este proyecto?

En escritorios Linux con Wayland y compositores dinámicos como Hyprland, usar gestores tradicionales (Thunar, Dolphin, Nemo o Nautilus) arrastra dos problemas muy concretos:

1. **Rigidez visual y falta de integración real:** los gestores clásicos dependen de frameworks pesados o temas rígidos que rompen la estética translúcida/dinámica del escritorio y no reaccionan en vivo cuando cambias de wallpaper o paleta (por ejemplo con Caelestia).
2. **Experiencia rota entre gestor y selector del sistema:** aunque cambies tu gestor de archivos, al pulsar *Abrir* o *Guardar* desde el navegador, Discord, Obsidian u otras aplicaciones aparece un diálogo completamente distinto a través de `xdg-desktop-portal`.

**Nixfile** nace para resolver ambos problemas con un único binario ligero y nativo en Rust + GTK4, inspirado en la filosofía de fluidez de [Rustyfiles](https://rustyfiles.com/): **la interfaz nunca debe bloquearse esperando al disco**, todo el aspecto debe poder personalizarse mediante CSS y la misma aplicación debe servir tanto para navegar tus archivos a diario como para elegir o guardar archivos desde cualquier programa del sistema.

---

## Características principales

- **Verdadero 2-en-1 (Gestor + Selector de sistema):** soporta modo gestor y modos de selección (`--pick-file`, `--pick-files`, `--pick-dir`, `--save`) pensados para integrarse con `xdg-desktop-portal-termfilechooser` mediante `scripts/portal-wrapper.sh`.
- **Hilo UI siempre libre:** listado de carpetas, operaciones de copia/movimiento/papelera, búsqueda recursiva, generación de miniaturas/carátulas de vídeo e inspección de metadatos corren en hilos worker en Rust puro (`src/core/`), usando vistas virtualizadas (`gtk4::GridView` y `gtk4::ListView`).
- **Estética translúcida con hot-reload de Caelestia:** lee y vigila en vivo `~/.local/state/caelestia/scheme.json` y tu hoja personal `~/.config/nixfile/style.css`, aprovechando el *blur* nativo de Hyprland.
- **Multimedia y vista previa integrados:**
  - Miniaturas asíncronas de imágenes y **carátulas automáticas de vídeos** (`ffmpegthumbnailer`, cacheadas en `~/.cache/nixfile/thumbs/`).
  - **Panel Inspector adaptativo sin marco** (a la derecha o automáticamente debajo de los archivos si la terminal está abierta), redimensionable con animación suave sincronizada con VSync desde su esquina inferior izquierda.
  - **Reproductor embebido de vídeo y audio** (`gtk4::Video` + GStreamer) y **visor de imágenes integrado** (`Espacio` / clic).
- **Terminal embebida interactiva (`VTE4`, `F4`):** abre tu shell real de login (p. ej. `fish`) dentro del propio explorador con paleta ANSI sincronizada con Caelestia, botón `cd aquí` y acceso rápido a Kitty externo.
- **Búsqueda rápida local y global:** filtro instantáneo en la carpeta actual (`Aquí`) o búsqueda recursiva BFS cancelable en `Subcarpetas` y `Todo ~` (`Ctrl+Shift+F`), con salto directo a la carpeta contenedora (*«Ir a su carpeta»*).
- **Barra lateral compacta:** favoritos XDG, **carpetas ancladas persistentes** (`~/.config/nixfile/pinned.json`, por clic derecho o Drag & Drop) y unidades montadas reales (`Raíz` `/` + dispositivos montados) con barra de espacio ocupado/libre (`statvfs`).
- **Iconografía redondeada unificada:** iconos vectoriales estilo outline redondeado rasterizados a **2× HiDPI** y teñidos automáticamente con tu paleta.

---

## Arquitectura

```text
src/
├── main.rs               # Parseo CLI (clap) + arranque de la aplicación GTK4
├── core/                 # Rust puro sin dependencia de GTK (testeable sin display)
│   ├── cli.rs            # Modos CLI (Manager / PickFile / PickFiles / PickDir / Save)
│   ├── fs_ops.rs         # Worker asíncrono (listado, transferencias, papelera, búsqueda BFS, shell real)
│   ├── places.rs         # Favoritos XDG, discos reales (statvfs) y carpetas ancladas (pinned.json)
│   ├── icons.rs          # Generador SVG de iconos redondeados HiDPI + tema simbólico
│   ├── preview.rs        # Worker de inspección, carátulas de vídeo e interpolador VSync
│   └── theme.rs          # Lector y watcher notify de Caelestia scheme.json + style.css
└── ui/                   # Capa GTK4 + CSS (sin E/S bloqueante)
    ├── window.rs         # Ventana principal, cabecera, barra de acciones, atajos y layout adaptativo
    ├── sidebar.rs        # Barra lateral (lugares, anclados, discos con barra de espacio, DnD)
    ├── file_view.rs      # GridView (S/M/L) + ListView virtualizados, Drag & Drop y menú contextual
    ├── media.rs          # Worker de miniaturas/previews y caché HiDPI de iconos
    ├── preview_panel.rs  # Inspector adaptativo + reproductor gtk4::Video + redimensionado VSync
    ├── image_viewer.rs   # Visor de imágenes integrado
    ├── terminal_panel.rs # Terminal embebida interactiva (vte4)
    ├── picker_bar.rs     # Barra inferior exclusiva del Modo Selector
    └── default.css       # Hoja de estilos base translúcida
```

---

## Atajos de teclado principales

| Atajo | Acción |
| :--- | :--- |
| `Ctrl+L` | Editar ruta manualmente |
| `Ctrl+F` / `/` | Buscar / filtrar en la cabecera (`Aquí` / `Subcarpetas` / `Todo ~`) |
| `Ctrl+Shift+F` | Búsqueda global directa en `Todo ~` |
| `Ctrl+H` | Mostrar / ocultar archivos ocultos |
| `Ctrl+I` | Mostrar / ocultar panel Inspector |
| `F4` | Abrir / cerrar terminal embebida |
| `Espacio` | Visor integrado (imágenes) o alternar Inspector |
| `Ctrl+rueda` | Cambiar tamaño de cuadrícula (`S` / `M` / `L`) |
| `Ctrl+R` / `F5` | Recargar carpeta, miniaturas y barra lateral |
| `Alt+←` / `Alt+→` / `Alt+↑` | Atrás / Adelante / Subir carpeta |
| `F2` / `Supr` / `Ctrl+Shift+N` | Renombrar / Papelera / Nueva carpeta |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` | Copiar / Cortar / Pegar (`text/uri-list`) |

---

## Instalación y desarrollo (NixOS)

### Probar en desarrollo

```bash
nix develop -c cargo test
nix develop -c cargo clippy --all-targets -- -D warnings
nix develop -c cargo run -- ~
```

### Instalar localmente (incluye lanzador `.desktop`)

```bash
./scripts/install-local.sh
```

Compila en `--release` e instala el binario en `~/.local/lib/nixfile/nixfile.bin`, el wrapper con el entorno multimedia/GTK4 en `~/.local/bin/nixfile` y la entrada de escritorio en `~/.local/share/applications/nixfile.desktop` (disponible directamente desde tu lanzador de aplicaciones).

---

## Modos CLI

```bash
# Modo gestor
nixfile [ruta]

# Modo selector (compatible con xdg-desktop-portal-termfilechooser)
nixfile --pick-file --out /tmp/choice
nixfile --pick-files --out /tmp/choice
nixfile --pick-dir --out /tmp/choice
nixfile --save archivo.txt --out /tmp/choice --start-dir ~/Descargas
```

## Personalización visual

Nixfile aplica en caliente la paleta de `~/.local/state/caelestia/scheme.json` y carga encima cualquier regla personalizada que añadas en `~/.config/nixfile/style.css`.

## Licencia

MIT
