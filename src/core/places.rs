use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub label: String,
    pub path: PathBuf,
    pub icon: &'static str,
}

pub fn default_places() -> Vec<Place> {
    let mut places = Vec::new();

    if let Some(home) = dirs::home_dir() {
        places.push(Place {
            label: "Inicio".to_string(),
            path: home.clone(),
            icon: "user-home-symbolic",
        });

        for (label, rel, icon) in [
            ("Workspace", "Workspace", "folder-code-symbolic"),
            ("Descargas", "Descargas", "folder-download-symbolic"),
            ("Downloads", "Downloads", "folder-download-symbolic"),
            ("Imágenes", "Imágenes", "folder-pictures-symbolic"),
            ("Pictures", "Pictures", "folder-pictures-symbolic"),
            ("Documentos", "Documentos", "folder-documents-symbolic"),
        ] {
            let p = home.join(rel);
            if p.is_dir() && !places.iter().any(|existing| existing.path == p) {
                places.push(Place {
                    label: label.to_string(),
                    path: p,
                    icon,
                });
            }
        }
    }

    let datos = PathBuf::from("/mnt/datos");
    if datos.is_dir() {
        places.push(Place {
            label: "Datos".to_string(),
            path: datos,
            icon: "drive-harddisk-symbolic",
        });
    }

    places
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_at_least_home_place() {
        let places = default_places();
        assert!(!places.is_empty());
    }
}
