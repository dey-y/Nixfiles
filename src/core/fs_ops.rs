use crate::core::archive::{extract_archive_to_folder, list_archive_directory, resolve_archive_path};
use crate::core::batch_rename::execute_batch_rename;
use crate::core::places::{Place, list_places, mount_block_device, unmount_block_device};
use crate::core::undo::{UndoAction, execute_undo};
use std::cmp::Ordering;
use std::collections::{HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_hidden: bool,
    pub size_bytes: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortField {
    #[default]
    Name,
    Size,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMode {
    Copy,
    Move,
}

#[derive(Debug, Clone)]
pub enum FsRequest {
    ListDir {
        request_id: u64,
        dir: PathBuf,
        show_hidden: bool,
        sort_field: SortField,
        sort_order: SortOrder,
    },
    Search {
        request_id: u64,
        root: PathBuf,
        query: String,
        show_hidden: bool,
        max_results: usize,
    },
    Transfer {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        mode: TransferMode,
    },
    Rename {
        from: PathBuf,
        new_name: String,
    },
    BatchRename {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    Undo {
        action: UndoAction,
    },
    ExtractArchive {
        archive: PathBuf,
    },
    CreateDir {
        parent: PathBuf,
        name: String,
    },
    Trash {
        paths: Vec<PathBuf>,
    },
    OpenExternal {
        path: PathBuf,
    },
    OpenTerminal {
        dir: PathBuf,
    },
    ListPlaces,
    MountDevice {
        device: PathBuf,
    },
    UnmountDevice {
        device: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub enum FsResponse {
    DirListed {
        request_id: u64,
        entries: Result<Vec<FileEntry>, String>,
    },
    SearchFinished {
        request_id: u64,
        root: PathBuf,
        query: String,
        entries: Vec<FileEntry>,
        truncated: bool,
    },
    PlacesListed {
        places: Vec<Place>,
    },
    DeviceMounted {
        result: Result<PathBuf, String>,
    },
    DeviceUnmounted {
        result: Result<String, String>,
    },
    OpFinished {
        refresh_dir: Option<PathBuf>,
        result: Result<String, String>,
        undo: Option<UndoAction>,
    },
}

/// Dedicated worker for every potentially slow filesystem operation.
///
/// The UI owns this value and polls `try_recv` from its GTK main loop. The
/// worker thread never touches GTK and is shut down when the last sender drops.
pub struct FsWorker {
    request_tx: Sender<FsRequest>,
    response_rx: Receiver<FsResponse>,
}

impl FsWorker {
    pub fn spawn() -> Self {
        Self::spawn_with_notifier(Arc::new(|| {}))
    }

    pub fn spawn_with_notifier(on_ready: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (request_tx, request_rx) = mpsc::channel::<FsRequest>();
        let (response_tx, response_rx) = mpsc::channel::<FsResponse>();

        thread::Builder::new()
            .name("nixfile-fs-worker".to_string())
            .spawn(move || {
                let mut pending_request = None;
                loop {
                    let request = match pending_request.take() {
                        Some(request) => request,
                        None => match request_rx.recv() {
                            Ok(request) => request,
                            Err(_) => break,
                        },
                    };

                    match handle_request(request, &request_rx) {
                        WorkerOutcome::Response(response) => {
                            if response_tx.send(response).is_err() {
                                break;
                            }
                            on_ready();
                        }
                        WorkerOutcome::Cancelled(next_request) => {
                            pending_request = Some(next_request);
                        }
                        WorkerOutcome::Disconnected => break,
                    }
                }
            })
            .expect("no se pudo iniciar el worker de filesystem");

        Self {
            request_tx,
            response_rx,
        }
    }

    pub fn new() -> Self {
        Self::spawn()
    }

    pub fn send(&self, request: FsRequest) -> Result<(), String> {
        self.request_tx
            .send(request)
            .map_err(|error| format!("worker de filesystem desconectado: {error}"))
    }

    pub fn try_recv(&self) -> Option<FsResponse> {
        self.response_rx.try_recv().ok()
    }
}

impl Default for FsWorker {
    fn default() -> Self {
        Self::new()
    }
}

/// Lee un directorio con la ordenación predeterminada (carpetas primero, por
/// nombre ascendente). Se conserva como helper cómodo para consumidores puros.
pub fn list_directory(dir: &Path, show_hidden: bool) -> Result<Vec<FileEntry>, String> {
    list_directory_impl(dir, show_hidden, SortField::Name, SortOrder::Asc)
}

pub fn list_directory_sorted(
    dir: &Path,
    show_hidden: bool,
    sort_field: SortField,
    sort_order: SortOrder,
) -> Result<Vec<FileEntry>, String> {
    list_directory_impl(dir, show_hidden, sort_field, sort_order)
}

fn list_directory_impl(
    dir: &Path,
    show_hidden: bool,
    sort_field: SortField,
    sort_order: SortOrder,
) -> Result<Vec<FileEntry>, String> {
    if let Some((archive, inner_dir)) = resolve_archive_path(dir) {
        return list_archive_directory(&archive, &inner_dir, show_hidden, sort_field, sort_order);
    }

    let read_dir = fs::read_dir(dir)
        .map_err(|error| format!("No se pudo abrir {}: {error}", dir.display()))?;

    let mut entries = Vec::new();
    for item in read_dir {
        let item = item.map_err(|error| format!("No se pudo leer una entrada: {error}"))?;
        let name = item.file_name().to_string_lossy().into_owned();
        let is_hidden = name.starts_with('.');
        if !show_hidden && is_hidden {
            continue;
        }

        let path = item.path();
        let Some(metadata) = item
            .metadata()
            .or_else(|_| fs::symlink_metadata(&path))
            .ok()
        else {
            continue;
        };
        let is_dir = metadata.is_dir();

        entries.push(FileEntry {
            name,
            path,
            is_dir,
            is_hidden,
            size_bytes: if is_dir { 0 } else { metadata.len() },
            modified: metadata.modified().ok(),
        });
    }

    sort_entries(&mut entries, sort_field, sort_order);

    Ok(entries)
}

pub fn sort_entries(entries: &mut [FileEntry], sort_field: SortField, sort_order: SortOrder) {
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| compare_entries(left, right, sort_field, sort_order))
    });
}

pub fn filter_entries(entries: &[FileEntry], query: &str) -> Vec<FileEntry> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return entries.to_vec();
    }
    entries
        .iter()
        .filter(|entry| entry.name.to_lowercase().contains(&query))
        .cloned()
        .collect()
}

