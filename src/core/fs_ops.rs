use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_hidden: bool,
    pub size_bytes: u64,
    pub modified: Option<SystemTime>,
}

/// Lee un directorio sin depender de GTK. Pensado para ejecutarse siempre en un hilo worker.
pub fn list_directory(dir: &Path, show_hidden: bool) -> Result<Vec<FileEntry>, String> {
    let read_dir = fs::read_dir(dir)
        .map_err(|e| format!("No se pudo abrir {}: {e}", dir.display()))?;

    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let is_hidden = name.starts_with('.');
        if !show_hidden && is_hidden {
            continue;
        }

        let path = item.path();
        let meta = item.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size_bytes = if is_dir {
            0
        } else {
            meta.as_ref().map(|m| m.len()).unwrap_or(0)
        };
        let modified = meta.and_then(|m| m.modified().ok());

        entries.push(FileEntry {
            name,
            path,
            is_dir,
            is_hidden,
            size_bytes,
            modified,
        });
    }

    // Carpetas primero, luego orden alfabético insensible a mayúsculas
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_directories_before_files_and_filters_hidden() {
        let tmp = std::env::temp_dir().join(format!("nixfile-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("zeta_dir")).unwrap();
        fs::write(tmp.join("alpha.txt"), b"hola").unwrap();
        fs::write(tmp.join(".oculto"), b"secreto").unwrap();

        let visible = list_directory(&tmp, false).unwrap();
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].name, "zeta_dir");
        assert!(visible[0].is_dir);
        assert_eq!(visible[1].name, "alpha.txt");

        let all = list_directory(&tmp, true).unwrap();
        assert_eq!(all.len(), 3);

        let _ = fs::remove_dir_all(&tmp);
    }
}
