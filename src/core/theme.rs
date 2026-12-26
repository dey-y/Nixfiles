use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Deserialize)]
struct CaelestiaFile {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    colours: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct ThemePalette {
    pub mode: String,
    pub bg: String,
    pub surface: String,
    pub surface_alt: String,
    pub text: String,
    pub muted: String,
    pub primary: String,
    pub on_primary: String,
    pub border: String,
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self {
            mode: "dark".to_string(),
            bg: "#14161c".to_string(),
            surface: "#1c1f28".to_string(),
            surface_alt: "#252936".to_string(),
            text: "#e6e9f2".to_string(),
            muted: "#9aa2b6".to_string(),
            primary: "#89b4fa".to_string(),
            on_primary: "#111318".to_string(),
            border: "#32384a".to_string(),
        }
    }
}

pub fn caelestia_scheme_path() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .map(|base| base.join("caelestia").join("scheme.json"))
}

pub fn user_css_path() -> Option<PathBuf> {
    dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .map(|base| base.join("nixfile").join("style.css"))
}

pub fn load_palette() -> ThemePalette {
    let Some(path) = caelestia_scheme_path() else {
        return ThemePalette::default();
    };
    load_palette_from_path(&path).unwrap_or_default()
}

pub fn load_palette_from_path(path: &Path) -> Option<ThemePalette> {
    let raw = fs::read_to_string(path).ok()?;
    parse_caelestia_json(&raw)
}

fn normalize_hex(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('#') {
        trimmed.to_string()
    } else {
        format!("#{trimmed}")
    }
}

pub fn parse_caelestia_json(raw: &str) -> Option<ThemePalette> {
    let parsed: CaelestiaFile = serde_json::from_str(raw).ok()?;
    let mut palette = ThemePalette::default();
    if !parsed.mode.is_empty() {
        palette.mode = parsed.mode;
    }

    let get = |keys: &[&str], fallback: &str| -> String {
        for key in keys {
            if let Some(val) = parsed.colours.get(*key)
                && !val.trim().is_empty()
            {
                return normalize_hex(val);
            }
        }
        fallback.to_string()
    };

    palette.bg = get(&["background", "surface", "base"], &palette.bg);
    palette.surface = get(
        &["surfaceContainer", "surfaceContainerLow", "surface"],
        &palette.surface,
    );
    palette.surface_alt = get(
        &["surfaceContainerHigh", "surfaceContainerHighest"],
        &palette.surface_alt,
    );
    palette.text = get(&["onSurface", "onBackground", "text"], &palette.text);
    palette.muted = get(&["onSurfaceVariant", "outline"], &palette.muted);
    palette.primary = get(&["primary", "accent"], &palette.primary);
    palette.on_primary = get(&["onPrimary"], &palette.on_primary);
    palette.border = get(&["outlineVariant", "outline"], &palette.border);

    Some(palette)
}

pub fn build_css(default_css: &str, palette: &ThemePalette, user_css: Option<&str>) -> String {
    let vars = format!(
        "@define-color nf_bg {};\n\
         @define-color nf_surface {};\n\
         @define-color nf_surface_alt {};\n\
         @define-color nf_text {};\n\
         @define-color nf_muted {};\n\
         @define-color nf_primary {};\n\
         @define-color nf_on_primary {};\n\
         @define-color nf_border {};\n\n",
        palette.bg,
        palette.surface,
        palette.surface_alt,
        palette.text,
        palette.muted,
        palette.primary,
        palette.on_primary,
        palette.border
    );

    let mut out = String::with_capacity(vars.len() + default_css.len() + 256);
    out.push_str(&vars);
    out.push_str(default_css);
    if let Some(extra) = user_css
        && !extra.trim().is_empty()
    {
        out.push_str("\n/* Usuario (~/.config/nixfile/style.css) */\n");
        out.push_str(extra);
    }
    out
}

pub fn load_combined_css(default_css: &str) -> String {
    let palette = load_palette();
    let user_css = user_css_path().and_then(|p| fs::read_to_string(p).ok());
    build_css(default_css, &palette, user_css.as_deref())
}

pub struct ThemeWatcher {
    receiver: Receiver<String>,
}

impl ThemeWatcher {
    #[cfg(test)]
    pub fn spawn(default_css: &'static str) -> Self {
        Self::spawn_with_notifier(default_css, Arc::new(|| {}))
    }

    pub fn spawn_with_notifier(
        default_css: &'static str,
        on_ready: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let receiver = spawn_theme_watcher_with_notifier(default_css, on_ready);
        Self { receiver }
    }