fn compare_entries(
    left: &FileEntry,
    right: &FileEntry,
    sort_field: SortField,
    sort_order: SortOrder,
) -> Ordering {
    let comparison = match sort_field {
        SortField::Name => left
            .name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name)),
        SortField::Size => left
            .size_bytes
            .cmp(&right.size_bytes)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase())),
        SortField::Modified => modified_key(left.modified)
            .cmp(&modified_key(right.modified))
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase())),
    };

    match sort_order {
        SortOrder::Asc => comparison,
        SortOrder::Desc => comparison.reverse(),
    }
}

fn modified_key(value: Option<SystemTime>) -> SystemTime {
    value.unwrap_or(UNIX_EPOCH)
}

#[derive(Debug)]
enum WorkerOutcome {
    Response(FsResponse),
    Cancelled(FsRequest),
    Disconnected,
}

fn handle_request(request: FsRequest, request_rx: &Receiver<FsRequest>) -> WorkerOutcome {
    match request {
        FsRequest::ListDir {
            request_id,
            dir,
            show_hidden,
            sort_field,
            sort_order,
        } => WorkerOutcome::Response(FsResponse::DirListed {
            request_id,
            entries: if sort_field == SortField::Name && sort_order == SortOrder::Asc {
                list_directory(&dir, show_hidden)
            } else {
                list_directory_sorted(&dir, show_hidden, sort_field, sort_order)
            },
        }),
        FsRequest::Search {
            request_id,
            root,
            query,
            show_hidden,
            max_results,
        } => search_paths(
            request_id,
            root,
            query,
            show_hidden,
            max_results,
            request_rx,
        ),
        FsRequest::Transfer {
            sources,
            dest_dir,
            mode,
        } => {
            let (result, undo) = match transfer_paths(&sources, &dest_dir, mode) {
                Ok(targets) => {
                    let msg = format!("{} elemento(s) transferido(s)", targets.len());
                    let undo_action = match mode {
                        TransferMode::Copy => Some(UndoAction::Copy { created: targets }),
                        TransferMode::Move => Some(UndoAction::Move {
                            pairs: sources.into_iter().zip(targets).collect(),
                        }),
                    };
                    (Ok(msg), undo_action)
                }
                Err(err) => (Err(err), None),
            };
            WorkerOutcome::Response(FsResponse::OpFinished {
                refresh_dir: Some(dest_dir),
                result,
                undo,
            })
        }
        FsRequest::Rename { from, new_name } => {
            let refresh_dir = from.parent().map(Path::to_path_buf);
            let (result, undo) = match rename_path(&from, &new_name) {
                Ok(to) => {
                    let msg = format!("Renombrado a {}", to.display());
                    (Ok(msg), Some(UndoAction::Rename { from, to }))
                }
                Err(err) => (Err(err), None),
            };
            WorkerOutcome::Response(FsResponse::OpFinished {
                refresh_dir,
                result,
                undo,
            })
        }
        FsRequest::BatchRename { pairs } => {
            let refresh_dir = pairs
                .first()
                .and_then(|(from, _)| from.parent())
                .map(Path::to_path_buf);
            let (result, undo) = match execute_batch_rename(&pairs) {
                Ok(moved) => {
                    let count = moved.len();
                    let undo_action = if count > 0 {
                        Some(UndoAction::BatchRename { pairs: moved })
                    } else {
                        None
                    };
                    (Ok(format!("{count} elemento(s) renombrados")), undo_action)
                }
                Err(err) => (Err(err), None),
            };
            WorkerOutcome::Response(FsResponse::OpFinished {
                refresh_dir,
                result,
                undo,
            })
        }
        FsRequest::Undo { action } => {
            let refresh_dir = action.refresh_dir();
            let result = execute_undo(&action);
            WorkerOutcome::Response(FsResponse::OpFinished {
                refresh_dir,
                result,
                undo: None,
            })
        }
        FsRequest::ExtractArchive { archive } => {
            let refresh_dir = archive.parent().map(Path::to_path_buf);
            let result = extract_archive_to_folder(&archive)
                .map(|dest| format!("Extraído en {}", dest.display()));
            WorkerOutcome::Response(FsResponse::OpFinished {
                refresh_dir,
                result,
                undo: None,
            })
        }
        FsRequest::CreateDir { parent, name } => {
            let result = create_directory(&parent, &name)
                .map(|path| format!("Carpeta creada: {}", path.display()));
            WorkerOutcome::Response(FsResponse::OpFinished {
                refresh_dir: Some(parent),
                result,
                undo: None,
            })
        }
        FsRequest::Trash { paths } => {
            let refresh_dir = paths
                .first()
                .and_then(|path| path.parent())
                .map(Path::to_path_buf);
            let result = trash_paths(&paths)
                .map(|()| format!("{} elemento(s) enviados a la papelera", paths.len()));
            WorkerOutcome::Response(FsResponse::OpFinished {
                refresh_dir,
                result,
                undo: None,
            })
        }
        FsRequest::OpenExternal { path } => {
            let result = open_external(&path).map(|()| format!("Abriendo {}", path.display()));
            WorkerOutcome::Response(FsResponse::OpFinished {
                refresh_dir: None,
                result,
                undo: None,
            })
        }
        FsRequest::OpenTerminal { dir } => {
            let result =
                open_terminal(&dir).map(|()| format!("Terminal abierta en {}", dir.display()));
            WorkerOutcome::Response(FsResponse::OpFinished {
                refresh_dir: None,
                result,
                undo: None,
            })
        }
        FsRequest::ListPlaces => WorkerOutcome::Response(FsResponse::PlacesListed {
            places: list_places(),
        }),
        FsRequest::MountDevice { device } => WorkerOutcome::Response(FsResponse::DeviceMounted {
            result: mount_block_device(&device),
        }),
        FsRequest::UnmountDevice { device } => {
            WorkerOutcome::Response(FsResponse::DeviceUnmounted {
                result: unmount_block_device(&device),
            })
        }
    }
}

