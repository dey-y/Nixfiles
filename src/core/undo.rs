use std::fs;
use std::path::{Path, PathBuf};

const MAX_UNDO_DEPTH: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoAction {
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    Move {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    Copy {
        created: Vec<PathBuf>,
    },
    BatchRename {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
}

impl UndoAction {
    pub fn description(&self) -> String {
        match self {
            Self::Rename { from, to } => format!(
                "Deshacer renombrado: {} → {}",
                file_name_or_path(to),
                file_name_or_path(from)
            ),
            Self::Move { pairs } => {
                format!("Deshacer movimiento de {} elemento(s)", pairs.len())
            }
            Self::Copy { created } => {
                format!("Deshacer copia de {} elemento(s)", created.len())
            }
            Self::BatchRename { pairs } => {
                format!("Deshacer renombrado masivo de {} elemento(s)", pairs.len())
            }
        }
    }

    pub fn refresh_dir(&self) -> Option<PathBuf> {
        match self {
            Self::Rename { from, .. } => from.parent().map(Path::to_path_buf),
            Self::Move { pairs } | Self::BatchRename { pairs } => pairs
                .first()
                .and_then(|(from, _)| from.parent())
                .map(Path::to_path_buf),
            Self::Copy { created } => created
                .first()
                .and_then(|p| p.parent())
                .map(Path::to_path_buf),
        }
    }
}

#[derive(Debug, Default)]
pub struct UndoStack {
    items: Vec<UndoAction>,
}

impl UndoStack {
    pub fn push(&mut self, action: UndoAction) {
        if self.items.len() >= MAX_UNDO_DEPTH {
            self.items.remove(0);
        }
        self.items.push(action);
    }

    pub fn pop(&mut self) -> Option<UndoAction> {
        self.items.pop()
    }
}

pub fn execute_undo(action: &UndoAction) -> Result<String, String> {
    match action {
        UndoAction::Rename { from, to } => {
            if !to.exists() {
                return Err(format!("Ya no existe {}", to.display()));
            }
            if from.exists() {
                return Err(format!(
                    "No se puede deshacer: ya existe {}",
                    from.display()
                ));
            }
            fs::rename(to, from)
                .map_err(|err| format!("Error al deshacer renombrado: {err}"))?;
            Ok(format!("Renombrado deshecho: {}", file_name_or_path(from)))
        }
        UndoAction::Move { pairs } => {
            for (from, to) in pairs.iter().rev() {
                if !to.exists() {
                    return Err(format!("Ya no existe {}", to.display()));
                }
                if from.exists() {
                    return Err(format!(
                        "No se puede devolver {}: el destino ya existe",
                        from.display()
                    ));
                }
                if let Err(err) = fs::rename(to, from) {
                    return Err(format!("Error al deshacer movimiento: {err}"));
                }
            }
            Ok(format!(
                "Movimiento deshecho ({} elemento(s))",
                pairs.len()
            ))
        }
        UndoAction::Copy { created } => {
            let existing: Vec<&Path> = created
                .iter()
                .map(PathBuf::as_path)
                .filter(|p| p.exists())
                .collect();
            if existing.is_empty() {
                return Err("Las copias ya no existen".to_string());
            }
            trash::delete_all(&existing)
                .map_err(|err| format!("Error al deshacer copia: {err}"))?;
            Ok(format!(
                "Copia deshecha ({} elemento(s) enviados a la papelera)",
                existing.len()
            ))
        }
        UndoAction::BatchRename { pairs } => {
            let mut reversed: Vec<(PathBuf, PathBuf)> = pairs
                .iter()
                .rev()
                .map(|(from, to)| (to.clone(), from.clone()))
                .collect();
            for (current, original) in &reversed {
                if !current.exists() {
                    return Err(format!("Ya no existe {}", current.display()));
                }
                let will_be_freed = reversed.iter().any(|(src, _)| src == original);
                if original.exists() && !will_be_freed {
                    return Err(format!(
                        "No se puede deshacer: ya existe {}",
                        original.display()
                    ));
                }
            }
            // Two-phase rename prevents collisions on swapped names.
            let mut temps = Vec::with_capacity(reversed.len());
            for (idx, (current, _)) in reversed.iter().enumerate() {
                let parent = current.parent().unwrap_or_else(|| Path::new("."));
                let tmp = parent.join(format!(
                    ".nixfile-undo-{}-{idx}.tmp",
                    std::process::id()
                ));
                fs::rename(current, &tmp)
                    .map_err(|err| format!("Error al preparar deshacer: {err}"))?;
                temps.push(tmp);
            }
            for (tmp, (_, original)) in temps.into_iter().zip(reversed.drain(..)) {
                fs::rename(&tmp, &original)
                    .map_err(|err| format!("Error al restaurar {}: {err}", original.display()))?;
            }
            Ok(format!(
                "Renombrado masivo deshecho ({} elemento(s))",
                pairs.len()
            ))
        }
    }
}

fn file_name_or_path(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("nixfile-undo-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn undo_stack_caps_depth_and_pops_lifo() {
        let mut stack = UndoStack::default();
        for i in 0..(MAX_UNDO_DEPTH + 5) {
            stack.push(UndoAction::Rename {
                from: PathBuf::from(format!("/tmp/a{i}")),
                to: PathBuf::from(format!("/tmp/b{i}")),
            });
        }
        assert_eq!(stack.items.len(), MAX_UNDO_DEPTH);
        let last = stack.pop().unwrap();
        assert_eq!(
            last,
            UndoAction::Rename {
                from: PathBuf::from(format!("/tmp/a{}", MAX_UNDO_DEPTH + 4)),
                to: PathBuf::from(format!("/tmp/b{}", MAX_UNDO_DEPTH + 4)),
            }
        );
    }

    #[test]
    fn executes_rename_and_move_undo_cleanly() {
        let root = tmp_dir("ops");
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        fs::write(&b, b"hola").unwrap();

        execute_undo(&UndoAction::Rename {
            from: a.clone(),
            to: b.clone(),
        })
        .unwrap();
        assert!(a.exists());
        assert!(!b.exists());

        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        let moved = sub.join("a.txt");
        fs::rename(&a, &moved).unwrap();

        execute_undo(&UndoAction::Move {
            pairs: vec![(a.clone(), moved.clone())],
        })
        .unwrap();
        assert!(a.exists());
        assert!(!moved.exists());

        fs::remove_dir_all(root).unwrap();
    }
}
