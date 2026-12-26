use crate::core::cli::AppMode;
use crate::core::fs_ops::FileEntry;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, Entry, Label, Orientation};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub struct PickerBar {
    root: GtkBox,
    mode: AppMode,
    summary_label: Label,
    save_entry: Option<Entry>,
    confirm_btn: Button,
    current_dir: RefCell<PathBuf>,
    selected: RefCell<Vec<FileEntry>>,
    on_confirm: Rc<dyn Fn(Vec<PathBuf>)>,
}

impl PickerBar {
    pub fn new(
        mode: AppMode,
        initial_dir: PathBuf,
        on_confirm: impl Fn(Vec<PathBuf>) + 'static,
        on_cancel: impl Fn() + 'static,
    ) -> Rc<Self> {
        let root = GtkBox::new(Orientation::Horizontal, 10);
        root.add_css_class("nixfile-picker-bar");

        let summary_label = Label::new(None);
        summary_label.set_halign(Align::Start);
        summary_label.set_hexpand(true);
        summary_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        summary_label.add_css_class("nixfile-picker-summary");

        let save_entry = match &mode {
            AppMode::Save { suggested_name } => {
                let caption = Label::new(Some("Nombre:"));
                caption.add_css_class("nixfile-picker-caption");
                let entry = Entry::new();
                entry.set_text(suggested_name);
                entry.set_hexpand(true);
                entry.set_placeholder_text(Some("Nombre del archivo..."));
                entry.add_css_class("nixfile-entry");
                root.append(&caption);
                root.append(&entry);
                Some(entry)
            }
            _ => {
                root.append(&summary_label);
                None
            }
        };

        let cancel_btn = Button::with_label("Cancelar");
        cancel_btn.add_css_class("nixfile-secondary-btn");
        cancel_btn.connect_clicked(move |_| on_cancel());

        let confirm_label = match mode {
            AppMode::PickFile | AppMode::PickFiles => "Abrir",
            AppMode::PickDir => "Seleccionar carpeta",
            AppMode::Save { .. } => "Guardar",
            AppMode::Manager => "Confirmar",
        };
        let confirm_btn = Button::with_label(confirm_label);
        confirm_btn.add_css_class("suggested-action");

        root.append(&cancel_btn);
        root.append(&confirm_btn);

        let bar = Rc::new(Self {
            root,
            mode,
            summary_label,
            save_entry,
            confirm_btn,
            current_dir: RefCell::new(initial_dir),
            selected: RefCell::new(Vec::new()),
            on_confirm: Rc::new(on_confirm),
        });

        let bar_confirm = bar.clone();
        bar.confirm_btn.connect_clicked(move |_| {
            bar_confirm.trigger_confirm();
        });

        if let Some(entry) = &bar.save_entry {
            let bar_change = bar.clone();
            entry.connect_changed(move |_| bar_change.refresh_state());

            let bar_activate = bar.clone();
            entry.connect_activate(move |_| {
                bar_activate.trigger_confirm();
            });
        }

        bar.refresh_state();
        bar
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    pub fn set_current_dir(&self, dir: &Path) {
        *self.current_dir.borrow_mut() = dir.to_path_buf();
        self.refresh_state();
    }

    pub fn set_selection(&self, entries: Vec<FileEntry>) {
        if let Some(entry_widget) = &self.save_entry
            && entries.len() == 1
            && !entries[0].is_dir
        {
            entry_widget.set_text(&entries[0].name);
        }
        *self.selected.borrow_mut() = entries;
        self.refresh_state();
    }

    pub fn resolved_paths(&self) -> Vec<PathBuf> {
        let selected = self.selected.borrow();
        let current_dir = self.current_dir.borrow();

        match &self.mode {
            AppMode::Manager => Vec::new(),
            AppMode::PickFile => selected
                .iter()
                .find(|entry| !entry.is_dir)
                .map(|entry| vec![entry.path.clone()])
                .unwrap_or_default(),
            AppMode::PickFiles => selected
                .iter()
                .filter(|entry| !entry.is_dir)
                .map(|entry| entry.path.clone())
                .collect(),
            AppMode::PickDir => {
                if selected.len() == 1 && selected[0].is_dir {
                    vec![selected[0].path.clone()]
                } else {
                    vec![current_dir.clone()]
                }
            }
            AppMode::Save { .. } => {
                let raw = self
                    .save_entry
                    .as_ref()
                    .map(|e| e.text().to_string())
                    .unwrap_or_default();
                let name = raw.trim();
                if name.is_empty() || name.contains('/') {
                    Vec::new()
                } else {
                    vec![current_dir.join(name)]
                }
            }
        }
    }

    pub fn trigger_confirm(&self) -> bool {
        let paths = self.resolved_paths();
        if paths.is_empty() {
            return false;
        }
        (self.on_confirm)(paths);
        true
    }

    fn refresh_state(&self) {
        let resolved = self.resolved_paths();
        self.confirm_btn.set_sensitive(!resolved.is_empty());

        if self.save_entry.is_some() {
            return;
        }

        let summary = match &self.mode {
            AppMode::PickFile => match resolved.first() {
                Some(path) => path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned()),
                None => "Selecciona un archivo".to_string(),
            },
            AppMode::PickFiles => match resolved.len() {
                0 => "Selecciona uno o varios archivos".to_string(),
                1 => resolved[0]
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| resolved[0].to_string_lossy().into_owned()),
                n => format!("{n} archivos seleccionados"),
            },
            AppMode::PickDir => resolved
                .first()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            AppMode::Save { .. } | AppMode::Manager => String::new(),
        };
        self.summary_label.set_text(&summary);
    }
}