enum SearchPoll {
    Empty,
    Request(FsRequest),
    Disconnected,
}

fn poll_search_request(request_rx: &Receiver<FsRequest>) -> SearchPoll {
    match request_rx.try_recv() {
        Ok(request) => SearchPoll::Request(request),
        Err(mpsc::TryRecvError::Empty) => SearchPoll::Empty,
        Err(mpsc::TryRecvError::Disconnected) => SearchPoll::Disconnected,
    }
}

fn search_paths(
    request_id: u64,
    root: PathBuf,
    query: String,
    show_hidden: bool,
    max_results: usize,
    request_rx: &Receiver<FsRequest>,
) -> WorkerOutcome {
    let response = |entries, truncated| {
        WorkerOutcome::Response(FsResponse::SearchFinished {
            request_id,
            root: root.clone(),
            query: query.clone(),
            entries,
            truncated,
        })
    };

    let normalized_query = query.trim().to_lowercase();
    if normalized_query.is_empty() || max_results == 0 {
        return response(Vec::new(), false);
    }

    let Ok(root_metadata) = fs::symlink_metadata(&root) else {
        return response(Vec::new(), false);
    };
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return response(Vec::new(), false);
    }

    let mut directories = VecDeque::from([root.clone()]);
    let mut matches = Vec::new();

    while let Some(directory) = directories.pop_front() {
        match poll_search_request(request_rx) {
            SearchPoll::Empty => {}
            SearchPoll::Request(request) => return WorkerOutcome::Cancelled(request),
            SearchPoll::Disconnected => return WorkerOutcome::Disconnected,
        }

        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        let mut entries = entries.flatten().collect::<Vec<_>>();
        entries.sort_by(|left, right| {
            let left_name = left.file_name().to_string_lossy().to_lowercase();
            let right_name = right.file_name().to_string_lossy().to_lowercase();
            (search_name_rank(&left_name, &normalized_query), left_name)
                .cmp(&(search_name_rank(&right_name, &normalized_query), right_name))
        });

        for item in entries {
            match poll_search_request(request_rx) {
                SearchPoll::Empty => {}
                SearchPoll::Request(request) => return WorkerOutcome::Cancelled(request),
                SearchPoll::Disconnected => return WorkerOutcome::Disconnected,
            }

            let name = item.file_name().to_string_lossy().into_owned();
            let is_hidden = name.starts_with('.');
            if is_hidden && !show_hidden {
                continue;
            }

            let path = item.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            let is_symlink = metadata.file_type().is_symlink();
            let is_dir = metadata.is_dir() && !is_symlink;
            if is_dir && !show_hidden && is_search_pruned_directory(&name) {
                continue;
            }

            if name.to_lowercase().contains(&normalized_query) {
                matches.push(FileEntry {
                    name,
                    path: path.clone(),
                    is_dir,
                    is_hidden,
                    size_bytes: if is_dir { 0 } else { metadata.len() },
                    modified: metadata.modified().ok(),
                });
                if matches.len() >= max_results {
                    matches.sort_by(|left, right| {
                        compare_search_entries(left, right, &normalized_query)
                    });
                    return response(matches, true);
                }
            }

            if is_dir {
                directories.push_back(path);
            }
        }
    }

    match poll_search_request(request_rx) {
        SearchPoll::Empty => {
            matches.sort_by(|left, right| compare_search_entries(left, right, &normalized_query));
            response(matches, false)
        }
        SearchPoll::Request(request) => WorkerOutcome::Cancelled(request),
        SearchPoll::Disconnected => WorkerOutcome::Disconnected,
    }
}

