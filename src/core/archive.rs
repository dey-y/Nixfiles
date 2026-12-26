use crate::core::fs_ops::{FileEntry, SortField, SortOrder, sort_entries};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    Tar,
}

pub fn archive_kind(path: &Path) -> Option<ArchiveKind> {
    let lower = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".zip") {
        Some(ArchiveKind::Zip)
    } else if lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".txz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tbz2")
        || lower.ends_with(".tar.zst")
    {
        Some(ArchiveKind::Tar)
    } else {
        None
    }
}

pub fn is_supported_archive(path: &Path) -> bool {
    archive_kind(path).is_some()
}

/// Resolves a normal or virtual archive path (e.g. `/tmp/demo.zip/src/ui`)
/// into `(archive_file, inner_relative_dir)`.
pub fn resolve_archive_path(path: &Path) -> Option<(PathBuf, String)> {
    for ancestor in path.ancestors() {
        if ancestor.is_file() && is_supported_archive(ancestor) {
            let rel = path
                .strip_prefix(ancestor)
                .ok()
                .map(|p| {
                    p.to_string_lossy()
                        .replace('\\', "/")
                        .trim_matches('/')
                        .to_string()
                })
                .unwrap_or_default();
            return Some((ancestor.to_path_buf(), rel));
        }
    }
    None
}

pub fn list_archive_directory(
    archive: &Path,
    inner_dir: &str,
    show_hidden: bool,
    sort_field: SortField,
    sort_order: SortOrder,
) -> Result<Vec<FileEntry>, String> {
    let kind = archive_kind(archive)
        .ok_or_else(|| format!("Formato de archivo no soportado: {}", archive.display()))?;

    let raw_entries = match kind {
        ArchiveKind::Zip => list_zip_members(archive)?,
        ArchiveKind::Tar => list_tar_members(archive)?,
    };

    let mut entries = build_virtual_entries(archive, inner_dir, &raw_entries, show_hidden);
    sort_entries(&mut entries, sort_field, sort_order);
    Ok(entries)
}

