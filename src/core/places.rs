use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceKind {
    Favorite,
    Drive,
    Pinned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskUsage {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

impl DiskUsage {
    pub fn used_ratio(&self) -> f64 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (self.used_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0)
    }

    pub fn format_usage_compact(&self) -> String {
        format!(
            "{} / {}",
            format_bytes_compact(self.used_bytes),
            format_bytes_compact(self.total_bytes)
        )
    }

    pub fn format_tooltip(&self) -> String {
        format!(
            "{} usados · {} libres de {}",
            format_bytes_compact(self.used_bytes),
            format_bytes_compact(self.available_bytes),
            format_bytes_compact(self.total_bytes)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub label: String,
    pub path: PathBuf,
    pub icon: &'static str,
    pub kind: PlaceKind,
    pub disk_usage: Option<DiskUsage>,
}

pub fn list_places() -> Vec<Place> {
    let mut places = Vec::new();
    let mut seen = HashSet::new();

    if let Some(home) = dirs::home_dir() {
        push_place(
            &mut places,
            &mut seen,
            Place {
                label: "Inicio".to_string(),
                path: home.clone(),
                icon: "user-home",
                kind: PlaceKind::Favorite,
                disk_usage: None,
            },
        );

        // Keep the first existing language variant and deduplicate paths (for
        // example, Descargas and Downloads can point to the same directory).
        for (labels, relative_paths, icon) in [
            (&["Workspace"][..], &["Workspace"][..], "folder-development"),
            (
                &["Descargas", "Downloads"][..],
                &["Descargas", "Downloads"][..],
                "folder-download",
            ),
            (
                &["Documentos", "Documents"][..],
                &["Documentos", "Documents"][..],
                "folder-documents",
            ),
            (
                &["Imágenes", "Pictures"][..],
                &["Imágenes", "Pictures"][..],
                "folder-pictures",
            ),
            (
                &["Escritorio", "Desktop"][..],
                &["Escritorio", "Desktop"][..],
                "user-desktop",
            ),
            (
                &["Música", "Music"][..],
                &["Música", "Music"][..],
                "folder-music",
            ),
            (
                &["Vídeos", "Videos"][..],
                &["Vídeos", "Videos"][..],
                "folder-videos",
            ),
        ] {
            for (label, relative_path) in labels.iter().zip(relative_paths.iter()) {
                let path = home.join(relative_path);
                if path.is_dir() {
                    push_place(
                        &mut places,
                        &mut seen,
                        Place {
                            label: (*label).to_string(),
                            path,
                            icon,
                            kind: PlaceKind::Favorite,
                            disk_usage: None,
                        },
                    );
                    break;
                }
            }
        }

        // Honour user-dir overrides from XDG (user-dirs.dirs), including
        // setups where a directory is outside $HOME.
        for (label, path, icon) in [
            ("Descargas", dirs::download_dir(), "folder-download"),
            ("Documentos", dirs::document_dir(), "folder-documents"),
            ("Imágenes", dirs::picture_dir(), "folder-pictures"),
            ("Escritorio", dirs::desktop_dir(), "user-desktop"),
            ("Música", dirs::audio_dir(), "folder-music"),
            ("Vídeos", dirs::video_dir(), "folder-videos"),
        ] {
            if let Some(path) = path
                && path.is_dir()
            {
                push_place(
                    &mut places,
                    &mut seen,
                    Place {
                        label: label.to_string(),
                        path,
                        icon,
                        kind: PlaceKind::Favorite,
                        disk_usage: None,
                    },
                );
            }
        }

        let run_media = PathBuf::from("/run/media").join(current_user(&home));
        add_mount_children(&run_media, &mut places, &mut seen);
    }

    // The local filesystem is always a useful Drive, even when no removable
    // device is connected.  It is inserted before optional mounts so the
    // sidebar's DISKOS section has a stable first entry.
    push_place(
        &mut places,
        &mut seen,
        Place {
            label: "Raíz".to_string(),
            path: PathBuf::from("/"),
            icon: "drive-harddisk",
            kind: PlaceKind::Drive,
            disk_usage: None,
        },
    );

    add_mount_children(Path::new("/mnt"), &mut places, &mut seen);
    add_pinned_places(&mut places, &mut seen);

    places
}

/// Pins a real directory in the user's Nixfile configuration.
///
/// The returned boolean is `true` only when a new path was persisted; pinning
/// a path that is already present is an idempotent no-op.
pub fn pin_folder(path: &Path) -> Result<bool, String> {
    let config_path = pinned_config_path()
        .ok_or_else(|| "No se pudo determinar la ruta de configuración de Nixfile".to_string())?;
    pin_folder_at(&config_path, path)
}

/// Removes a pinned directory. Missing paths are still removable so stale
/// entries can be cleaned after a folder has been deleted or moved.
pub fn unpin_folder(path: &Path) -> Result<bool, String> {
    let config_path = pinned_config_path()
        .ok_or_else(|| "No se pudo determinar la ruta de configuración de Nixfile".to_string())?;
    unpin_folder_at(&config_path, path)
}

/// Returns whether a path is present in the persisted pinned-folder list.
/// Invalid or unreadable configuration is treated as an empty list for this
/// predicate so sidebar rendering never fails because of optional state.
pub fn is_pinned_folder(path: &Path) -> bool {
    let Some(config_path) = pinned_config_path() else {
        return false;
    };
    is_pinned_folder_at(&config_path, path)
}

/// Loads the JSON array used by the pinned-folder store. Missing files mean an
/// empty store; malformed files are reported so mutation callers can avoid
/// overwriting user data they cannot parse.
pub fn load_pinned_from(path: &Path) -> Result<Vec<PathBuf>, String> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "No se pudieron leer las carpetas ancladas en {}: {error}",
                path.display()
            ));
        }
    };

    let paths = serde_json::from_slice::<Vec<PathBuf>>(&raw).map_err(|error| {
        format!(
            "JSON de carpetas ancladas inválido en {}: {error}",
            path.display()
        )
    })?;
    Ok(deduplicate_paths(paths))
}

