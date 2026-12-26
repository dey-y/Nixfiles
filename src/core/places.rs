use notify::{RecursiveMode, Watcher};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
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
    pub block_device: Option<PathBuf>,
    pub is_mounted: bool,
    pub total_bytes: Option<u64>,
}

impl Place {
    pub fn folder(label: String, path: PathBuf, icon: &'static str, kind: PlaceKind) -> Self {
        Self {
            label,
            path,
            icon,
            kind,
            disk_usage: None,
            block_device: None,
            is_mounted: true,
            total_bytes: None,
        }
    }
}

pub fn list_places() -> Vec<Place> {
    let mut places = Vec::new();
    let mut seen = HashSet::new();

    if let Some(home) = dirs::home_dir() {
        push_place(
            &mut places,
            &mut seen,
            Place::folder(
                "Inicio".to_string(),
                home.clone(),
                "user-home",
                PlaceKind::Favorite,
            ),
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
                        Place::folder(
                            (*label).to_string(),
                            path,
                            icon,
                            PlaceKind::Favorite,
                        ),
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
                    Place::folder(label.to_string(), path, icon, PlaceKind::Favorite),
                );
            }
        }
    }

    // The local filesystem is always a useful Drive, even when no removable
    // device is connected.  It is inserted before optional mounts so the
    // sidebar's DISCOS section has a stable first entry.
    push_place(
        &mut places,
        &mut seen,
        Place::folder(
            "Raíz".to_string(),
            PathBuf::from("/"),
            "drive-harddisk",
            PlaceKind::Drive,
        ),
    );

    // Removable / hotplug USB drives (both mounted and unmounted) come from
    // `lsblk` first so mounted USBs keep their `block_device` for clean eject.
    add_removable_block_devices(&mut places, &mut seen);

    if let Some(home) = dirs::home_dir() {
        let run_media = PathBuf::from("/run/media").join(current_user(&home));
        add_mount_children(&run_media, &mut places, &mut seen);
    }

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

#[cfg(test)]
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

pub fn format_bytes_compact(bytes: u64) -> String {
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
            Place::folder(label, path, "drive-harddisk", PlaceKind::Drive),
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
            Place::folder(label, path, "folder", PlaceKind::Pinned),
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
    if place.kind == PlaceKind::Drive && place.is_mounted {
        place.disk_usage = disk_usage_for_path(&place.path);
    }
    places.push(place);
}

#[derive(Debug, Deserialize)]
struct LsblkOutput {
    #[serde(default)]
    blockdevices: Vec<LsblkDevice>,
}

#[derive(Debug, Deserialize)]
struct LsblkDevice {
    name: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(rename = "type", default)]
    dev_type: Option<String>,
    #[serde(default)]
    fstype: Option<String>,
    #[serde(default)]
    rm: bool,
    #[serde(default)]
    hotplug: bool,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    mountpoint: Option<String>,
    #[serde(default)]
    children: Vec<LsblkDevice>,
}

fn add_removable_block_devices(places: &mut Vec<Place>, seen: &mut HashSet<PathBuf>) {
    let Ok(output) = Command::new("lsblk")
        .args([
            "-J",
            "-b",
            "-o",
            "NAME,PATH,SIZE,TYPE,FSTYPE,RM,HOTPLUG,LABEL,MOUNTPOINT",
        ])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    for place in parse_lsblk_removable(&raw) {
        push_place(places, seen, place);
    }
}

