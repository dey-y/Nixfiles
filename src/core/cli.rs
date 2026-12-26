use clap::Parser;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppMode {
    Manager,
    PickFile,
    PickFiles,
    PickDir,
    Save { suggested_name: String },
}

impl AppMode {
    pub fn is_picker(&self) -> bool {
        !matches!(self, Self::Manager)
    }

    pub fn badge_label(&self) -> &'static str {
        match self {
            Self::Manager => "Gestor",
            Self::PickFile => "Seleccionar archivo",
            Self::PickFiles => "Seleccionar archivos",
            Self::PickDir => "Seleccionar carpeta",
            Self::Save { .. } => "Guardar como",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LaunchConfig {
    pub mode: AppMode,
    pub start_dir: PathBuf,
    pub out_file: Option<PathBuf>,
    pub daemon: bool,
}

#[derive(Debug, Parser)]
#[command(
    name = "nixfile",
    version,
    about = "Gestor de archivos y selector 2-en-1"
)]
struct RawCli {
    /// Carpeta inicial en modo gestor
    path: Option<PathBuf>,

    /// Modo selector: elegir un archivo
    #[arg(long, conflicts_with_all = ["pick_files", "pick_dir", "save"])]
    pick_file: bool,

    /// Modo selector: elegir uno o varios archivos
    #[arg(long, conflicts_with_all = ["pick_file", "pick_dir", "save"])]
    pick_files: bool,

    /// Modo selector: elegir una carpeta
    #[arg(long, conflicts_with_all = ["pick_file", "pick_files", "save"])]
    pick_dir: bool,

    /// Modo selector: guardar archivo con nombre sugerido
    #[arg(long, value_name = "NOMBRE", conflicts_with_all = ["pick_file", "pick_files", "pick_dir"])]
    save: Option<String>,

    /// Ruta donde escribir las selecciones (una por línea) en modo selector
    #[arg(long, value_name = "ARCHIVO")]
    out: Option<PathBuf>,

    /// Directorio inicial explícito (útil desde el portal)
    #[arg(long, value_name = "DIR")]
    start_dir: Option<PathBuf>,

    /// Ejecutar en segundo plano para apertura instantánea (< 25 ms)
    #[arg(long, conflicts_with_all = ["pick_file", "pick_files", "pick_dir", "save"])]
    daemon: bool,
}

impl LaunchConfig {
    pub fn from_env() -> Self {
        Self::from_args(std::env::args_os())
    }

    pub fn from_args<I, T>(iter: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let raw = RawCli::parse_from(iter);

        let mode = if raw.pick_file {
            AppMode::PickFile
        } else if raw.pick_files {
            AppMode::PickFiles
        } else if raw.pick_dir {
            AppMode::PickDir
        } else if let Some(suggested_name) = raw.save {
            AppMode::Save { suggested_name }
        } else {
            AppMode::Manager
        };

        let start_dir = resolve_start_dir(raw.start_dir.or(raw.path));

        Self {
            mode,
            start_dir,
            out_file: raw.out,
            daemon: raw.daemon,
        }
    }

    pub fn try_from_args<I, T>(iter: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let raw = RawCli::try_parse_from(iter)?;
        let mode = if raw.pick_file {
            AppMode::PickFile
        } else if raw.pick_files {
            AppMode::PickFiles
        } else if raw.pick_dir {
            AppMode::PickDir
        } else if let Some(suggested_name) = raw.save {
            AppMode::Save { suggested_name }
        } else {
            AppMode::Manager
        };
        let start_dir = resolve_start_dir(raw.start_dir.or(raw.path));
        Ok(Self {
            mode,
            start_dir,
            out_file: raw.out,
            daemon: raw.daemon,
        })
    }
}

fn resolve_start_dir(candidate: Option<PathBuf>) -> PathBuf {
    if let Some(path) = candidate {
        if path.is_dir() {
            return path.canonicalize().unwrap_or(path);
        }
        if let Some(parent) = path.parent()
            && parent.is_dir()
        {
            return parent
                .canonicalize()
                .unwrap_or_else(|_| parent.to_path_buf());
        }
    }

    dirs::home_dir()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manager_mode_by_default() {
        let cfg = LaunchConfig::from_args(["nixfile", "/tmp"]);
        assert_eq!(cfg.mode, AppMode::Manager);
        assert!(!cfg.mode.is_picker());
        assert!(cfg.out_file.is_none());
    }

    #[test]
    fn parses_pick_files_and_save_modes() {
        let pick = LaunchConfig::from_args([
            "nixfile",
            "--pick-files",
            "--out",
            "/tmp/nixfile-choice",
            "--start-dir",
            "/tmp",
        ]);
        assert_eq!(pick.mode, AppMode::PickFiles);
        assert!(pick.mode.is_picker());
        assert_eq!(pick.out_file, Some(PathBuf::from("/tmp/nixfile-choice")));

        let save = LaunchConfig::from_args([
            "nixfile",
            "--save",
            "informe.pdf",
            "--out",
            "/tmp/nixfile-save",
        ]);
        assert_eq!(
            save.mode,
            AppMode::Save {
                suggested_name: "informe.pdf".to_string()
            }
        );
    }

    #[test]
    fn parses_daemon_mode() {
        let daemon = LaunchConfig::from_args(["nixfile", "--daemon"]);
        assert_eq!(daemon.mode, AppMode::Manager);
        assert!(daemon.daemon);
    }
}