/// Atomically writes the pinned-folder JSON array beside the destination and
/// renames it into place. A temporary file is never left behind on failure.
pub fn save_pinned_to(path: &Path, paths: &[PathBuf]) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "No se pudo crear la configuración de carpetas ancladas en {}: {error}",
            parent.display()
        )
    })?;

    let paths = deduplicate_paths(paths.iter().cloned());
    let data = serde_json::to_vec_pretty(&paths)
        .map_err(|error| format!("No se pudieron serializar las carpetas ancladas: {error}"))?;
    let temporary_path = atomic_temporary_path(path);

    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary_path)
            .map_err(|error| {
                format!(
                    "No se pudo crear el temporal de carpetas ancladas {}: {error}",
                    temporary_path.display()
                )
            })?;
        file.write_all(&data).map_err(|error| {
            format!(
                "No se pudo escribir el temporal de carpetas ancladas {}: {error}",
                temporary_path.display()
            )
        })?;
        file.sync_all().map_err(|error| {
            format!(
                "No se pudo sincronizar el temporal de carpetas ancladas {}: {error}",
                temporary_path.display()
            )
        })?;
        fs::rename(&temporary_path, path).map_err(|error| {
            format!(
                "No se pudo activar la configuración de carpetas ancladas {}: {error}",
                path.display()
            )
        })
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    result
}

fn pinned_config_path() -> Option<PathBuf> {
    dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .map(|base| base.join("nixfile").join("pinned.json"))
}

fn pin_folder_at(config_path: &Path, path: &Path) -> Result<bool, String> {
    if !path.is_dir() {
        return Err(format!("La carpeta a anclar no existe: {}", path.display()));
    }
    let path = fs::canonicalize(path).map_err(|error| {
        format!(
            "No se pudo resolver la carpeta a anclar {}: {error}",
            path.display()
        )
    })?;
    let mut pinned = load_pinned_from(config_path)?;
    if pinned.iter().any(|entry| normalize_path(entry) == path) {
        return Ok(false);
    }
    pinned.push(path);
    save_pinned_to(config_path, &pinned)?;
    Ok(true)
}

fn unpin_folder_at(config_path: &Path, path: &Path) -> Result<bool, String> {
    let target = normalize_path(path);
    let pinned = load_pinned_from(config_path)?;
    let mut remaining = Vec::with_capacity(pinned.len());
    let mut removed = false;
    for entry in pinned {
        if normalize_path(&entry) == target {
            removed = true;
        } else {
            remaining.push(entry);
        }
    }
    if !removed {
        return Ok(false);
    }
    save_pinned_to(config_path, &remaining)?;
    Ok(true)
}

