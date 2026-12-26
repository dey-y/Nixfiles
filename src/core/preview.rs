use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File, Metadata};
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_DIRECTORY_ITEMS: usize = 5_000;
const MAX_IMAGE_HEADER_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TEXT_BYTES: u64 = 16 * 1024;
const MAX_TEXT_LINES: usize = 28;

const RIGHT_DEFAULT_SIZE: (f64, f64) = (310.0, 200.0);
const RIGHT_COMPACT_SIZE: (f64, f64) = (230.0, 126.0);
const RIGHT_MIN_SIZE: (f64, f64) = (220.0, 110.0);
const RIGHT_MAX_SIZE: (f64, f64) = (620.0, 440.0);
const BOTTOM_DEFAULT_SIZE: (f64, f64) = (220.0, 154.0);
const BOTTOM_COMPACT_SIZE: (f64, f64) = (156.0, 108.0);
const BOTTOM_MIN_SIZE: (f64, f64) = (140.0, 100.0);
const BOTTOM_MAX_SIZE: (f64, f64) = (420.0, 280.0);
const LAYOUT_SMOOTHING_RATE: f64 = 18.0;
const LAYOUT_SNAP_EPSILON: f64 = 0.01;

#[derive(Debug, Clone, Copy)]
struct PreviewDockLayout {
    current_width: f64,
    current_height: f64,
    target_width: f64,
    target_height: f64,
    compact_size: (f64, f64),
    min_size: (f64, f64),
    max_size: (f64, f64),
}

impl PreviewDockLayout {
    const fn new(
        default_size: (f64, f64),
        compact_size: (f64, f64),
        min_size: (f64, f64),
        max_size: (f64, f64),
    ) -> Self {
        Self {
            current_width: default_size.0,
            current_height: default_size.1,
            target_width: default_size.0,
            target_height: default_size.1,
            compact_size,
            min_size,
            max_size,
        }
    }

    fn set_target(&mut self, width: f64, height: f64) {
        self.target_width = width.clamp(self.min_size.0, self.max_size.0);
        self.target_height = height.clamp(self.min_size.1, self.max_size.1);
    }

    fn step(&mut self, interpolation: f64) -> bool {
        self.current_width += (self.target_width - self.current_width) * interpolation;
        self.current_height += (self.target_height - self.current_height) * interpolation;

        if (self.target_width - self.current_width).abs() <= LAYOUT_SNAP_EPSILON {
            self.current_width = self.target_width;
        }
        if (self.target_height - self.current_height).abs() <= LAYOUT_SNAP_EPSILON {
            self.current_height = self.target_height;
        }

        (self.current_width - self.target_width).abs() > LAYOUT_SNAP_EPSILON
            || (self.current_height - self.target_height).abs() > LAYOUT_SNAP_EPSILON
    }

    fn current_size(self) -> (i32, i32) {
        (
            self.current_width.round() as i32,
            self.current_height.round() as i32,
        )
    }

    fn target_size(self) -> (i32, i32) {
        (
            self.target_width.round() as i32,
            self.target_height.round() as i32,
        )
    }

    fn is_compact_target(self) -> bool {
        (self.target_width - self.compact_size.0).abs() <= LAYOUT_SNAP_EPSILON
            && (self.target_height - self.compact_size.1).abs() <= LAYOUT_SNAP_EPSILON
    }
}

/// Pure layout state for the inspector preview. GTK can feed it stable
/// window-space drag deltas and advance it once per frame without performing
/// any geometry math or retaining pointers in the UI layer.
#[derive(Debug, Clone, Copy)]
pub struct PreviewLayoutState {
    right: PreviewDockLayout,
    bottom: PreviewDockLayout,
}

