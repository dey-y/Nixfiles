use crate::core::fs_ops::{FileEntry, format_size};
use crate::ui::media::{ImageSize, MediaManager};
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, ContentFit, Label, Orientation, Picture, gdk};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub struct ImageViewer {
    root: GtkBox,
    media: Rc<MediaManager>,
    title_label: Label,
    counter_label: Label,
    picture: Picture,
    prev_btn: Button,
    next_btn: Button,
    images: RefCell<Vec<FileEntry>>,
    index: Cell<usize>,
}

impl ImageViewer {
    pub fn new(
        media: Rc<MediaManager>,
        on_open_external: impl Fn(PathBuf) + 'static,
    ) -> Rc<Self> {
        let title_label = Label::new(None);
        title_label.set_halign(Align::Start);
        title_label.set_hexpand(true);
        title_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        title_label.add_css_class("nixfile-viewer-title");

        let counter_label = Label::new(None);
        counter_label.add_css_class("nixfile-viewer-counter");

        let external_btn = Button::with_label("Abrir externa");
        external_btn.add_css_class("nixfile-secondary-btn");

        let close_btn = Button::from_icon_name("window-close-symbolic");
        close_btn.set_tooltip_text(Some("Cerrar visor (Esc)"));
        close_btn.add_css_class("nixfile-icon-btn");

        let top_bar = GtkBox::new(Orientation::Horizontal, 10);
        top_bar.add_css_class("nixfile-viewer-topbar");
        top_bar.append(&title_label);
        top_bar.append(&counter_label);
        top_bar.append(&external_btn);
        top_bar.append(&close_btn);

        let prev_btn = Button::from_icon_name("go-previous-symbolic");
        prev_btn.set_tooltip_text(Some("Imagen anterior (←)"));
        prev_btn.set_valign(Align::Center);
        prev_btn.add_css_class("nixfile-viewer-nav");

        let next_btn = Button::from_icon_name("go-next-symbolic");
        next_btn.set_tooltip_text(Some("Imagen siguiente (→)"));
        next_btn.set_valign(Align::Center);
        next_btn.add_css_class("nixfile-viewer-nav");

        let picture = Picture::new();
        picture.set_content_fit(ContentFit::Contain);
        picture.set_can_shrink(true);
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        picture.add_css_class("nixfile-viewer-image");

        let stage = GtkBox::new(Orientation::Horizontal, 12);
        stage.set_hexpand(true);
        stage.set_vexpand(true);
        stage.add_css_class("nixfile-viewer-stage");
        stage.append(&prev_btn);
        stage.append(&picture);
        stage.append(&next_btn);

        let root = GtkBox::new(Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.set_visible(false);
        root.add_css_class("nixfile-viewer-backdrop");
        root.set_overflow(gtk4::Overflow::Hidden);
        root.append(&top_bar);
        root.append(&stage);

        let viewer = Rc::new(Self {
            root,
            media,
            title_label,
            counter_label,
            picture,
            prev_btn,
            next_btn,
            images: RefCell::new(Vec::new()),
            index: Cell::new(0),
        });

        let v_close = viewer.clone();
        close_btn.connect_clicked(move |_| v_close.close());

        let v_prev = viewer.clone();
        viewer.prev_btn.connect_clicked(move |_| v_prev.step(-1));

        let v_next = viewer.clone();
        viewer.next_btn.connect_clicked(move |_| v_next.step(1));

        let v_ext = viewer.clone();
        external_btn.connect_clicked(move |_| {
            if let Some(entry) = v_ext.current_entry() {
                on_open_external(entry.path);
            }
        });

        viewer
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    pub fn is_open(&self) -> bool {
        self.root.is_visible()
    }

    pub fn open(&self, images: Vec<FileEntry>, target_path: &Path) {
        if images.is_empty() {
            return;
        }
        let idx = images
            .iter()
            .position(|entry| entry.path == target_path)
            .unwrap_or(0);
        *self.images.borrow_mut() = images;
        self.index.set(idx);
        self.root.set_visible(true);
        self.render_current();
    }

    pub fn close(&self) {
        self.root.set_visible(false);
        self.picture.set_paintable(gdk::Paintable::NONE);
    }

    pub fn step(&self, delta: isize) {
        let len = self.images.borrow().len();
        if len <= 1 {
            return;
        }
        let current = self.index.get() as isize;
        let next = (current + delta).rem_euclid(len as isize) as usize;
        self.index.set(next);
        self.render_current();
    }

    pub fn on_image_ready(&self, path: &Path, size: ImageSize, texture: &gdk::Texture) {
        if size != ImageSize::Full || !self.is_open() {
            return;
        }
        if self.current_entry().is_some_and(|e| e.path == path) {
            self.picture.set_paintable(Some(texture));
        }
    }

    fn current_entry(&self) -> Option<FileEntry> {
        self.images.borrow().get(self.index.get()).cloned()
    }

    fn render_current(&self) {
        let len = self.images.borrow().len();
        let idx = self.index.get();
        let Some(entry) = self.current_entry() else {
            return;
        };

        self.title_label.set_text(&format!(
            "{}  ·  {}",
            entry.name,
            format_size(entry.size_bytes, false)
        ));
        self.counter_label
            .set_text(&format!("{} / {}", idx + 1, len));
        self.prev_btn.set_sensitive(len > 1);
        self.next_btn.set_sensitive(len > 1);

        if let Some(tex) =
            self.media
                .request_image(entry.path.clone(), entry.modified, ImageSize::Full)
        {
            self.picture.set_paintable(Some(&tex));
        } else if let Some(preview) = self
            .media
            .cached_image(&entry.path, entry.modified, ImageSize::Preview)
            .or_else(|| {
                self.media
                    .cached_image(&entry.path, entry.modified, ImageSize::Thumbnail)
            })
        {
            self.picture.set_paintable(Some(&preview));
        }
    }
}