    pub fn try_recv_latest(&self) -> Option<String> {
        let mut latest = None;
        while let Ok(css) = self.receiver.try_recv() {
            latest = Some(css);
        }
        latest
    }
}

fn spawn_theme_watcher_with_notifier(
    default_css: impl Into<String>,
    on_ready: Arc<dyn Fn() + Send + Sync>,
) -> Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    let default_css = default_css.into();
    let _ = sender.send(load_combined_css(&default_css));
    on_ready();
    spawn_theme_thread(default_css, sender, on_ready);
    receiver
}

fn spawn_theme_thread(
    default_css: String,
    sender: mpsc::Sender<String>,
    on_ready: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = thread::Builder::new()
        .name("nixfile-theme-watcher".to_string())
        .spawn(move || watch_theme_files(default_css, sender, on_ready));
}

fn watch_theme_files(
    default_css: String,
    sender: mpsc::Sender<String>,
    on_ready: Arc<dyn Fn() + Send + Sync>,
) {
    let scheme_path = caelestia_scheme_path();
    let user_css_path = user_css_path();
    let watched_files = [scheme_path.as_deref(), user_css_path.as_deref()];
    let parent_dirs = watched_files
        .iter()
        .filter_map(|path| path.and_then(Path::parent))
        .filter(|path| path.is_dir())
        .map(Path::to_path_buf)
        .fold(Vec::<PathBuf>::new(), |mut dirs, path| {
            if !dirs.contains(&path) {
                dirs.push(path);
            }
            dirs
        });

    let (event_sender, event_receiver) = mpsc::channel::<notify::Result<Event>>();
    let Ok(mut watcher) = notify::recommended_watcher(move |event| {
        let _ = event_sender.send(event);
    }) else {
        return;
    };

    if watch_parent_dirs(&mut watcher, &parent_dirs).is_err() {
        return;
    }

    while let Ok(first_event) = event_receiver.recv() {
        let relevant = first_event
            .as_ref()
            .map(|event| event_is_relevant(event, &watched_files))
            .unwrap_or(false);
        if !relevant {
            continue;
        }

        // Caelestia and most editors write through a temporary file + rename.
        // Coalesce the burst so GTK receives one complete stylesheet only.
        while event_receiver
            .recv_timeout(Duration::from_millis(120))
            .is_ok()
        {}
        if sender.send(load_combined_css(&default_css)).is_err() {
            break;
        }
        on_ready();
    }
}

fn watch_parent_dirs(watcher: &mut RecommendedWatcher, dirs: &[PathBuf]) -> notify::Result<()> {
    for directory in dirs {
        watcher.watch(directory, RecursiveMode::NonRecursive)?;
    }
    Ok(())
}

fn event_is_relevant(event: &Event, watched_files: &[Option<&Path>]) -> bool {
    if event.paths.is_empty() {
        return true;
    }
    event.paths.iter().any(|changed| {
        watched_files.iter().flatten().any(|watched| {
            changed == watched
                || changed.file_name().is_some()
                    && changed.parent() == watched.parent()
                    && changed.file_name() == watched.file_name()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_caelestia_scheme_without_hash_prefix() {
        let sample = r##"{
            "mode": "dark",
            "colours": {
                "background": "11121a",
                "surfaceContainer": "1b1d29",
                "onSurface": "#eef1fa",
                "primary": "a6c8ff"
            }
        }"##;
        let p = parse_caelestia_json(sample).expect("valid caelestia json");
        assert_eq!(p.mode, "dark");
        assert_eq!(p.bg, "#11121a");
        assert_eq!(p.surface, "#1b1d29");
        assert_eq!(p.text, "#eef1fa");
        assert_eq!(p.primary, "#a6c8ff");
    }

    #[test]
    fn builds_css_with_defines_and_user_override() {
        let css = build_css(
            "window { color: @nf_text; }",
            &ThemePalette::default(),
            Some("window { opacity: 0.9; }"),
        );
        assert!(css.contains("@define-color nf_primary #89b4fa;"));
        assert!(css.contains("window { opacity: 0.9; }"));
    }

    #[test]
    fn watcher_delivers_initial_css_without_a_display() {
        let watcher = ThemeWatcher::spawn("window { color: @nf_text; }");
        let css = watcher.try_recv_latest().expect("CSS inicial");
        assert!(css.contains("@define-color nf_text"));
        assert!(css.contains("window { color: @nf_text; }"));
    }
}