impl PreviewLayoutState {
    pub fn new() -> Self {
        Self {
            right: PreviewDockLayout::new(
                RIGHT_DEFAULT_SIZE,
                RIGHT_COMPACT_SIZE,
                RIGHT_MIN_SIZE,
                RIGHT_MAX_SIZE,
            ),
            bottom: PreviewDockLayout::new(
                BOTTOM_DEFAULT_SIZE,
                BOTTOM_COMPACT_SIZE,
                BOTTOM_MIN_SIZE,
                BOTTOM_MAX_SIZE,
            ),
        }
    }

    /// Applies a drag measured from a fixed window-space anchor. The resize
    /// grip lives at the lower-left corner: moving left grows the width and
    /// moving down grows the height. Only the target changes; `step` performs
    /// the animated interpolation on the next VSync tick.
    pub fn apply_drag_delta<W, H>(
        &mut self,
        is_bottom: bool,
        start_width: W,
        start_height: H,
        delta_x: f64,
        delta_y: f64,
    ) where
        W: Into<f64>,
        H: Into<f64>,
    {
        let layout = if is_bottom {
            &mut self.bottom
        } else {
            &mut self.right
        };
        let start_width = finite_or(layout.current_width, start_width.into());
        let start_height = finite_or(layout.current_height, start_height.into());
        let delta_x = finite_or(0.0, delta_x);
        let delta_y = finite_or(0.0, delta_y);
        layout.set_target(start_width - delta_x, start_height + delta_y);
    }

    /// Smoothly toggles the selected dock between its normal and compact
    /// target. The current dimensions are untouched, so the transition is
    /// animated by subsequent calls to `step`.
    pub fn toggle_compact(&mut self, is_bottom: bool) {
        let layout = if is_bottom {
            &mut self.bottom
        } else {
            &mut self.right
        };
        let size = if layout.is_compact_target() {
            if is_bottom {
                BOTTOM_DEFAULT_SIZE
            } else {
                RIGHT_DEFAULT_SIZE
            }
        } else {
            layout.compact_size
        };
        layout.set_target(size.0, size.1);
    }

    /// Advances both dock states by an exponential interpolation. The
    /// exponential form makes a 60 Hz and a 144 Hz stream converge at the same
    /// perceptual rate. Once a dimension is close enough, it is snapped to the
    /// exact target so the callback can stop with no residual CPU work.
    pub fn step(&mut self, dt_secs: f64) -> bool {
        let dt_secs = if dt_secs.is_finite() {
            dt_secs.max(0.0)
        } else {
            0.0
        };
        let interpolation = 1.0 - (-LAYOUT_SMOOTHING_RATE * dt_secs).exp();
        let right_moving = self.right.step(interpolation);
        let bottom_moving = self.bottom.step(interpolation);
        right_moving || bottom_moving
    }

    pub fn current_size(&self, is_bottom: bool) -> (i32, i32) {
        if is_bottom {
            self.bottom.current_size()
        } else {
            self.right.current_size()
        }
    }

    pub fn target_size(&self, is_bottom: bool) -> (i32, i32) {
        if is_bottom {
            self.bottom.target_size()
        } else {
            self.right.target_size()
        }
    }
}

impl Default for PreviewLayoutState {
    fn default() -> Self {
        Self::new()
    }
}