fn is_pinned_folder_at(config_path: &Path, path: &Path) -> bool {
    let target = normalize_path(path);
    load_pinned_from(config_path)
        .unwrap_or_default()
        .into_iter()
        .any(|entry| normalize_path(&entry) == target)
}

fn deduplicate_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for path in paths {
        let normalized = normalize_path(&path);
        if seen.insert(normalized.clone()) {
            unique.push(normalized);
        }
    }
    unique
}

fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(path) = fs::canonicalize(path) {
        return path;
    }
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn atomic_temporary_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("pinned.json");
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), timestamp))
}

pub fn disk_usage_for_path(path: &Path) -> Option<DiskUsage> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::mem::MaybeUninit;
        use std::os::unix::ffi::OsStrExt;

        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stats = MaybeUninit::<libc::statvfs>::zeroed();
        // SAFETY: `path` is a NUL-terminated CString and `stats` points to
        // writable, correctly sized storage for libc to fill.
        let result = unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) };
        if result != 0 {
            return None;
        }
        // SAFETY: statvfs returned success, therefore libc initialized stats.
        let stats = unsafe { stats.assume_init() };
        let block_size = if stats.f_frsize > 0 {
            stats.f_frsize as u128
        } else {
            stats.f_bsize as u128
        };
        if block_size == 0 {
            return None;
        }

        let total_bytes = stat_bytes(stats.f_blocks as u128, block_size);
        if total_bytes == 0 {
            return None;
        }
        let available_bytes = stat_bytes(stats.f_bavail as u128, block_size).min(total_bytes);
        Some(DiskUsage {
            total_bytes,
            used_bytes: total_bytes.saturating_sub(available_bytes),
            available_bytes,
        })
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[cfg(unix)]
fn stat_bytes(blocks: u128, block_size: u128) -> u64 {
    blocks.saturating_mul(block_size).min(u64::MAX as u128) as u64
}

fn format_bytes_compact(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }

    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn current_user(home: &Path) -> String {
    std::env::var("USER")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            home.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "unknown".to_string())
}

fn add_mount_children(root: &Path, places: &mut Vec<Place>, seen: &mut HashSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };

    let mut children = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && is_active_mount(path, root))
        .collect::<Vec<_>>();
    children.sort_by_key(|path| path.to_string_lossy().to_lowercase());

    for path in children {
        let label = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Disco".to_string());
        push_place(
            places,
            seen,
            Place {
                label,
                path,
                icon: "drive-harddisk",
                kind: PlaceKind::Drive,
                disk_usage: None,
            },
        );
    }
}

fn add_pinned_places(places: &mut Vec<Place>, seen: &mut HashSet<PathBuf>) {
    let Some(config_path) = pinned_config_path() else {
        return;
    };
    add_pinned_places_from(&config_path, places, seen);
}

fn add_pinned_places_from(
    config_path: &Path,
    places: &mut Vec<Place>,
    seen: &mut HashSet<PathBuf>,
) {
    let Ok(paths) = load_pinned_from(config_path) else {
        return;
    };
    for path in paths {
        if !path.is_dir() {
            continue;
        }
        let label = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| path.display().to_string());
        push_place(
            places,
            seen,
            Place {
                label,
                path,
                icon: "folder",
                kind: PlaceKind::Pinned,
                disk_usage: None,
            },
        );
    }
}

fn is_active_mount(path: &Path, parent: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let Ok(metadata) = fs::metadata(path) else {
            return false;
        };
        let Ok(parent_metadata) = fs::metadata(parent) else {
            return false;
        };
        metadata.dev() != parent_metadata.dev()
    }

    #[cfg(not(unix))]
    {
        let _ = (path, parent);
        false
    }
}

