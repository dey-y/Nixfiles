use notify::{EventKind, RecursiveMode, Watcher};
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

#[derive(Debug, Clone, PartialEq)]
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
    if parsed.colours.is_empty() {
        return None;
    }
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

pub struct ThemeUpdate {
    pub css: String,
    pub palette: ThemePalette,
    pub icon_theme: &'static str,
}

pub struct ThemeWatcher {
    receiver: Receiver<ThemeUpdate>,
    stop: mpsc::Sender<Signal>,
}

enum Signal {
    Reload,
    Stop,
}

impl Drop for ThemeWatcher {
    fn drop(&mut self) {
        let _ = self.stop.send(Signal::Stop);
    }
}

impl ThemeWatcher {
    pub fn spawn_with_notifier(
        default_css: &'static str,
        icon_dirs: Vec<PathBuf>,
        on_ready: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::watch(
            default_css,
            icon_dirs,
            [caelestia_scheme_path(), user_css_path()],
            on_ready,
        )
    }

    fn watch(
        default_css: &'static str,
        icon_dirs: Vec<PathBuf>,
        paths: [Option<PathBuf>; 2],
        on_ready: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let (stop, signals) = mpsc::channel();
        let events = stop.clone();
        thread::Builder::new()
            .name("nixfile-theme-watcher".into())
            .spawn(move || {
                let watched = paths.clone();
                let mut watcher =
                    notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                        if let Ok(event) = result
                            && (matches!(event.kind, EventKind::Access(_))
                                || !event
                                    .paths
                                    .iter()
                                    .any(|p| watched.iter().flatten().any(|w| w == p)))
                        {
                            return;
                        }
                        let _ = events.send(Signal::Reload);
                    })
                    .ok();
                if let Some(w) = watcher.as_mut() {
                    for dir in paths.iter().flatten().filter_map(|p| p.parent()) {
                        let _ = w.watch(dir, RecursiveMode::NonRecursive);
                    }
                }

                // Keep the last complete palette across truncate/write and rename gaps.
                let mut palette = ThemePalette::default();
                let mut last = None;
                loop {
                    if let Some(next) = paths[0].as_deref().and_then(load_palette_from_path) {
                        palette = next;
                    }
                    let extra = paths[1].as_ref().and_then(|p| fs::read_to_string(p).ok());
                    let state = (palette.clone(), extra);
                    if last.as_ref() != Some(&state) {
                        let css = build_css(default_css, &palette, state.1.as_deref());
                        let icon_theme = choose_icon_theme(&palette.mode, &icon_dirs);
                        if sender
                            .send(ThemeUpdate {
                                css,
                                palette: palette.clone(),
                                icon_theme,
                            })
                            .is_err()
                        {
                            break;
                        }
                        on_ready();
                        last = Some(state);
                    }
                    // Recover missed events and directories created after launch.
                    match signals.recv_timeout(Duration::from_secs(2)) {
                        Ok(Signal::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Ok(Signal::Reload) => {
                            thread::sleep(Duration::from_millis(80));
                            if signals.try_iter().any(|s| matches!(s, Signal::Stop)) {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            })
            .expect("theme worker");
        Self { receiver, stop }
    }

    pub fn try_recv_latest(&self) -> Option<ThemeUpdate> {
        self.receiver.try_iter().last()
    }
}

fn choose_icon_theme(mode: &str, dirs: &[PathBuf]) -> &'static str {
    let preferred = super::icons::icon_theme_for_mode(mode);
    let fallback = if mode.eq_ignore_ascii_case("dark") {
        "Papirus-Dark"
    } else {
        "Papirus-Light"
    };
    [preferred, "WhiteSur", fallback]
        .into_iter()
        .find(|name| dirs.iter().any(|d| d.join(name).is_dir()))
        .unwrap_or(preferred)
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
        let watcher = ThemeWatcher::watch(
            "window { color: @nf_text; }",
            vec![],
            [None, None],
            Arc::new(|| {}),
        );
        let update = watcher
            .receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        assert!(update.css.contains("@define-color nf_text"));
        assert!(update.css.contains("window { color: @nf_text; }"));
    }

    #[test]
    fn recovers_when_caelestia_starts_after_the_window() {
        let dir = std::env::temp_dir().join(format!("nixfile-late-theme-{}", std::process::id()));
        let path = dir.join("scheme.json");
        let watcher = ThemeWatcher::watch("", vec![], [Some(path.clone()), None], Arc::new(|| {}));
        let next = || {
            watcher
                .receiver
                .recv_timeout(Duration::from_secs(4))
                .unwrap()
        };
        assert_eq!(next().palette, ThemePalette::default());
        fs::create_dir(&dir).unwrap();
        fs::write(&path, r#"{"colours":{"primary":"abcdef"}}"#).unwrap();
        assert_eq!(next().palette.primary, "#abcdef");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reloads_atomic_replacements_and_ignores_reads() {
        let dir = std::env::temp_dir().join(format!("nixfile-theme-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scheme.json");
        fs::write(&path, r#"{"mode":"light","colours":{"primary":"123456"}}"#).unwrap();
        let watcher = ThemeWatcher::watch(
            "window { color: @nf_text; }",
            vec![],
            [Some(path.clone()), None],
            Arc::new(|| {}),
        );
        let next = || {
            watcher
                .receiver
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
        };
        let first = next();
        assert_eq!(first.palette.mode, "light");
        assert_eq!(first.palette.primary, "#123456");
        // Wallpaper changes can keep the same mode.
        fs::write(&path, r#"{"mode":"light","colours":{"primary":"fedcba"}}"#).unwrap();
        let accent = next();
        assert_eq!(accent.palette.mode, "light");
        assert!(accent.css.contains("nf_primary #fedcba"));
        fs::write(&path, "{").unwrap();
        assert!(
            watcher
                .receiver
                .recv_timeout(Duration::from_millis(200))
                .is_err()
        );
        let tmp = dir.join("new");
        fs::write(&tmp, r#"{"mode":"dark","colours":{"primary":"abcdef"}}"#).unwrap();
        fs::rename(tmp, &path).unwrap();
        let second = next();
        assert_eq!(second.palette.mode, "dark");
        assert!(second.css.contains("nf_primary #abcdef"));
        assert!(second.css.contains("window { color: @nf_text; }"));
        fs::read(&path).unwrap();
        assert!(
            watcher
                .receiver
                .recv_timeout(Duration::from_millis(200))
                .is_err()
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