fn finite_or(fallback: f64, value: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewKind {
    Image {
        width: Option<u32>,
        height: Option<u32>,
    },
    Video {
        width: Option<u32>,
        height: Option<u32>,
    },
    Audio,
    Directory {
        item_count: usize,
        dir_count: usize,
        file_count: usize,
        truncated: bool,
    },
    Text {
        snippet: String,
        line_count: usize,
    },
    Generic {
        category: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryPreviewInfo {
    pub path: PathBuf,
    pub name: String,
    pub mime_label: String,
    pub kind: PreviewKind,
    pub size_bytes: u64,
    pub modified: Option<SystemTime>,
    pub permissions: String,
}

#[derive(Debug, Clone)]
pub enum PreviewRequest {
    Inspect {
        request_id: u64,
        path: PathBuf,
        is_dir: bool,
    },
}

#[derive(Debug, Clone)]
pub enum PreviewResponse {
    Inspected {
        request_id: u64,
        info: Result<EntryPreviewInfo, String>,
    },
}

pub struct PreviewWorker {
    request_tx: Sender<PreviewRequest>,
    response_rx: Receiver<PreviewResponse>,
}

impl PreviewWorker {
    pub fn spawn() -> Self {
        Self::spawn_with_notifier(Arc::new(|| {}))
    }

    pub fn spawn_with_notifier(on_ready: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (request_tx, request_rx) = mpsc::channel::<PreviewRequest>();
        let (response_tx, response_rx) = mpsc::channel::<PreviewResponse>();

        thread::Builder::new()
            .name("nixfile-preview-worker".to_string())
            .spawn(move || {
                while let Ok(request) = request_rx.recv() {
                    let response = match request {
                        PreviewRequest::Inspect {
                            request_id,
                            path,
                            is_dir,
                        } => PreviewResponse::Inspected {
                            request_id,
                            info: inspect_entry(&path, is_dir),
                        },
                    };
                    if response_tx.send(response).is_err() {
                        break;
                    }
                    on_ready();
                }
            })
            .expect("no se pudo iniciar el worker de preview");

        Self {
            request_tx,
            response_rx,
        }
    }

    pub fn send(&self, request: PreviewRequest) -> Result<(), String> {
        self.request_tx
            .send(request)
            .map_err(|error| format!("worker de preview desconectado: {error}"))
    }

    pub fn try_recv(&self) -> Option<PreviewResponse> {
        self.response_rx.try_recv().ok()
    }
}

impl Default for PreviewWorker {
    fn default() -> Self {
        Self::spawn()
    }
}

pub fn is_image_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "bmp"
                | "svg"
                | "tif"
                | "tiff"
                | "avif"
                | "heic"
                | "ico"
        )
    )
}

pub fn is_video_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "mp4"
                | "mkv"
                | "webm"
                | "avi"
                | "mov"
                | "m4v"
                | "flv"
                | "wmv"
                | "ogv"
                | "3gp"
                | "mts"
                | "m2ts"
        )
    )
}

pub fn is_audio_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "mp3"
                | "ogg"
                | "oga"
                | "wav"
                | "flac"
                | "m4a"
                | "aac"
                | "opus"
                | "wma"
                | "alac"
                | "aiff"
                | "aif"
        )
    )
}

pub fn inspect_entry(path: &Path, is_dir: bool) -> Result<EntryPreviewInfo, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("No se pudo inspeccionar {}: {error}", path.display()))?;
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let kind = if is_dir {
        PreviewKind::Directory {
            item_count: 0,
            dir_count: 0,
            file_count: 0,
            truncated: false,
        }
    } else if is_image_path(path) {
        let (width, height) = image_dimensions(path);
        PreviewKind::Image { width, height }
    } else if is_video_path(path) {
        PreviewKind::Video {
            width: None,
            height: None,
        }
    } else if is_audio_path(path) {
        PreviewKind::Audio
    } else if let Some((snippet, line_count)) = text_preview(path) {
        PreviewKind::Text {
            snippet,
            line_count,
        }
    } else {
        PreviewKind::Generic {
            category: generic_category(path),
        }
    };

    let kind = match kind {
        PreviewKind::Directory { .. } => directory_preview(path),
        other => other,
    };
    let mime_label = mime_label(path, &kind);

    Ok(EntryPreviewInfo {
        path: path.to_path_buf(),
        name,
        mime_label,
        kind,
        size_bytes: if is_dir { 0 } else { metadata.len() },
        modified: metadata.modified().ok(),
        permissions: format_permissions(&metadata),
    })
}