fn is_search_pruned_directory(name: &str) -> bool {
    matches!(name, ".git" | "node_modules" | "target" | ".cache")
}

fn compare_search_entries(left: &FileEntry, right: &FileEntry, query: &str) -> Ordering {
    search_match_key(left, query).cmp(&search_match_key(right, query))
}

fn search_match_key(entry: &FileEntry, query: &str) -> (u8, u8, String) {
    let name = entry.name.to_lowercase();
    let match_rank = search_name_rank(&name, query);
    let file_rank = if entry.is_dir { 0 } else { 1 };
    (match_rank, file_rank, name)
}

fn search_name_rank(name: &str, query: &str) -> u8 {
    if name == query {
        0
    } else if name.starts_with(query) {
        1
    } else {
        2
    }
}

pub fn transfer_paths(
    sources: &[PathBuf],
    destination: &Path,
    mode: TransferMode,
) -> Result<Vec<PathBuf>, String> {
    if !destination.is_dir() {
        return Err(format!(
            "El destino no es una carpeta: {}",
            destination.display()
        ));
    }

    let mut reserved = HashSet::new();
    let mut targets = Vec::with_capacity(sources.len());

    for source in sources {
        if !source.exists() {
            return Err(format!("La ruta de origen no existe: {}", source.display()));
        }
        let source_name = source.file_name().ok_or_else(|| {
            format!(
                "No se pudo obtener el nombre de origen: {}",
                source.display()
            )
        })?;
        let target = unique_collision_path(
            &destination.join(source_name),
            source,
            &mut reserved,
            mode == TransferMode::Move,
        );

        if source.is_dir() && target.starts_with(source) {
            return Err(format!(
                "No se puede transferir una carpeta dentro de sí misma: {}",
                source.display()
            ));
        }

        match mode {
            TransferMode::Copy => copy_path(source, &target)?,
            TransferMode::Move => move_path(source, &target)?,
        }
        reserved.insert(target.clone());
        targets.push(target);
    }

    Ok(targets)
}

fn unique_collision_path(
    desired: &Path,
    original: &Path,
    reserved: &mut HashSet<PathBuf>,
    allow_original: bool,
) -> PathBuf {
    if (!desired.exists() || (allow_original && desired == original)) && !reserved.contains(desired)
    {
        return desired.to_path_buf();
    }

    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let file_name = desired
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "copia".to_string());
    let (stem, extension) = split_file_name(&file_name);

    for number in 1.. {
        let suffix = if number == 1 {
            " (copia)".to_string()
        } else {
            format!(" (copia {number})")
        };
        let candidate_name = match extension.as_deref() {
            Some(extension) => format!("{stem}{suffix}.{extension}"),
            None => format!("{stem}{suffix}"),
        };
        let candidate = parent.join(candidate_name);
        if (!candidate.exists() || (allow_original && candidate == original))
            && !reserved.contains(&candidate)
        {
            return candidate;
        }
    }

    unreachable!("range de colisiones agotado")
}

fn split_file_name(name: &str) -> (String, Option<String>) {
    let path = Path::new(name);
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(extension)) => (
            stem.to_string_lossy().into_owned(),
            Some(extension.to_string_lossy().into_owned()),
        ),
        _ => (name.to_string(), None),
    }
}

