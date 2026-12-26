use crate::core::batch_rename::{BatchRenameSpec, build_batch_rename_plan};
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, CheckButton, Entry, GestureClick, Label, Orientation,
    ScrolledWindow,
};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

type OnApply = Rc<dyn Fn(Vec<(PathBuf, PathBuf)>)>;

pub struct BatchRenameDialog {
    backdrop: GtkBox,
    title_label: Label,
    find_entry: Entry,
    replace_entry: Entry,
    prefix_entry: Entry,
    suffix_entry: Entry,
    number_check: CheckButton,
    preview_box: GtkBox,
    apply_btn: Button,
    sources: RefCell<Vec<PathBuf>>,
    current_pairs: RefCell<Vec<(PathBuf, PathBuf)>>,
    on_apply: OnApply,
}

impl BatchRenameDialog {
    pub fn new(on_apply: impl Fn(Vec<(PathBuf, PathBuf)>) + 'static) -> Rc<Self> {
        let title_label = Label::new(Some("Renombrado masivo"));
        title_label.set_halign(Align::Start);
        title_label.add_css_class("nixfile-batch-title");

        let find_entry = Entry::new();
        find_entry.set_placeholder_text(Some("Buscar texto..."));
        find_entry.set_hexpand(true);
        find_entry.add_css_class("nixfile-entry");

        let replace_entry = Entry::new();
        replace_entry.set_placeholder_text(Some("Reemplazar por..."));
        replace_entry.set_hexpand(true);
        replace_entry.add_css_class("nixfile-entry");

        let row1 = GtkBox::new(Orientation::Horizontal, 8);
        row1.append(&find_entry);
        row1.append(&replace_entry);

        let prefix_entry = Entry::new();
        prefix_entry.set_placeholder_text(Some("Prefijo..."));
        prefix_entry.set_hexpand(true);
        prefix_entry.add_css_class("nixfile-entry");

        let suffix_entry = Entry::new();
        suffix_entry.set_placeholder_text(Some("Sufijo..."));
        suffix_entry.set_hexpand(true);
        suffix_entry.add_css_class("nixfile-entry");

        let number_check = CheckButton::with_label("Numerar (_01, _02)");
        number_check.add_css_class("nixfile-batch-check");

        let row2 = GtkBox::new(Orientation::Horizontal, 8);
        row2.append(&prefix_entry);
        row2.append(&suffix_entry);
        row2.append(&number_check);

        let preview_box = GtkBox::new(Orientation::Vertical, 4);
        preview_box.add_css_class("nixfile-batch-preview");

        let scroll = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .max_content_height(220)
            .propagate_natural_height(true)
            .child(&preview_box)
            .build();

        let cancel_btn = Button::with_label("Cancelar");
        cancel_btn.add_css_class("nixfile-secondary-btn");

        let apply_btn = Button::with_label("Renombrar");
        apply_btn.add_css_class("suggested-action");
        apply_btn.set_sensitive(false);

        let footer = GtkBox::new(Orientation::Horizontal, 8);
        footer.set_halign(Align::End);
        footer.append(&cancel_btn);
        footer.append(&apply_btn);

        let card = GtkBox::new(Orientation::Vertical, 10);
        card.add_css_class("nixfile-palette-card");
        card.set_size_request(560, -1);
        card.set_halign(Align::Center);
        card.set_valign(Align::Center);
        card.append(&title_label);
        card.append(&row1);
        card.append(&row2);
        card.append(&scroll);
        card.append(&footer);

        let backdrop = GtkBox::new(Orientation::Vertical, 0);
        backdrop.add_css_class("nixfile-overlay-backdrop");
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        backdrop.set_visible(false);
        backdrop.append(&card);

        let dialog = Rc::new(Self {
            backdrop,
            title_label,
            find_entry,
            replace_entry,
            prefix_entry,
            suffix_entry,
            number_check,
            preview_box,
            apply_btn,
            sources: RefCell::new(Vec::new()),
            current_pairs: RefCell::new(Vec::new()),
            on_apply: Rc::new(on_apply),
        });

        let click_bg = GestureClick::new();
        let d_bg = dialog.clone();
        let card_ref = card.clone();
        let bg_ref = dialog.backdrop.clone();
        click_bg.connect_pressed(move |_, _, x, y| {
            let inside = card_ref.compute_bounds(&bg_ref).is_some_and(|b| {
                let x = x as f32;
                let y = y as f32;
                x >= b.x() && x <= b.x() + b.width() && y >= b.y() && y <= b.y() + b.height()
            });
            if !inside {
                d_bg.close();
            }
        });
        dialog.backdrop.add_controller(click_bg);

        let wire_entry = |entry: &Entry| {
            let d = dialog.clone();
            entry.connect_changed(move |_| d.refresh_preview());
            let d_act = dialog.clone();
            entry.connect_activate(move |_| d_act.submit());
        };
        wire_entry(&dialog.find_entry);
        wire_entry(&dialog.replace_entry);
        wire_entry(&dialog.prefix_entry);
        wire_entry(&dialog.suffix_entry);

        let d_chk = dialog.clone();
        dialog
            .number_check
            .connect_toggled(move |_| d_chk.refresh_preview());

        let d_cancel = dialog.clone();
        cancel_btn.connect_clicked(move |_| d_cancel.close());

        let d_apply = dialog.clone();
        dialog.apply_btn.connect_clicked(move |_| d_apply.submit());

        dialog
    }