fn directory_preview(path: &Path) -> PreviewKind {
    let Ok(read_dir) = fs::read_dir(path) else {
        return PreviewKind::Directory {
            item_count: 0,
            dir_count: 0,
            file_count: 0,
            truncated: true,
        };
    };

    let mut item_count = 0;
    let mut dir_count = 0;
    let mut truncated = false;
    for entry in read_dir {
        let Ok(entry) = entry else {
            truncated = true;
            continue;
        };
        if item_count >= MAX_DIRECTORY_ITEMS {
            truncated = true;
            break;
        }
        item_count += 1;
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            dir_count += 1;
        }
    }
    let file_count = item_count.saturating_sub(dir_count);

    PreviewKind::Directory {
        item_count,
        dir_count,
        file_count,
        truncated,
    }
}

fn text_preview(path: &Path) -> Option<(String, usize)> {
    if !is_probable_text_path(path) {
        return None;
    }
    let (bytes, truncated) = read_prefix(path, MAX_TEXT_BYTES).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    let line_count = text.lines().count();
    let mut snippet = text
        .split_inclusive('\n')
        .take(MAX_TEXT_LINES)
        .collect::<String>();
    if snippet.is_empty() && !text.is_empty() {
        snippet = text.to_string();
    }
    if truncated || text.split_inclusive('\n').count() > MAX_TEXT_LINES {
        snippet.push('…');
    }
    Some((snippet, line_count))
}

fn is_probable_text_path(path: &Path) -> bool {
    if matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "txt"
                | "md"
                | "rst"
                | "log"
                | "conf"
                | "ini"
                | "cfg"
                | "csv"
                | "json"
                | "toml"
                | "yaml"
                | "yml"
                | "xml"
                | "html"
                | "htm"
                | "css"
                | "scss"
                | "rs"
                | "py"
                | "js"
                | "ts"
                | "jsx"
                | "tsx"
                | "sh"
                | "fish"
                | "nix"
                | "c"
                | "h"
                | "cpp"
                | "hpp"
                | "java"
                | "go"
                | "rb"
                | "sql"
        )
    ) {
        return true;
    }
    path.extension().is_none()
}

fn generic_category(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some(
            "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "flv" | "wmv" | "ogv" | "3gp" | "mts"
            | "m2ts",
        ) => "Vídeo",
        Some(
            "mp3" | "ogg" | "oga" | "wav" | "flac" | "m4a" | "aac" | "opus" | "wma" | "alac"
            | "aiff" | "aif",
        ) => "Audio",
        Some("pdf") => "PDF",
        Some("zip" | "tar" | "gz" | "bz2" | "xz" | "7z" | "rar" | "iso" | "zst") => "Archivo",
        Some("doc" | "docx" | "odt") => "Documento",
        Some("xls" | "xlsx" | "ods") => "Hoja de cálculo",
        _ => "Archivo",
    }
}

fn mime_label(path: &Path, kind: &PreviewKind) -> String {
    match kind {
        PreviewKind::Image { .. } => path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!("Imagen {}", extension.to_uppercase()))
            .unwrap_or_else(|| "Imagen".to_string()),
        PreviewKind::Video { .. } => path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!("Vídeo {}", extension.to_uppercase()))
            .unwrap_or_else(|| "Vídeo".to_string()),
        PreviewKind::Audio => path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!("Audio {}", extension.to_uppercase()))
            .unwrap_or_else(|| "Audio".to_string()),
        PreviewKind::Directory { .. } => "Carpeta".to_string(),
        PreviewKind::Text { .. } => "Texto".to_string(),
        PreviewKind::Generic { category } => (*category).to_string(),
    }
}

fn format_permissions(metadata: &Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o7777;
        let mut readable = String::with_capacity(9);
        for (shift, (read, write, execute)) in [
            (6, ('r', 'w', 'x')),
            (3, ('r', 'w', 'x')),
            (0, ('r', 'w', 'x')),
        ] {
            readable.push(if mode & (0o4 << shift) != 0 {
                read
            } else {
                '-'
            });
            readable.push(if mode & (0o2 << shift) != 0 {
                write
            } else {
                '-'
            });
            readable.push(if mode & (0o1 << shift) != 0 {
                execute
            } else {
                '-'
            });
        }
        format!("{readable} ({mode:04o})")
    }

    #[cfg(not(unix))]
    {
        if metadata.permissions().readonly() {
            "solo lectura".to_string()
        } else {
            "lectura y escritura".to_string()
        }
    }
}