fn copy_path(source: &Path, target: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| format!("No se pudo inspeccionar {}: {error}", source.display()))?;
    if metadata.is_dir() {
        fs::create_dir(target)
            .map_err(|error| format!("No se pudo crear {}: {error}", target.display()))?;
        for entry in fs::read_dir(source)
            .map_err(|error| format!("No se pudo leer {}: {error}", source.display()))?
        {
            let entry = entry.map_err(|error| format!("No se pudo leer una entrada: {error}"))?;
            copy_path(&entry.path(), &target.join(entry.file_name()))?;
        }
    } else if metadata.file_type().is_symlink() {
        let link_target = fs::read_link(source)
            .map_err(|error| format!("No se pudo leer el enlace {}: {error}", source.display()))?;
        std::os::unix::fs::symlink(link_target, target).map_err(|error| {
            format!("No se pudo copiar el enlace {}: {error}", source.display())
        })?;
    } else {
        fs::copy(source, target)
            .map_err(|error| format!("No se pudo copiar {}: {error}", source.display()))?;
    }
    Ok(())
}

fn move_path(source: &Path, target: &Path) -> Result<(), String> {
    match fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(18) => {
            if let Err(copy_error) = copy_path(source, target) {
                let _ = remove_path(target);
                return Err(copy_error);
            }
            remove_path(source)
        }
        Err(error) => Err(format!("No se pudo mover {}: {error}", source.display())),
    }
}

fn remove_path(path: &Path) -> Result<(), String> {
    if path.is_dir()
        && !path
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
    .map_err(|error| format!("No se pudo eliminar {}: {error}", path.display()))
}

pub fn rename_path(path: &Path, new_name: &str) -> Result<PathBuf, String> {
    validate_leaf_name(new_name)?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("La ruta no tiene carpeta padre: {}", path.display()))?;
    let requested = parent.join(new_name);
    let target = unique_collision_path(&requested, path, &mut HashSet::new(), true);
    fs::rename(path, &target)
        .map_err(|error| format!("No se pudo renombrar {}: {error}", path.display()))?;
    Ok(target)
}

pub fn create_directory(parent: &Path, name: &str) -> Result<PathBuf, String> {
    validate_leaf_name(name)?;
    let path = parent.join(name);
    fs::create_dir(&path)
        .map_err(|error| format!("No se pudo crear {}: {error}", path.display()))?;
    Ok(path)
}

fn validate_leaf_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty()
        || name == "."
        || name == ".."
        || Path::new(name).is_absolute()
        || Path::new(name)
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!("Nombre de archivo no válido: {name:?}"));
    }
    Ok(())
}

pub fn trash_paths(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    trash::delete_all(paths)
        .map_err(|error| format!("No se pudieron enviar a la papelera: {error:?}"))
}

pub fn open_external(path: &Path) -> Result<(), String> {
    Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("No se pudo abrir {} con xdg-open: {error}", path.display()))
}

pub fn open_terminal(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("La ruta no es una carpeta: {}", dir.display()));
    }

    let kitty_started = Command::new("kitty")
        .arg("--directory")
        .arg(dir)
        .spawn()
        .is_ok();
    if kitty_started {
        return Ok(());
    }

    let terminal_started = std::env::var("TERMINAL")
        .ok()
        .and_then(|command_line| {
            let (program, arguments) = split_terminal_command(&command_line)?;
            Some(
                Command::new(program)
                    .args(arguments)
                    .current_dir(dir)
                    .spawn()
                    .is_ok(),
            )
        })
        .unwrap_or(false);
    if terminal_started {
        return Ok(());
    }

    Err(format!(
        "No se pudo abrir una terminal en {} (kitty ni $TERMINAL disponibles)",
        dir.display()
    ))
}

pub fn resolve_user_shell() -> String {
    let username = std::env::var("USER")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::env::var("LOGNAME")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .and_then(|home| Path::new(&home).file_name()?.to_str().map(str::to_owned))
        });
    #[cfg(unix)]
    let uid = Some(unsafe { libc::geteuid().to_string() });
    #[cfg(not(unix))]
    let uid = None;

    if let Ok(passwd) = fs::read_to_string("/etc/passwd") {
        if let Some(username) = username.as_deref()
            && let Some(shell) = parse_passwd_shell(&passwd, username)
            && usable_login_shell(&shell)
        {
            return shell;
        }
        if let Some(shell) = passwd_shell_by_uid(&passwd, uid.as_deref())
            && usable_login_shell(&shell)
        {
            return shell;
        }
    }

    std::env::var("SHELL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .filter(|shell| usable_login_shell(shell))
        .unwrap_or_else(|| {
            ["/run/current-system/sw/bin/fish", "/bin/bash", "/bin/sh"]
                .into_iter()
                .find(|shell| usable_login_shell(shell))
                .unwrap_or("/bin/sh")
                .to_string()
        })
}