fn parse_lsblk_removable(raw_json: &str) -> Vec<Place> {
    let Ok(parsed) = serde_json::from_str::<LsblkOutput>(raw_json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dev in &parsed.blockdevices {
        collect_removable_device(dev, dev.rm || dev.hotplug, &mut out);
    }
    out
}

fn collect_removable_device(dev: &LsblkDevice, parent_removable: bool, out: &mut Vec<Place>) {
    let is_removable = parent_removable || dev.rm || dev.hotplug;
    if !dev.children.is_empty() {
        for child in &dev.children {
            collect_removable_device(child, is_removable, out);
        }
        return;
    }

    if !is_removable {
        return;
    }
    let Some(fstype) = dev.fstype.as_deref() else {
        return;
    };
    if fstype.is_empty() || fstype.eq_ignore_ascii_case("swap") {
        return;
    }
    if matches!(dev.dev_type.as_deref(), Some("loop" | "rom")) {
        return;
    }

    let dev_path = dev
        .path
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/dev/{}", dev.name)));
    let mountpoint = dev
        .mountpoint
        .as_deref()
        .filter(|m| !m.trim().is_empty())
        .map(PathBuf::from);
    let is_mounted = mountpoint.is_some();

    let label = dev
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            mountpoint
                .as_ref()
                .and_then(|m| m.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| match dev.size {
            Some(bytes) if bytes > 0 => format!("USB ({})", format_bytes_compact(bytes)),
            _ => dev.name.clone(),
        });

    out.push(Place {
        label,
        path: mountpoint.unwrap_or_else(|| dev_path.clone()),
        icon: "drive-removable-media",
        kind: PlaceKind::Drive,
        disk_usage: None,
        block_device: Some(dev_path),
        is_mounted,
        total_bytes: dev.size,
    });
}

pub fn mount_block_device(device: &Path) -> Result<PathBuf, String> {
    let output = Command::new("udisksctl")
        .args(["mount", "-b"])
        .arg(device)
        .arg("--no-user-interaction")
        .output()
        .map_err(|err| format!("No se pudo ejecutar udisksctl: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("No se pudo montar {}", device.display())
        } else {
            stderr
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    if let Some(path) = parse_udisksctl_mount_output(&stdout) {
        return Ok(path);
    }

    // Fallback: query lsblk for the newly mounted device path.
    if let Ok(lsblk) = Command::new("lsblk")
        .args(["-no", "MOUNTPOINT"])
        .arg(device)
        .output()
        && lsblk.status.success()
    {
        let mp = String::from_utf8_lossy(&lsblk.stdout).trim().to_string();
        if !mp.is_empty() {
            return Ok(PathBuf::from(mp));
        }
    }

    Err(format!(
        "Dispositivo {} montado, pero no se pudo determinar el punto de montaje",
        device.display()
    ))
}

pub fn unmount_block_device(device: &Path) -> Result<String, String> {
    let output = Command::new("udisksctl")
        .args(["unmount", "-b"])
        .arg(device)
        .arg("--no-user-interaction")
        .output()
        .map_err(|err| format!("No se pudo ejecutar udisksctl: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("No se pudo desmontar {}", device.display())
        } else {
            stderr
        });
    }

    Ok(format!("Dispositivo desmontado: {}", device.display()))
}

fn parse_udisksctl_mount_output(stdout: &str) -> Option<PathBuf> {
    let line = stdout.lines().find(|l| !l.trim().is_empty())?.trim();
    let (_, rest) = line.split_once(" at ")?;
    let trimmed = rest.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// Watches Linux mount table changes (`/proc/self/mountinfo`) via `poll(2)`
/// (`POLLPRI | POLLERR`) AND `/dev/disk/by-uuid` via `notify` so both
/// unmounted USB hotplugs and mount/unmount events wake the UI immediately
/// with 0% idle CPU.
pub struct MountWatcher {
    changed: Arc<AtomicBool>,
    stop_write_fd: Option<libc::c_int>,
    handle: Option<JoinHandle<()>>,
    _disk_watcher: Option<notify::RecommendedWatcher>,
}

impl MountWatcher {
    pub fn spawn_with_notifier(on_change: Arc<dyn Fn() + Send + Sync>) -> Self {
        let changed = Arc::new(AtomicBool::new(false));
        let disk_watcher = spawn_disk_hotplug_watcher(changed.clone(), on_change.clone());

        #[cfg(target_os = "linux")]
        {
            use std::os::unix::io::AsRawFd;

            let Ok(mut mountinfo) = File::open("/proc/self/mountinfo") else {
                return Self {
                    changed,
                    stop_write_fd: None,
                    handle: None,
                    _disk_watcher: disk_watcher,
                };
            };

            let mut pipe_fds = [0 as libc::c_int; 2];
            if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
                return Self {
                    changed,
                    stop_write_fd: None,
                    handle: None,
                    _disk_watcher: disk_watcher,
                };
            }
            let read_fd = pipe_fds[0];
            let write_fd = pipe_fds[1];

            let changed_worker = changed.clone();
            let handle = thread::Builder::new()
                .name("nixfile-mounts".to_string())
                .spawn(move || {
                    let mut buf = Vec::with_capacity(4096);
                    let _ = mountinfo.read_to_end(&mut buf);
                    let mount_fd = mountinfo.as_raw_fd();

                    loop {
                        let mut fds = [
                            libc::pollfd {
                                fd: mount_fd,
                                events: libc::POLLPRI | libc::POLLERR,
                                revents: 0,
                            },
                            libc::pollfd {
                                fd: read_fd,
                                events: libc::POLLIN,
                                revents: 0,
                            },
                        ];

                        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                        if rc < 0 {
                            if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                                continue;
                            }
                            break;
                        }

                        if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                            break;
                        }

                        if fds[0].revents & (libc::POLLPRI | libc::POLLERR) != 0 {
                            buf.clear();
                            if mountinfo.seek(SeekFrom::Start(0)).is_ok() {
                                let _ = mountinfo.read_to_end(&mut buf);
                            }
                            changed_worker.store(true, Ordering::Release);
                            on_change();
                        }
                    }

                    unsafe {
                        libc::close(read_fd);
                    }
                })
                .ok();

            if handle.is_none() {
                unsafe {
                    libc::close(read_fd);
                    libc::close(write_fd);
                }
                return Self {
                    changed,
                    stop_write_fd: None,
                    handle: None,
                    _disk_watcher: disk_watcher,
                };
            }

            Self {
                changed,
                stop_write_fd: Some(write_fd),
                handle,
                _disk_watcher: disk_watcher,
            }
        }

        #[cfg(not(target_os = "linux"))]
        {
            let _ = on_change;
            Self {
                changed,
                stop_write_fd: None,
                handle: None,
                _disk_watcher: disk_watcher,
            }
        }
    }

    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

fn spawn_disk_hotplug_watcher(
    changed: Arc<AtomicBool>,
    on_change: Arc<dyn Fn() + Send + Sync>,
) -> Option<notify::RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            changed.store(true, Ordering::Release);
            on_change();
        }
    })
    .ok()?;

    let mut watched_any = false;
    for dir in ["/dev/disk/by-uuid", "/dev/disk/by-id"] {
        let path = Path::new(dir);
        if path.is_dir() && watcher.watch(path, RecursiveMode::NonRecursive).is_ok() {
            watched_any = true;
        }
    }
    watched_any.then_some(watcher)
}