fn read_prefix(path: &Path, max_bytes: u64) -> io::Result<(Vec<u8>, bool)> {
    let file = File::open(path)?;
    let mut reader = file.take(max_bytes.saturating_add(1));
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    let truncated = bytes.len() as u64 > max_bytes;
    if truncated {
        bytes.truncate(max_bytes as usize);
    }
    Ok((bytes, truncated))
}

pub fn video_thumbnail_cache_path(
    path: &Path,
    modified: Option<SystemTime>,
    size: i32,
) -> Option<PathBuf> {
    if !is_video_path(path) || size <= 0 {
        return None;
    }

    let cache_dir = dirs::cache_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".cache")))?
        .join("nixfile")
        .join("thumbs");
    let absolute_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .ok()
            .map(|current| current.join(path))
            .unwrap_or_else(|| path.to_path_buf())
    };

    let mut hasher = DefaultHasher::new();
    absolute_path.hash(&mut hasher);
    match modified {
        Some(value) => value
            .duration_since(UNIX_EPOCH)
            .map(|duration| (duration.as_secs(), duration.subsec_nanos()))
            .unwrap_or_default()
            .hash(&mut hasher),
        None => None::<(u64, u32)>.hash(&mut hasher),
    }
    size.hash(&mut hasher);

    Some(cache_dir.join(format!("{:016x}.png", hasher.finish())))
}

pub fn generate_video_thumbnail(
    path: &Path,
    modified: Option<SystemTime>,
    size: i32,
) -> Option<PathBuf> {
    let cache_path = video_thumbnail_cache_path(path, modified, size)?;
    if cache_path
        .metadata()
        .map(|metadata| metadata.is_file() && metadata.len() > 0)
        .unwrap_or(false)
    {
        return Some(cache_path);
    }

    let parent = cache_path.parent()?;
    fs::create_dir_all(parent).ok()?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = parent.join(format!(
        ".{}.{}.{}.tmp.png",
        cache_path.file_stem()?.to_string_lossy(),
        std::process::id(),
        nonce
    ));
    let size_arg = size.to_string();
    let status = Command::new("ffmpegthumbnailer")
        .args([
            "-i",
            path.to_string_lossy().as_ref(),
            "-o",
            temporary.to_string_lossy().as_ref(),
            "-s",
            size_arg.as_str(),
            "-q",
            "8",
            "-t",
            "00:00:01.000",
        ])
        .status();

    let generated = status.map(|status| status.success()).unwrap_or(false)
        && temporary
            .metadata()
            .map(|metadata| metadata.is_file() && metadata.len() > 0)
            .unwrap_or(false);
    if !generated {
        let _ = fs::remove_file(&temporary);
        return None;
    }

    match fs::rename(&temporary, &cache_path) {
        Ok(()) => Some(cache_path),
        Err(_) if cache_path.exists() => {
            let _ = fs::remove_file(&temporary);
            Some(cache_path)
        }
        Err(_) => {
            let _ = fs::remove_file(&temporary);
            None
        }
    }
}

fn image_dimensions(path: &Path) -> (Option<u32>, Option<u32>) {
    let Ok((bytes, _)) = read_prefix(path, MAX_IMAGE_HEADER_BYTES) else {
        return (None, None);
    };
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("png") => parse_png_dimensions(&bytes),
        Some("jpg" | "jpeg") => parse_jpeg_dimensions(&bytes),
        Some("webp") => parse_webp_dimensions(&bytes),
        Some("gif") => parse_gif_dimensions(&bytes),
        Some("bmp") => parse_bmp_dimensions(&bytes),
        _ => (None, None),
    }
}

