use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchRenameSpec {
    pub find: String,
    pub replace: String,
    pub prefix: String,
    pub suffix: String,
    pub use_numbering: bool,
    pub start_number: u32,
    pub padding: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRenamePreview {
    pub from: PathBuf,
    pub to: PathBuf,
    pub new_name: String,
    pub changed: bool,
    pub conflict: Option<String>,
}

pub fn build_batch_rename_plan(
    sources: &[PathBuf],
    spec: &BatchRenameSpec,
) -> Vec<BatchRenamePreview> {
    let mut planned: Vec<BatchRenamePreview> = Vec::with_capacity(sources.len());
    let mut seen_targets: HashSet<PathBuf> = HashSet::new();
    let source_set: HashSet<&Path> = sources.iter().map(PathBuf::as_path).collect();

    for (idx, src) in sources.iter().enumerate() {
        let orig_name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let is_dir = src.is_dir();
        let new_name = compute_new_name(&orig_name, is_dir, idx, spec);
        let parent = src.parent().unwrap_or_else(|| Path::new("."));
        let to = parent.join(&new_name);
        let changed = to != *src;

        let conflict = if new_name.trim().is_empty() || new_name.contains('/') {
            Some("Nombre inválido".to_string())
        } else if !seen_targets.insert(to.clone()) {
            Some("Nombre duplicado".to_string())
        } else if changed && to.exists() && !source_set.contains(to.as_path()) {
            Some("Ya existe en la carpeta".to_string())
        } else {
            None
        };

        planned.push(BatchRenamePreview {
            from: src.clone(),
            to,
            new_name,
            changed,
            conflict,
        });
    }

    planned
}

fn compute_new_name(orig: &str, is_dir: bool, idx: usize, spec: &BatchRenameSpec) -> String {
    let replaced = if spec.find.is_empty() {
        orig.to_string()
    } else {
        orig.replace(&spec.find, &spec.replace)
    };

    let (stem, ext) = if is_dir {
        (replaced.as_str(), None)
    } else {
        split_stem_ext(&replaced)
    };

    let number_part = if spec.use_numbering {
        let num = spec.start_number.saturating_add(idx as u32);
        let width = spec.padding.clamp(1, 6);
        format!("_{num:0width$}")
    } else {
        String::new()
    };

    let combined_stem = format!("{}{}{}{}", spec.prefix, stem, spec.suffix, number_part);
    match ext {
        Some(ext) => format!("{combined_stem}.{ext}"),
        None => combined_stem,
    }
}

fn split_stem_ext(name: &str) -> (&str, Option<&str>) {
    if let Some(dot) = name.rfind('.')
        && dot > 0
        && dot + 1 < name.len()
    {
        return (&name[..dot], Some(&name[dot + 1..]));
    }
    (name, None)
}

pub fn execute_batch_rename(pairs: &[(PathBuf, PathBuf)]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let active: Vec<(PathBuf, PathBuf)> = pairs
        .iter()
        .filter(|(from, to)| from != to)
        .cloned()
        .collect();
    if active.is_empty() {
        return Ok(Vec::new());
    }

    let source_set: HashSet<&Path> = active.iter().map(|(from, _)| from.as_path()).collect();
    let mut targets: HashSet<&Path> = HashSet::new();
    for (from, to) in &active {
        if !from.exists() {
            return Err(format!("No existe {}", from.display()));
        }
        if !targets.insert(to.as_path()) {
            return Err(format!("Destino duplicado: {}", to.display()));
        }
        if to.exists() && !source_set.contains(to.as_path()) {
            return Err(format!("Ya existe {}", to.display()));
        }
    }

    // Two-phase rename via unique temporary names prevents swap/chain collisions.
    let mut temps = Vec::with_capacity(active.len());
    for (idx, (from, _)) in active.iter().enumerate() {
        let parent = from.parent().unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(
            ".nixfile-batch-{}-{idx}.tmp",
            std::process::id()
        ));
        fs::rename(from, &tmp)
            .map_err(|err| format!("No se pudo renombrar {}: {err}", from.display()))?;
        temps.push(tmp);
    }

    for (tmp, (_, to)) in temps.into_iter().zip(active.iter()) {
        fs::rename(&tmp, to)
            .map_err(|err| format!("No se pudo mover a {}: {err}", to.display()))?;
    }

    Ok(active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn previews_replace_prefix_suffix_and_numbering_preserving_extension() {
        let sources = vec![
            PathBuf::from("/tmp/foto IMG.jpg"),
            PathBuf::from("/tmp/foto IMG2.jpg"),
        ];
        let spec = BatchRenameSpec {
            find: "IMG".to_string(),
            replace: "viaje".to_string(),
            prefix: "2026_".to_string(),
            suffix: "_hd".to_string(),
            use_numbering: true,
            start_number: 1,
            padding: 2,
        };

        let plan = build_batch_rename_plan(&sources, &spec);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].new_name, "2026_foto viaje_hd_01.jpg");
        assert_eq!(plan[1].new_name, "2026_foto viaje2_hd_02.jpg");
        assert!(plan.iter().all(|p| p.conflict.is_none()));
    }

    #[test]
    fn executes_two_phase_swap_rename_without_collision() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("nixfile-batch-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        fs::write(&a, b"A").unwrap();
        fs::write(&b, b"B").unwrap();

        let moved = execute_batch_rename(&[(a.clone(), b.clone()), (b.clone(), a.clone())]).unwrap();
        assert_eq!(moved.len(), 2);
        assert_eq!(fs::read_to_string(&a).unwrap(), "B");
        assert_eq!(fs::read_to_string(&b).unwrap(), "A");

        fs::remove_dir_all(dir).unwrap();
    }
}
