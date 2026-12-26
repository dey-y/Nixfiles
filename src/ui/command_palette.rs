use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, EventControllerKey, GestureClick, Label, Orientation,
    PropagationPhase, ScrolledWindow, SearchEntry, gdk, glib,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Debug, Clone)]
pub struct PaletteEntry {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub shortcut: String,
}

type OnSelect = Rc<dyn Fn(String)>;

pub struct CommandPalette {
    backdrop: GtkBox,
    search_entry: SearchEntry,
    list_box: GtkBox,
    all_entries: RefCell<Vec<PaletteEntry>>,
    filtered: RefCell<Vec<PaletteEntry>>,
    selected_idx: Cell<usize>,
    on_select: OnSelect,
}

impl CommandPalette {
    pub fn new(on_select: impl Fn(String) + 'static) -> Rc<Self> {
        let search_entry = SearchEntry::new();
        search_entry.set_placeholder_text(Some("Escribe un comando o carpeta..."));
        search_entry.set_hexpand(true);
        search_entry.add_css_class("nixfile-entry");
        search_entry.add_css_class("nixfile-palette-search");

        let list_box = GtkBox::new(Orientation::Vertical, 2);
        list_box.add_css_class("nixfile-palette-list");

        let scroll = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .max_content_height(320)
            .propagate_natural_height(true)
            .child(&list_box)
            .build();

        let card = GtkBox::new(Orientation::Vertical, 8);
        card.add_css_class("nixfile-palette-card");
        card.set_size_request(480, -1);
        card.set_halign(Align::Center);
        card.set_valign(Align::Start);
        card.append(&search_entry);
        card.append(&scroll);

        let backdrop = GtkBox::new(Orientation::Vertical, 0);
        backdrop.add_css_class("nixfile-overlay-backdrop");
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        backdrop.set_visible(false);
        backdrop.append(&card);

        let palette = Rc::new(Self {
            backdrop,
            search_entry,
            list_box,
            all_entries: RefCell::new(Vec::new()),
            filtered: RefCell::new(Vec::new()),
            selected_idx: Cell::new(0),
            on_select: Rc::new(on_select),
        });

        // Clicking outside the card dismisses the palette.
        let click_bg = GestureClick::new();
        let p_bg = palette.clone();
        let card_ref = card.clone();
        let bg_ref = palette.backdrop.clone();
        click_bg.connect_pressed(move |_, _, x, y| {
            let inside = card_ref.compute_bounds(&bg_ref).is_some_and(|b| {
                let x = x as f32;
                let y = y as f32;
                x >= b.x() && x <= b.x() + b.width() && y >= b.y() && y <= b.y() + b.height()
            });
            if !inside {
                p_bg.close();
            }
        });
        palette.backdrop.add_controller(click_bg);

        let p_search = palette.clone();
        palette.search_entry.connect_search_changed(move |entry| {
            p_search.refilter(entry.text().as_str());
        });

        let p_act = palette.clone();
        palette.search_entry.connect_activate(move |_| {
            p_act.activate_selected();
        });

        let key_ctrl = EventControllerKey::new();
        key_ctrl.set_propagation_phase(PropagationPhase::Capture);
        let p_key = palette.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, _| match key {
            gdk::Key::Escape => {
                p_key.close();
                glib::Propagation::Stop
            }
            gdk::Key::Down => {
                p_key.move_selection(1);
                glib::Propagation::Stop
            }
            gdk::Key::Up => {
                p_key.move_selection(-1);
                glib::Propagation::Stop
            }
            gdk::Key::Return | gdk::Key::KP_Enter => {
                p_key.activate_selected();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        palette.search_entry.add_controller(key_ctrl);

        palette
    }

    pub fn widget(&self) -> &GtkBox {
        &self.backdrop
    }

    pub fn is_open(&self) -> bool {
        self.backdrop.is_visible()
    }

    pub fn open(self: &Rc<Self>, entries: Vec<PaletteEntry>) {
        *self.all_entries.borrow_mut() = entries;
        self.search_entry.set_text("");
        self.selected_idx.set(0);
        self.refilter("");
        self.backdrop.set_visible(true);
        self.search_entry.grab_focus();
    }

    pub fn close(&self) {
        self.backdrop.set_visible(false);
    }

    fn refilter(self: &Rc<Self>, query: &str) {
        let q = query.trim().to_lowercase();
        let matches: Vec<PaletteEntry> = self
            .all_entries
            .borrow()
            .iter()
            .filter(|e| {
                q.is_empty()
                    || e.title.to_lowercase().contains(&q)
                    || e.subtitle.to_lowercase().contains(&q)
            })
            .cloned()
            .collect();
        *self.filtered.borrow_mut() = matches;
        self.selected_idx.set(0);
        self.render_list();
    }

    fn move_selection(self: &Rc<Self>, delta: isize) {
        let len = self.filtered.borrow().len();
        if len == 0 {
            return;
        }
        let next = (self.selected_idx.get() as isize + delta).rem_euclid(len as isize) as usize;
        self.selected_idx.set(next);
        self.render_list();
    }

    fn activate_selected(self: &Rc<Self>) {
        let selected_id = self
            .filtered
            .borrow()
            .get(self.selected_idx.get())
            .map(|e| e.id.clone());
        self.close();
        if let Some(id) = selected_id {
            (self.on_select)(id);
        }
    }

    fn render_list(self: &Rc<Self>) {
        while let Some(child) = self.list_box.first_child() {
            self.list_box.remove(&child);
        }

        let items = self.filtered.borrow().clone();
        if items.is_empty() {
            let empty = Label::new(Some("Sin coincidencias"));
            empty.add_css_class("nixfile-palette-empty");
            empty.set_halign(Align::Center);
            self.list_box.append(&empty);
            return;
        }

        let active_idx = self.selected_idx.get();
        for (idx, item) in items.into_iter().enumerate() {
            let text_col = GtkBox::new(Orientation::Vertical, 1);
            text_col.set_hexpand(true);

            let title = Label::new(Some(&item.title));
            title.set_halign(Align::Start);
            title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            title.add_css_class("nixfile-palette-title");
            text_col.append(&title);

            if !item.subtitle.is_empty() {
                let sub = Label::new(Some(&item.subtitle));
                sub.set_halign(Align::Start);
                sub.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                sub.add_css_class("nixfile-palette-sub");
                text_col.append(&sub);
            }

            let row = GtkBox::new(Orientation::Horizontal, 10);
            row.append(&text_col);

            if !item.shortcut.is_empty() {
                let key = Label::new(Some(&item.shortcut));
                key.add_css_class("nixfile-menu-shortcut");
                key.set_valign(Align::Center);
                row.append(&key);
            }

            let btn = Button::builder().child(&row).halign(Align::Fill).build();
            btn.add_css_class("nixfile-palette-row");
            if idx == active_idx {
                btn.add_css_class("is-selected");
            }

            let p = self.clone();
            let id = item.id.clone();
            btn.connect_clicked(move |_| {
                p.close();
                (p.on_select)(id.clone());
            });
            self.list_box.append(&btn);
        }
    }
}