pub fn parse_passwd_shell(passwd_content: &str, username: &str) -> Option<String> {
    passwd_content.lines().find_map(|line| {
        if line.trim_start().starts_with('#') {
            return None;
        }
        let fields = line.splitn(7, ':').collect::<Vec<_>>();
        if fields.len() == 7 && fields[0] == username && !fields[6].trim().is_empty() {
            Some(fields[6].trim().to_string())
        } else {
            None
        }
    })
}

fn passwd_shell_by_uid(contents: &str, uid: Option<&str>) -> Option<String> {
    let uid = uid?;
    contents.lines().find_map(|line| {
        if line.trim_start().starts_with('#') {
            return None;
        }
        let fields = line.splitn(7, ':').collect::<Vec<_>>();
        if fields.len() == 7 && fields[2] == uid && !fields[6].trim().is_empty() {
            Some(fields[6].trim().to_string())
        } else {
            None
        }
    })
}

fn usable_login_shell(shell: &str) -> bool {
    let path = Path::new(shell);
    if shell.trim().is_empty()
        || matches!(shell, "/sbin/nologin" | "/usr/sbin/nologin" | "/bin/false")
        || path
            .file_name()
            .is_some_and(|name| name == "false" || name == "nologin")
        || (shell.starts_with("/nix/store/") && shell.contains("-bash"))
    {
        return false;
    }
    path.is_file()
}

fn split_terminal_command(command_line: &str) -> Option<(&str, Vec<&str>)> {
    let mut parts = command_line.split_whitespace();
    let program = parts.next()?;
    Some((program, parts.collect()))
}

pub fn format_size(bytes: u64, is_dir: bool) -> String {
    if is_dir {
        return "--".to_string();
    }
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
    if value < 100.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

pub fn format_modified(modified: Option<SystemTime>) -> String {
    let Some(modified) = modified else {
        return "--".to_string();
    };
    let Ok(value) = modified.duration_since(UNIX_EPOCH) else {
        return "--".to_string();
    };
    let total_seconds = value.as_secs();
    let days = (total_seconds / 86_400) as i64;
    let seconds_in_day = total_seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        seconds_in_day / 3_600,
        (seconds_in_day % 3_600) / 60
    )
}

// Howard Hinnant's proleptic Gregorian conversion, kept here to avoid pulling
// a date/time crate into the pure core just for one display helper.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = month_part + if month_part < 10 { 3 } else { -9 };
    let year = year + if month <= 2 { 1 } else { 0 };
    (year, month as u32, day as u32)
}

pub fn path_to_file_uri(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|current| current.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let bytes = path_bytes(&absolute);
    let mut uri = String::from("file://");
    for byte in bytes {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                uri.push(byte as char)
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

pub fn paths_to_uri_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path_to_file_uri(path))
        .collect::<Vec<_>>()
        .join("\r\n")
        + if paths.is_empty() { "" } else { "\r\n" }
}

pub fn parse_uri_list(raw: &str) -> Vec<PathBuf> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(decode_file_uri)
        .collect()
}

fn decode_file_uri(raw: &str) -> Option<PathBuf> {
    if !raw.contains("://") {
        return Some(PathBuf::from(raw));
    }
    let remainder = raw.strip_prefix("file://")?;
    let path = if let Some(local_path) = remainder.strip_prefix('/') {
        format!("/{local_path}")
    } else if let Some((host, local_path)) = remainder.split_once('/') {
        if host != "localhost" {
            return None;
        }
        format!("/{local_path}")
    } else {
        return None;
    };
    let mut decoded = Vec::with_capacity(path.len());
    let bytes = path.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    Some(PathBuf::from(
        String::from_utf8_lossy(&decoded).into_owned(),
    ))
}