impl Drop for MountWatcher {
    fn drop(&mut self) {
        if let Some(fd) = self.stop_write_fd.take() {
            let byte: u8 = 1;
            unsafe {
                let _ = libc::write(fd, (&byte as *const u8).cast(), 1);
                libc::close(fd);
            }
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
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

    #[test]
    fn mount_watcher_spawns_and_shuts_down_cleanly() {
        let watcher = MountWatcher::spawn_with_notifier(Arc::new(|| {}));
        assert!(!watcher.take_changed());
        drop(watcher);
    }

    #[test]
    fn parses_unmounted_and_mounted_removable_usb_from_lsblk_json() {
        let sample = r#"{
            "blockdevices": [
                {
                    "name": "sda",
                    "path": "/dev/sda",
                    "size": 15728640000,
                    "type": "disk",
                    "fstype": null,
                    "rm": true,
                    "hotplug": true,
                    "label": null,
                    "mountpoint": null,
                    "children": [
                        {
                            "name": "sda1",
                            "path": "/dev/sda1",
                            "size": 15727558656,
                            "type": "part",
                            "fstype": "exfat",
                            "rm": true,
                            "hotplug": true,
                            "label": "dey",
                            "mountpoint": null
                        }
                    ]
                },
                {
                    "name": "nvme0n1",
                    "path": "/dev/nvme0n1",
                    "size": 512110190592,
                    "type": "disk",
                    "fstype": null,
                    "rm": false,
                    "hotplug": false,
                    "label": null,
                    "mountpoint": null,
                    "children": [
                        {
                            "name": "nvme0n1p2",
                            "path": "/dev/nvme0n1p2",
                            "size": 511034314752,
                            "type": "part",
                            "fstype": "ext4",
                            "rm": false,
                            "hotplug": false,
                            "label": "root",
                            "mountpoint": "/"
                        }
                    ]
                }
            ]
        }"#;

        let drives = parse_lsblk_removable(sample);
        assert_eq!(drives.len(), 1);
        assert_eq!(drives[0].label, "dey");
        assert_eq!(drives[0].path, PathBuf::from("/dev/sda1"));
        assert_eq!(drives[0].block_device, Some(PathBuf::from("/dev/sda1")));
        assert!(!drives[0].is_mounted);
        assert_eq!(drives[0].total_bytes, Some(15727558656));
    }

    #[test]
    fn parses_udisksctl_mount_output_with_or_without_trailing_dot() {
        assert_eq!(
            parse_udisksctl_mount_output("Mounted /dev/sda1 at /run/media/dey/dey.\n"),
            Some(PathBuf::from("/run/media/dey/dey"))
        );
        assert_eq!(
            parse_udisksctl_mount_output("Mounted /dev/sdb1 at /run/media/dey/MI USB"),
            Some(PathBuf::from("/run/media/dey/MI USB"))
        );
    }
}