    pub fn widget(&self) -> &GtkBox {
        &self.backdrop
    }

    pub fn is_open(&self) -> bool {
        self.backdrop.is_visible()
    }

    pub fn open(&self, sources: Vec<PathBuf>) {
        self.title_label
            .set_text(&format!("Renombrado masivo ({} elementos)", sources.len()));
        *self.sources.borrow_mut() = sources;
        self.find_entry.set_text("");
        self.replace_entry.set_text("");
        self.prefix_entry.set_text("");
        self.suffix_entry.set_text("");
        self.number_check.set_active(false);
        self.refresh_preview();
        self.backdrop.set_visible(true);
        self.find_entry.grab_focus();
    }

    pub fn close(&self) {
        self.backdrop.set_visible(false);
    }

    fn current_spec(&self) -> BatchRenameSpec {
        BatchRenameSpec {
            find: self.find_entry.text().to_string(),
            replace: self.replace_entry.text().to_string(),
            prefix: self.prefix_entry.text().to_string(),
            suffix: self.suffix_entry.text().to_string(),
            use_numbering: self.number_check.is_active(),
            start_number: 1,
            padding: 2,
        }
    }

    fn refresh_preview(&self) {
        while let Some(child) = self.preview_box.first_child() {
            self.preview_box.remove(&child);
        }

        let sources = self.sources.borrow();
        let plan = build_batch_rename_plan(&sources, &self.current_spec());
        let mut has_conflict = false;
        let mut changed_count = 0usize;
        let mut pairs = Vec::with_capacity(plan.len());

        for item in &plan {
            if item.conflict.is_some() {
                has_conflict = true;
            }
            if item.changed {
                changed_count += 1;
                pairs.push((item.from.clone(), item.to.clone()));
            }

            let orig = item
                .from
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();

            let row = GtkBox::new(Orientation::Horizontal, 8);
            row.add_css_class("nixfile-batch-row");

            let old_lbl = Label::new(Some(&orig));
            old_lbl.set_halign(Align::Start);
            old_lbl.set_hexpand(true);
            old_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            old_lbl.add_css_class("nixfile-batch-old");

            let arrow = Label::new(Some("→"));
            arrow.add_css_class("nixfile-crumb-sep");

            let new_text = match &item.conflict {
                Some(reason) => format!("{} ({reason})", item.new_name),
                None => item.new_name.clone(),
            };
            let new_lbl = Label::new(Some(&new_text));
            new_lbl.set_halign(Align::Start);
            new_lbl.set_hexpand(true);
            new_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            new_lbl.add_css_class("nixfile-batch-new");
            if item.conflict.is_some() {
                new_lbl.add_css_class("is-error");
            } else if item.changed {
                new_lbl.add_css_class("is-changed");
            }

            row.append(&old_lbl);
            row.append(&arrow);
            row.append(&new_lbl);
            self.preview_box.append(&row);
        }

        *self.current_pairs.borrow_mut() = pairs;
        self.apply_btn
            .set_sensitive(!has_conflict && changed_count > 0);
        self.apply_btn.set_label(&if changed_count > 0 {
            format!("Renombrar {changed_count}")
        } else {
            "Renombrar".to_string()
        });
    }

    fn submit(&self) {
        if !self.apply_btn.is_sensitive() {
            return;
        }
        let pairs = self.current_pairs.borrow().clone();
        self.close();
        if !pairs.is_empty() {
            (self.on_apply)(pairs);
        }
    }
}
