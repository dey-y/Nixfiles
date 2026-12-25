use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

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
            if let Some(val) = parsed.colours.get(*key) {
                if !val.trim().is_empty() {
                    return normalize_hex(val);
                }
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
    if let Some(extra) = user_css {
        if !extra.trim().is_empty() {
            out.push_str("\n/* Usuario (~/.config/nixfile/style.css) */\n");
            out.push_str(extra);
        }
    }
    out
}

pub fn load_combined_css(default_css: &str) -> String {
    let palette = load_palette();
    let user_css = user_css_path().and_then(|p| fs::read_to_string(p).ok());
    build_css(default_css, &palette, user_css.as_deref())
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
        let css = build_css("window { color: @nf_text; }", &ThemePalette::default(), Some("window { opacity: 0.9; }"));
        assert!(css.contains("@define-color nf_primary #89b4fa;"));
        assert!(css.contains("window { opacity: 0.9; }"));
    }
}