fn list_zip_members(archive: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("unzip")
        .args(["-Z", "-1"])
        .arg(archive)
        .output()
        .map_err(|err| format!("No se pudo ejecutar unzip: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("No se pudo leer {}", archive.display())
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

fn list_tar_members(archive: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("tar")
        .args(["-tf"])
        .arg(archive)
        .output()
        .map_err(|err| format!("No se pudo ejecutar tar: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("No se pudo leer {}", archive.display())
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

pub fn build_virtual_entries(
    archive: &Path,
    inner_dir: &str,
    raw_members: &[String],
    show_hidden: bool,
) -> Vec<FileEntry> {
    let prefix = inner_dir.trim_matches('/');
    let prefix_with_slash = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix}/")
    };

    // Map child name -> is_dir (a folder wins over file if both appear).
    let mut children: BTreeMap<String, bool> = BTreeMap::new();

    for raw in raw_members {
        let cleaned = raw
            .trim()
            .trim_start_matches("./")
            .trim_start_matches('/');
        if cleaned.is_empty() || cleaned.contains("..") {
            continue;
        }
        let trailing_slash = cleaned.ends_with('/');
        let normalized = cleaned.trim_end_matches('/');
        if normalized.is_empty() {
            continue;
        }

        let rest = if prefix_with_slash.is_empty() {
            normalized
        } else if let Some(stripped) = normalized.strip_prefix(&prefix_with_slash) {
            stripped
        } else {
            continue;
        };

        if rest.is_empty() {
            continue;
        }

        let (child_name, is_dir) = match rest.split_once('/') {
            Some((first, _)) => (first, true),
            None => (rest, trailing_slash),
        };

        if child_name.is_empty() {
            continue;
        }
        let is_hidden = child_name.starts_with('.');
        if !show_hidden && is_hidden {
            continue;
        }

        children
            .entry(child_name.to_string())
            .and_modify(|existing_dir| *existing_dir |= is_dir)
            .or_insert(is_dir);
    }

    let base_virtual = if prefix.is_empty() {
        archive.to_path_buf()
    } else {
        archive.join(prefix)
    };

    children
        .into_iter()
        .map(|(name, is_dir)| {
            let is_hidden = name.starts_with('.');
            FileEntry {
                path: base_virtual.join(&name),
                name,
                is_dir,
                is_hidden,
                size_bytes: 0,
                modified: None,
            }
        })
        .collect()
}

pub fn extract_archive_to_folder(archive: &Path) -> Result<PathBuf, String> {
    let kind = archive_kind(archive)
        .ok_or_else(|| format!("Formato no soportado: {}", archive.display()))?;
    let parent = archive.parent().unwrap_or_else(|| Path::new("."));
    let stem = archive_stem(archive);
    let dest = unique_extract_dir(parent, &stem);
    fs::create_dir_all(&dest)
        .map_err(|err| format!("No se pudo crear carpeta destino {}: {err}", dest.display()))?;

    // Validate members against ZipSlip before extracting.
    let members = match kind {
        ArchiveKind::Zip => list_zip_members(archive)?,
        ArchiveKind::Tar => list_tar_members(archive)?,
    };
    let mut unsafe_seen = HashSet::new();
    for m in &members {
        let trimmed = m.trim();
        if trimmed.starts_with('/') || trimmed.split('/').any(|part| part == "..") {
            unsafe_seen.insert(trimmed.to_string());
        }
    }
    if !unsafe_seen.is_empty() {
        let _ = fs::remove_dir_all(&dest);
        return Err("Extracción cancelada: el archivo contiene rutas inseguras (.. o /)".to_string());
    }

    let status = match kind {
        ArchiveKind::Zip => Command::new("unzip")
            .args(["-q", "-o"])
            .arg(archive)
            .arg("-d")
            .arg(&dest)
            .status()
            .map_err(|err| format!("No se pudo ejecutar unzip: {err}"))?,
        ArchiveKind::Tar => Command::new("tar")
            .args(["-xf"])
            .arg(archive)
            .arg("-C")
            .arg(&dest)
            .status()
            .map_err(|err| format!("No se pudo ejecutar tar: {err}"))?,
    };

    if !status.success() {
        return Err(format!("Error al extraer {}", archive.display()));
    }

    Ok(dest)
}

fn archive_stem(archive: &Path) -> String {
    let name = archive
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "extraido".to_string());
    for ext in [
        ".tar.gz",
        ".tar.xz",
        ".tar.bz2",
        ".tar.zst",
        ".tgz",
        ".txz",
        ".tbz2",
        ".tar",
        ".zip",
    ] {
        if name.to_ascii_lowercase().ends_with(ext) {
            let trimmed = &name[..name.len() - ext.len()];
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    name
}

fn unique_extract_dir(parent: &Path, stem: &str) -> PathBuf {
    let base = parent.join(stem);
    if !base.exists() {
        return base;
    }
    for n in 1.. {
        let candidate = parent.join(format!("{stem} ({n})"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("extract dir range exhausted")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_supported_archive_extensions() {
        assert_eq!(archive_kind(Path::new("/tmp/a.zip")), Some(ArchiveKind::Zip));
        assert_eq!(
            archive_kind(Path::new("/tmp/backup.tar.gz")),
            Some(ArchiveKind::Tar)
        );
        assert_eq!(
            archive_kind(Path::new("/tmp/data.TAR.ZST")),
            Some(ArchiveKind::Tar)
        );
        assert_eq!(archive_kind(Path::new("/tmp/notes.txt")), None);
    }

    #[test]
    fn builds_virtual_directory_tree_and_filters_hidden_and_zipslip() {
        let members = vec![
            "src/".to_string(),
            "src/main.rs".to_string(),
            "src/core/mod.rs".to_string(),
            "README.md".to_string(),
            ".hidden".to_string(),
            "../evil.txt".to_string(),
        ];

        let root_entries =
            build_virtual_entries(Path::new("/tmp/app.zip"), "", &members, false);
        assert_eq!(root_entries.len(), 2);
        assert!(root_entries.iter().any(|e| e.name == "src" && e.is_dir));
        assert!(root_entries.iter().any(|e| e.name == "README.md" && !e.is_dir));

        let src_entries =
            build_virtual_entries(Path::new("/tmp/app.zip"), "src", &members, false);
        assert_eq!(src_entries.len(), 2);
        assert!(src_entries.iter().any(|e| e.name == "core" && e.is_dir));
        assert!(src_entries.iter().any(|e| e.name == "main.rs" && !e.is_dir));
    }
}