fn parse_png_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        (
            Some(u32::from_be_bytes(bytes[16..20].try_into().unwrap())),
            Some(u32::from_be_bytes(bytes[20..24].try_into().unwrap())),
        )
    } else {
        (None, None)
    }
}

fn parse_gif_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        (
            Some(u16::from_le_bytes(bytes[6..8].try_into().unwrap()) as u32),
            Some(u16::from_le_bytes(bytes[8..10].try_into().unwrap()) as u32),
        )
    } else {
        (None, None)
    }
}

fn parse_bmp_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    if bytes.len() < 26 || &bytes[0..2] != b"BM" {
        return (None, None);
    }
    let width = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
    let height = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
    if width <= 0 || height == 0 {
        (None, None)
    } else {
        (Some(width as u32), Some(height.unsigned_abs()))
    }
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return (None, None);
    }
    let mut index = 2;
    while index + 3 < bytes.len() {
        if bytes[index] != 0xff {
            index += 1;
            continue;
        }
        while index < bytes.len() && bytes[index] == 0xff {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let marker = bytes[index];
        index += 1;
        if marker == 0xda || marker == 0xd9 {
            break;
        }
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        if index + 1 >= bytes.len() {
            break;
        }
        let segment_length = u16::from_be_bytes([bytes[index], bytes[index + 1]]) as usize;
        if segment_length < 2 || index + segment_length > bytes.len() {
            break;
        }
        if is_jpeg_sof(marker) && segment_length >= 7 && index + 7 <= bytes.len() {
            let height = u16::from_be_bytes([bytes[index + 3], bytes[index + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[index + 5], bytes[index + 6]]) as u32;
            return (Some(width), Some(height));
        }
        index += segment_length;
    }
    (None, None)
}

fn is_jpeg_sof(marker: u8) -> bool {
    matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf)
}

fn parse_webp_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    if bytes.len() < 20 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return (None, None);
    }
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let chunk = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let data_start = offset + 8;
        let data_end = data_start.saturating_add(size).min(bytes.len());
        if chunk == b"VP8X" && data_end >= data_start + 10 {
            let width = 1 + read_u24_le(&bytes[data_start + 4..data_start + 7]);
            let height = 1 + read_u24_le(&bytes[data_start + 7..data_start + 10]);
            return (Some(width), Some(height));
        }
        if chunk == b"VP8 " && data_end >= data_start + 10 {
            let data = &bytes[data_start..data_end];
            if data[3..6] == [0x9d, 0x01, 0x2a] {
                let width = u16::from_le_bytes(data[6..8].try_into().unwrap()) & 0x3fff;
                let height = u16::from_le_bytes(data[8..10].try_into().unwrap()) & 0x3fff;
                return (Some(width as u32), Some(height as u32));
            }
        }
        if chunk == b"VP8L" && data_end >= data_start + 5 && bytes[data_start] == 0x2f {
            let data = &bytes[data_start..data_end];
            let width = 1 + ((u32::from(data[1]) | (u32::from(data[2]) << 8)) & 0x3fff);
            let height = 1
                + (((u32::from(data[2]) >> 6)
                    | (u32::from(data[3]) << 2)
                    | (u32::from(data[4]) << 10))
                    & 0x3fff);
            return (Some(width), Some(height));
        }
        let padded_size = size + size % 2;
        offset = data_start.saturating_add(padded_size);
    }
    (None, None)
}