fn push_place(places: &mut Vec<Place>, seen: &mut HashSet<PathBuf>, mut place: Place) {
    if !seen.insert(normalize_path(&place.path)) {
        return;
    }
    if place.kind == PlaceKind::Drive {
        place.disk_usage = disk_usage_for_path(&place.path);
    }
    places.push(place);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_home_and_root_without_duplicate_paths() {
        let places = list_places();
        assert!(!places.is_empty());
        assert_eq!(places[0].kind, PlaceKind::Favorite);
        assert_eq!(places[0].label, "Inicio");
        assert!(places[0].disk_usage.is_none());

        let root = places
            .iter()
            .find(|place| place.path == Path::new("/"))
            .expect("la raíz debe aparecer siempre");
        assert_eq!(root.label, "Raíz");
        assert_eq!(root.kind, PlaceKind::Drive);
        assert!(root.disk_usage.is_some());

        let unique = places
            .iter()
            .map(|place| place.path.clone())
            .collect::<HashSet<_>>();
        assert_eq!(unique.len(), places.len());
    }

    #[test]
    fn skips_regular_directories_that_are_not_mounts() {
        let root = std::env::temp_dir().join(format!("nixfile-places-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("datos")).unwrap();
        fs::create_dir_all(root.join("usb")).unwrap();
        let mut places = Vec::new();
        let mut seen = HashSet::new();
        add_mount_children(&root, &mut places, &mut seen);
        assert!(places.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn formats_disk_usage_and_clamps_ratio() {
        let usage = DiskUsage {
            total_bytes: 500 * 1024 * 1024 * 1024,
            used_bytes: 1204 * 1024 * 1024 * 1024 / 10,
            available_bytes: 3796 * 1024 * 1024 * 1024 / 10,
        };
        assert!((usage.used_ratio() - 0.2408).abs() < 0.0001);
        assert_eq!(usage.format_usage_compact(), "120.4 GB / 500.0 GB");
        assert_eq!(
            usage.format_tooltip(),
            "120.4 GB usados · 379.6 GB libres de 500.0 GB"
        );

        let zero = DiskUsage {
            total_bytes: 0,
            used_bytes: 20,
            available_bytes: 0,
        };
        assert_eq!(zero.used_ratio(), 0.0);
    }

    #[test]
    fn reads_statvfs_for_existing_path() {
        let usage = disk_usage_for_path(Path::new("/"));
        assert!(usage.is_some());
        let usage = usage.unwrap();
        assert!(usage.total_bytes >= usage.used_bytes);
        assert_eq!(usage.total_bytes, usage.used_bytes + usage.available_bytes);
    }

    #[test]
    fn saves_and_loads_deduplicated_pinned_paths_atomically() {
        let root = std::env::temp_dir().join(format!("nixfile-pinned-json-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("nixfile")).unwrap();
        let first = root.join("first");
        let second = root.join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let config = root.join("nixfile/pinned.json");

        save_pinned_to(&config, &[first.clone(), first.clone(), second.clone()]).unwrap();
        let loaded = load_pinned_from(&config).unwrap();
        assert_eq!(
            loaded,
            vec![
                fs::canonicalize(first).unwrap(),
                fs::canonicalize(second).unwrap()
            ]
        );
        assert!(fs::read_to_string(&config).unwrap().starts_with('['));
        assert_eq!(
            fs::read_dir(root.join("nixfile"))
                .unwrap()
                .filter_map(Result::ok)
                .count(),
            1
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pins_unpins_and_checks_real_directories() {
        let root = std::env::temp_dir().join(format!("nixfile-pinned-ops-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let folder = root.join("folder");
        fs::create_dir(&folder).unwrap();
        let config = root.join("pinned.json");

        assert!(pin_folder_at(&config, &folder).unwrap());
        assert!(!pin_folder_at(&config, &folder).unwrap());
        assert!(is_pinned_folder_at(&config, &folder));
        assert!(unpin_folder_at(&config, &folder).unwrap());
        assert!(!unpin_folder_at(&config, &folder).unwrap());
        assert!(!is_pinned_folder_at(&config, &folder));
        assert!(pin_folder_at(&config, &root.join("missing")).is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn adds_only_existing_pinned_directories_without_duplicates() {
        let root = std::env::temp_dir().join(format!("nixfile-pinned-list-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let folder = root.join("project");
        fs::create_dir(&folder).unwrap();
        let config = root.join("pinned.json");
        save_pinned_to(
            &config,
            &[folder.clone(), folder.clone(), root.join("removed")],
        )
        .unwrap();

        let mut places = Vec::new();
        let mut seen = HashSet::new();
        add_pinned_places_from(&config, &mut places, &mut seen);
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].label, "project");
        assert_eq!(places[0].kind, PlaceKind::Pinned);

        fs::remove_dir_all(root).unwrap();
    }
}