pub fn write_picker_output(path: Option<&Path>, selected: &[PathBuf]) -> Result<(), String> {
    let Some(path) = path else {
        let stdout = io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        for selected_path in selected {
            writeln!(writer, "{}", selected_path.to_string_lossy())
                .map_err(|error| error.to_string())?;
        }
        writer.flush().map_err(|error| error.to_string())?;
        return Ok(());
    };
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "nixfile-output".to_string());
    let temporary = parent.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let result = (|| {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| error.to_string())?;
        let mut writer = BufWriter::new(file);
        for selected_path in selected {
            writeln!(writer, "{}", selected_path.to_string_lossy())
                .map_err(|error| error.to_string())?;
        }
        writer.flush().map_err(|error| error.to_string())?;
        fs::rename(&temporary, path).map_err(|error| error.to_string())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_directory(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("nixfile-{label}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn run_search(
        root: &Path,
        query: &str,
        show_hidden: bool,
        max_results: usize,
    ) -> (Vec<FileEntry>, bool) {
        let (keep_alive, request_rx) = mpsc::channel();
        let outcome = search_paths(
            1,
            root.to_path_buf(),
            query.to_string(),
            show_hidden,
            max_results,
            &request_rx,
        );
        drop(keep_alive);
        match outcome {
            WorkerOutcome::Response(FsResponse::SearchFinished {
                entries, truncated, ..
            }) => (entries, truncated),
            other => panic!("respuesta de búsqueda inesperada: {other:?}"),
        }
    }

    #[test]
    fn lists_directories_first_and_supports_sort_fields() {
        let tmp = temporary_directory("list");
        fs::create_dir(tmp.join("zeta-dir")).unwrap();
        fs::write(tmp.join("alpha.txt"), b"1234").unwrap();
        fs::write(tmp.join("beta.txt"), b"1").unwrap();
        fs::write(tmp.join(".oculto"), b"secreto").unwrap();

        let visible = list_directory(&tmp, false).unwrap();
        assert_eq!(visible.len(), 3);
        assert_eq!(visible[0].name, "zeta-dir");
        assert!(visible[0].is_dir);

        let by_size = list_directory_sorted(&tmp, false, SortField::Size, SortOrder::Desc).unwrap();
        assert_eq!(by_size[0].name, "zeta-dir");
        assert_eq!(by_size[1].name, "alpha.txt");
        assert_eq!(by_size[2].name, "beta.txt");

        let all = list_directory(&tmp, true).unwrap();
        assert_eq!(all.len(), 4);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn copy_transfer_resolves_collisions_without_overwriting() {
        let tmp = temporary_directory("copy");
        let source = tmp.join("source.txt");
        let destination = tmp.join("destination");
        fs::write(&source, b"original").unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("source.txt"), b"existing").unwrap();

        let result = transfer_paths(
            std::slice::from_ref(&source),
            &destination,
            TransferMode::Copy,
        )
        .unwrap();
        assert_eq!(result[0].file_name().unwrap(), "source (copia).txt");
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(fs::read(&result[0]).unwrap(), b"original");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn copying_into_the_same_directory_never_truncates_the_source() {
        let tmp = temporary_directory("same-dir");
        let source = tmp.join("notes.txt");
        fs::write(&source, b"keep me").unwrap();

        let targets =
            transfer_paths(std::slice::from_ref(&source), &tmp, TransferMode::Copy).unwrap();
        assert_eq!(targets[0].file_name().unwrap(), "notes (copia).txt");
        assert_eq!(fs::read(&source).unwrap(), b"keep me");
        assert_eq!(fs::read(&targets[0]).unwrap(), b"keep me");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn worker_returns_list_response() {
        let tmp = temporary_directory("worker");
        fs::write(tmp.join("file.txt"), b"ok").unwrap();
        let worker = FsWorker::new();
        worker
            .send(FsRequest::ListDir {
                request_id: 7,
                dir: tmp.clone(),
                show_hidden: false,
                sort_field: SortField::Name,
                sort_order: SortOrder::Asc,
            })
            .unwrap();
        let response = loop {
            if let Some(response) = worker.try_recv() {
                break response;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        match response {
            FsResponse::DirListed { entries, .. } => {
                assert_eq!(entries.unwrap()[0].name, "file.txt")
            }
            other => panic!("respuesta inesperada: {other:?}"),
        }
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn searches_breadth_first_and_skips_pruned_or_hidden_directories() {
        let tmp = temporary_directory("search");
        fs::create_dir_all(tmp.join("alpha/deep")).unwrap();
        fs::create_dir_all(tmp.join("node_modules/ignored")).unwrap();
        fs::create_dir_all(tmp.join(".cache/ignored")).unwrap();
        fs::write(tmp.join("visible.txt"), b"visible").unwrap();
        fs::write(tmp.join("alpha/deep/nested.txt"), b"nested").unwrap();
        fs::write(tmp.join("node_modules/ignored/ignored.txt"), b"ignored").unwrap();
        fs::write(tmp.join(".cache/ignored/cache.txt"), b"cache").unwrap();
        fs::write(tmp.join(".hidden.txt"), b"hidden").unwrap();

        let (entries, truncated) = run_search(&tmp, "txt", false, 20);
        let names = entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>();
        assert!(!truncated);
        assert!(names.contains(&"visible.txt"));
        assert!(names.contains(&"nested.txt"));
        assert!(!names.contains(&"ignored.txt"));
        assert!(!names.contains(&"cache.txt"));
        assert!(!names.contains(&".hidden.txt"));

        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn search_prioritizes_exact_prefix_and_folders_and_respects_limit() {
        let tmp = temporary_directory("search-order");
        fs::create_dir(tmp.join("exact")).unwrap();
        fs::write(tmp.join("exact-file"), b"prefix").unwrap();
        fs::write(tmp.join("contains-exact"), b"contains").unwrap();

        let (entries, truncated) = run_search(&tmp, "exact", false, 2);
        assert!(truncated);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "exact");
        assert_eq!(entries[1].name, "exact-file");

        fs::remove_dir_all(tmp).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn search_does_not_follow_symlinked_directories() {
        use std::os::unix::fs::symlink;

        let tmp = temporary_directory("search-symlink");
        fs::write(tmp.join("real.txt"), b"real").unwrap();
        symlink(&tmp, tmp.join("loop")).unwrap();

        let (entries, truncated) = run_search(&tmp, "txt", false, 20);
        assert!(!truncated);
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.name == "real.txt")
                .count(),
            1
        );

        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn cancels_search_when_a_new_request_is_queued() {
        let tmp = temporary_directory("search-cancel");
        let (request_tx, request_rx) = mpsc::channel();
        request_tx
            .send(FsRequest::ListDir {
                request_id: 99,
                dir: tmp.clone(),
                show_hidden: false,
                sort_field: SortField::Name,
                sort_order: SortOrder::Asc,
            })
            .unwrap();

        let outcome = search_paths(1, tmp.clone(), "needle".to_string(), false, 20, &request_rx);
        assert!(matches!(
            outcome,
            WorkerOutcome::Cancelled(FsRequest::ListDir { request_id: 99, .. })
        ));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn worker_returns_search_finished_response() {
        let tmp = temporary_directory("worker-search");
        fs::write(tmp.join("needle.txt"), b"ok").unwrap();
        let worker = FsWorker::new();
        worker
            .send(FsRequest::Search {
                request_id: 17,
                root: tmp.clone(),
                query: "needle".to_string(),
                show_hidden: false,
                max_results: 10,
            })
            .unwrap();

        let response = loop {
            if let Some(response) = worker.try_recv() {
                break response;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        match response {
            FsResponse::SearchFinished {
                request_id,
                entries,
                truncated,
                ..
            } => {
                assert_eq!(request_id, 17);
                assert!(!truncated);
                assert_eq!(entries[0].name, "needle.txt");
            }
            other => panic!("respuesta inesperada: {other:?}"),
        }
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn formats_sizes_and_uri_lists() {
        assert_eq!(format_size(0, false), "0 B");
        assert_eq!(format_size(1024, false), "1.0 KB");
        assert_eq!(format_size(1024 * 1024, false), "1.0 MB");
        assert_eq!(format_size(1024, true), "--");

        let paths = vec![PathBuf::from("/tmp/a file.txt"), PathBuf::from("/tmp/#tag")];
        let raw = paths_to_uri_list(&paths);
        assert!(raw.contains("file:///tmp/a%20file.txt"));
        assert_eq!(parse_uri_list(&raw), paths);
    }

    #[test]
    fn writes_picker_output_atomically() {
        let tmp = temporary_directory("output");
        let output = tmp.join("selected");
        let paths = vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")];
        write_picker_output(Some(&output), &paths).unwrap();
        assert_eq!(fs::read_to_string(output).unwrap(), "/tmp/a\n/tmp/b\n");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn parses_terminal_command_without_shell_execution() {
        assert_eq!(
            split_terminal_command("kitty --single-instance"),
            Some(("kitty", vec!["--single-instance"]))
        );
        assert!(split_terminal_command("   ").is_none());
    }

    #[test]
    fn resolves_shell_from_passwd_by_uid_before_username() {
        let passwd = "other:x:1000:1000::/home/other:/bin/bash\nuser:x:1001:1001::/home/user:/run/current-system/sw/bin/fish\n";
        assert_eq!(
            passwd_shell_by_uid(passwd, Some("1001")),
            Some("/run/current-system/sw/bin/fish".to_string())
        );
        assert_eq!(
            parse_passwd_shell(passwd, "user"),
            Some("/run/current-system/sw/bin/fish".to_string())
        );
    }

    #[test]
    fn skips_invalid_passwd_lines_and_empty_shells() {
        let passwd = "broken\nempty:x:1000:1000::/home/empty:\n# comment\n";
        assert_eq!(parse_passwd_shell(passwd, "empty"), None);
    }

    #[test]
    fn worker_lists_places_and_triggers_notifier() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        let notified = Arc::new(AtomicUsize::new(0));
        let notified_clone = notified.clone();
        let worker = FsWorker::spawn_with_notifier(Arc::new(move || {
            notified_clone.fetch_add(1, Ordering::SeqCst);
        }));

        worker.send(FsRequest::ListPlaces).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let response = loop {
            if let Some(resp) = worker.try_recv() {
                break resp;
            }
            assert!(Instant::now() < deadline, "ListPlaces timed out");
            thread::sleep(Duration::from_millis(5));
        };

        match response {
            FsResponse::PlacesListed { places } => {
                assert!(places.iter().any(|place| place.path == Path::new("/")));
            }
            other => panic!("respuesta inesperada: {other:?}"),
        }
        assert!(notified.load(Ordering::SeqCst) >= 1);
    }
}