fn read_u24_le(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn temporary_directory(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("nixfile-preview-{label}-{unique}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn identifies_image_extensions_case_insensitively() {
        assert!(is_image_path(Path::new("foto.JPEG")));
        assert!(is_image_path(Path::new("icon.webp")));
        assert!(is_image_path(Path::new("favicon.ICO")));
        assert!(!is_image_path(Path::new("notas.md")));
        assert!(is_video_path(Path::new("pelicula.MP4")));
        assert!(is_video_path(Path::new("clip.webm")));
        assert!(is_audio_path(Path::new("tema.FLAC")));
        assert!(is_audio_path(Path::new("voz.m4a")));
        assert!(!is_video_path(Path::new("tema.mp3")));
    }

    #[test]
    fn video_thumbnail_cache_path_is_stable_and_size_sensitive() {
        let modified = Some(UNIX_EPOCH + Duration::from_secs(123));
        let first = video_thumbnail_cache_path(Path::new("/tmp/movie.mp4"), modified, 160)
            .expect("la ruta de caché debe existir");
        let same = video_thumbnail_cache_path(Path::new("/tmp/movie.mp4"), modified, 160)
            .expect("la ruta de caché debe existir");
        let larger = video_thumbnail_cache_path(Path::new("/tmp/movie.mp4"), modified, 320)
            .expect("la ruta de caché debe existir");
        assert_eq!(first, same);
        assert_ne!(first, larger);
        assert_eq!(
            first.extension().and_then(|extension| extension.to_str()),
            Some("png")
        );
        assert!(
            first
                .parent()
                .unwrap()
                .ends_with(Path::new("nixfile/thumbs"))
        );
        assert!(video_thumbnail_cache_path(Path::new("/tmp/movie.mp4"), modified, 0).is_none());
        assert!(video_thumbnail_cache_path(Path::new("/tmp/movie.txt"), modified, 160).is_none());
    }

    #[test]
    fn inspects_video_and_audio_as_media_without_display() {
        let root = temporary_directory("media");
        fs::write(root.join("movie.mp4"), b"not a decoded movie").unwrap();
        fs::write(root.join("song.mp3"), b"not a decoded song").unwrap();

        let video = inspect_entry(&root.join("movie.mp4"), false).unwrap();
        assert_eq!(
            video.kind,
            PreviewKind::Video {
                width: None,
                height: None,
            }
        );
        assert_eq!(video.mime_label, "Vídeo MP4");

        let audio = inspect_entry(&root.join("song.mp3"), false).unwrap();
        assert_eq!(audio.kind, PreviewKind::Audio);
        assert_eq!(audio.mime_label, "Audio MP3");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parses_dimensions_for_png_jpeg_gif_bmp_and_webp() {
        assert_eq!(
            parse_png_dimensions(&png_header(320, 240)),
            (Some(320), Some(240))
        );
        assert_eq!(
            parse_gif_dimensions(&gif_header(64, 32)),
            (Some(64), Some(32))
        );
        assert_eq!(
            parse_bmp_dimensions(&bmp_header(100, 50)),
            (Some(100), Some(50))
        );
        assert_eq!(
            parse_jpeg_dimensions(&jpeg_header(800, 600)),
            (Some(800), Some(600))
        );
        assert_eq!(
            parse_webp_dimensions(&webp_vp8x_header(400, 300)),
            (Some(400), Some(300))
        );
    }

    #[test]
    fn inspects_text_and_directory_without_display() {
        let root = temporary_directory("inspect");
        fs::write(root.join("readme.txt"), "uno\ndos\ntres\n").unwrap();
        fs::create_dir(root.join("subdir")).unwrap();
        fs::write(root.join("subdir").join("item"), b"x").unwrap();

        let text = inspect_entry(&root.join("readme.txt"), false).unwrap();
        assert_eq!(text.mime_label, "Texto");
        assert_eq!(
            text.kind,
            PreviewKind::Text {
                snippet: "uno\ndos\ntres\n".to_string(),
                line_count: 3,
            }
        );
        assert!(!text.permissions.is_empty());

        let directory = inspect_entry(&root, true).unwrap();
        assert_eq!(
            directory.kind,
            PreviewKind::Directory {
                item_count: 2,
                dir_count: 1,
                file_count: 1,
                truncated: false,
            }
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn worker_preserves_request_id() {
        let root = temporary_directory("worker");
        fs::write(root.join("note.txt"), b"hello").unwrap();
        let worker = PreviewWorker::spawn();
        worker
            .send(PreviewRequest::Inspect {
                request_id: 42,
                path: root.join("note.txt"),
                is_dir: false,
            })
            .unwrap();
        let response = loop {
            if let Some(response) = worker.try_recv() {
                break response;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        match response {
            PreviewResponse::Inspected { request_id, info } => {
                assert_eq!(request_id, 42);
                assert!(info.is_ok());
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preview_layout_clamps_right_and_bottom_drag_targets() {
        let mut layout = PreviewLayoutState::new();
        assert_eq!(layout.current_size(false), (310, 200));
        assert_eq!(layout.current_size(true), (220, 154));

        layout.apply_drag_delta(false, 310, 200, -1_000.0, 1_000.0);
        assert_eq!(layout.target_size(false), (620, 440));
        layout.apply_drag_delta(false, 310, 200, 1_000.0, -1_000.0);
        assert_eq!(layout.target_size(false), (220, 110));

        layout.apply_drag_delta(true, 220, 154, -1_000.0, 1_000.0);
        assert_eq!(layout.target_size(true), (420, 280));
        layout.apply_drag_delta(true, 220, 154, 1_000.0, -1_000.0);
        assert_eq!(layout.target_size(true), (140, 100));
    }

    #[test]
    fn preview_layout_converges_exactly_and_is_frame_rate_independent() {
        let mut at_sixty = PreviewLayoutState::new();
        let mut at_one_twenty = PreviewLayoutState::new();
        at_sixty.apply_drag_delta(false, 310, 200, -180.0, 120.0);
        at_one_twenty.apply_drag_delta(false, 310, 200, -180.0, 120.0);

        for _ in 0..60 {
            at_sixty.step(1.0 / 60.0);
        }
        for _ in 0..120 {
            at_one_twenty.step(1.0 / 120.0);
        }

        assert_eq!(at_sixty.current_size(false), (490, 320));
        assert_eq!(at_one_twenty.current_size(false), (490, 320));
        assert!(!at_sixty.step(1.0 / 60.0));
        assert!(!at_one_twenty.step(1.0 / 120.0));
    }

    #[test]
    fn preview_layout_toggles_compact_size_for_each_dock() {
        let mut layout = PreviewLayoutState::new();

        layout.toggle_compact(false);
        assert_eq!(layout.target_size(false), (230, 126));
        while layout.step(1.0 / 60.0) {}
        assert_eq!(layout.current_size(false), (230, 126));
        layout.toggle_compact(false);
        assert_eq!(layout.target_size(false), (310, 200));

        layout.toggle_compact(true);
        assert_eq!(layout.target_size(true), (156, 108));
        while layout.step(1.0 / 60.0) {}
        assert_eq!(layout.current_size(true), (156, 108));
        layout.toggle_compact(true);
        assert_eq!(layout.target_size(true), (220, 154));
    }

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.resize(33, 0);
        bytes
    }

    fn gif_header(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes
    }

    fn bmp_header(width: i32, height: i32) -> Vec<u8> {
        let mut bytes = vec![0u8; 26];
        bytes[0..2].copy_from_slice(b"BM");
        bytes[18..22].copy_from_slice(&width.to_le_bytes());
        bytes[22..26].copy_from_slice(&height.to_le_bytes());
        bytes
    }

    fn jpeg_header(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xc0, 0, 7, 8];
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[1, 1, 0, 0]);
        bytes
    }

    fn webp_vp8x_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"RIFF\x00\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00".to_vec();
        let width = width - 1;
        let height = height - 1;
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(&[
            (width & 0xff) as u8,
            ((width >> 8) & 0xff) as u8,
            ((width >> 16) & 0xff) as u8,
            (height & 0xff) as u8,
            ((height >> 8) & 0xff) as u8,
            ((height >> 16) & 0xff) as u8,
        ]);
        bytes
    }
}
