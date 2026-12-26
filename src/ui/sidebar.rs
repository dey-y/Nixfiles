use crate::core::fs_ops::TransferMode;
use crate::core::icons::outline_icon_for_place;
use crate::core::places::{Place, PlaceKind, format_bytes_compact};
use crate::ui::media::MediaManager;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, DropTarget, Image, Label, Orientation, ProgressBar,
    ScrolledWindow, gdk,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

type OnSelectPlace = Rc<dyn Fn(PathBuf)>;
type OnDropFiles = Rc<dyn Fn(Vec<PathBuf>, PathBuf, TransferMode)>;
type OnPinFolder = Rc<dyn Fn(PathBuf)>;
type OnUnpinFolder = Rc<dyn Fn(PathBuf)>;
type OnMountDevice = Rc<dyn Fn(PathBuf)>;
type OnUnmountDevice = Rc<dyn Fn(PathBuf)>;

const SIDEBAR_ICON_SIZE: i32 = 22;

struct PlaceRow {
    place: Place,
    button: Button,
    icon: Image,
}

pub struct SidebarView {
    root: ScrolledWindow,
    container: GtkBox,
    media: Rc<MediaManager>,
    rows: RefCell<Vec<PlaceRow>>,
    active_path: RefCell<Option<PathBuf>>,
    on_select: OnSelectPlace,
    on_drop: OnDropFiles,
    on_pin: OnPinFolder,
    on_unpin: OnUnpinFolder,
    on_mount: OnMountDevice,
    on_unmount: OnUnmountDevice,
}

impl SidebarView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        media: Rc<MediaManager>,
        on_select: impl Fn(PathBuf) + 'static,
        on_drop: impl Fn(Vec<PathBuf>, PathBuf, TransferMode) + 'static,
        on_pin: impl Fn(PathBuf) + 'static,
        on_unpin: impl Fn(PathBuf) + 'static,
        on_mount: impl Fn(PathBuf) + 'static,
        on_unmount: impl Fn(PathBuf) + 'static,
    ) -> Rc<Self> {
        let container = GtkBox::new(Orientation::Vertical, 2);
        container.add_css_class("nixfile-sidebar");

        let root = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .child(&container)
            .build();
        root.set_width_request(164);
        root.add_css_class("nixfile-sidebar-scroll");

        let on_pin: OnPinFolder = Rc::new(on_pin);
        attach_sidebar_pin_drop(&container, on_pin.clone());

        Rc::new(Self {
            root,
            container,
            media,
            rows: RefCell::new(Vec::new()),
            active_path: RefCell::new(None),
            on_select: Rc::new(on_select),
            on_drop: Rc::new(on_drop),
            on_pin,
            on_unpin: Rc::new(on_unpin),
            on_mount: Rc::new(on_mount),
            on_unmount: Rc::new(on_unmount),
        })
    }

    pub fn widget(&self) -> &ScrolledWindow {
        &self.root
    }

    pub fn refresh_icons(&self) {
        for row in self.rows.borrow().iter() {
            self.media.bind_outline_icon(
                &row.icon,
                outline_icon_for_place(&row.place),
                SIDEBAR_ICON_SIZE,
            );
        }
    }

    pub fn apply_places(&self, places: Vec<Place>) {
        while let Some(child) = self.container.first_child() {
            self.container.remove(&child);
        }
        self.rows.borrow_mut().clear();

        let mut favorites = Vec::new();
        let mut pinned = Vec::new();
        let mut drives = Vec::new();
        for place in places {
            match place.kind {
                PlaceKind::Favorite => favorites.push(place),
                PlaceKind::Pinned => pinned.push(place),
                PlaceKind::Drive => drives.push(place),
            }
        }

        self.append_section("LUGARES", &favorites, false);
        if !pinned.is_empty() {
            self.append_section("ANCLADOS", &pinned, true);
        }
        if !drives.is_empty() {
            self.append_section("DISCOS", &drives, true);
        }

        // Subtle bottom drop zone hint so users can also drag folders to pin them even when empty.
        let pin_hint = Label::new(Some("Arrastra una carpeta para anclar"));
        pin_hint.set_halign(Align::Start);
        pin_hint.set_wrap(true);
        pin_hint.add_css_class("nixfile-pin-hint");
        attach_sidebar_pin_drop(&pin_hint, self.on_pin.clone());
        self.container.append(&pin_hint);

        let active = self.active_path.borrow().clone();
        if let Some(current) = active {
            self.set_active_path(&current);
        }
    }

    pub fn set_active_path(&self, current_dir: &Path) {
        *self.active_path.borrow_mut() = Some(current_dir.to_path_buf());
        for row in self.rows.borrow().iter() {
            if row.place.path == current_dir {
                row.button.add_css_class("is-active");
            } else {
                row.button.remove_css_class("is-active");
            }
        }
    }

    fn append_section(&self, title: &str, items: &[Place], with_top_gap: bool) {
        if items.is_empty() {
            return;
        }

        let heading = Label::new(Some(title));
        heading.set_halign(Align::Start);
        heading.add_css_class("nixfile-sidebar-section");
        if with_top_gap {
            heading.add_css_class("with-gap");
        }
        self.container.append(&heading);

        for place in items {
            let is_drive = place.kind == PlaceKind::Drive;
            let is_pinned = place.kind == PlaceKind::Pinned;
            let icon = Image::new();
            icon.add_css_class("nixfile-sidebar-icon");
            self.media
                .bind_outline_icon(&icon, outline_icon_for_place(place), SIDEBAR_ICON_SIZE);

            let label = Label::new(Some(&place.label));
            label.set_halign(Align::Start);
            label.set_hexpand(true);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);

            let top_row = GtkBox::new(Orientation::Horizontal, 8);
            top_row.set_valign(Align::Center);
            top_row.append(&icon);
            top_row.append(&label);

            let content = GtkBox::new(Orientation::Vertical, 4);
            content.append(&top_row);

            let tooltip = if let Some(usage) = &place.disk_usage {
                let bar = ProgressBar::new();
                bar.set_fraction(usage.used_ratio());
                bar.add_css_class("nixfile-disk-bar");
                if usage.used_ratio() >= 0.85 {
                    bar.add_css_class("is-high");
                }

                let meta = Label::new(Some(&usage.format_usage_compact()));
                meta.set_halign(Align::Start);
                meta.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                meta.add_css_class("nixfile-disk-meta");

                let usage_box = GtkBox::new(Orientation::Vertical, 2);
                usage_box.add_css_class("nixfile-disk-usage");
                usage_box.append(&bar);
                usage_box.append(&meta);
                content.append(&usage_box);

                format!("{} — {}", place.path.display(), usage.format_tooltip())
            } else if !place.is_mounted {
                let subtitle = match place.total_bytes {
                    Some(bytes) if bytes > 0 => {
                        format!("{} · Clic para montar", format_bytes_compact(bytes))
                    }
                    _ => "Clic para montar".to_string(),
                };
                let meta = Label::new(Some(&subtitle));
                meta.set_halign(Align::Start);
                meta.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                meta.add_css_class("nixfile-disk-meta");
                content.append(&meta);

                format!("{} — Sin montar (clic para montar)", place.path.display())
            } else {
                place.path.to_string_lossy().into_owned()
            };

            let button = Button::builder()
                .child(&content)
                .halign(Align::Fill)
                .hexpand(true)
                .tooltip_text(tooltip)
                .build();
            button.add_css_class("nixfile-place-btn");
            if is_drive {
                button.add_css_class("is-drive");
            }
            if !place.is_mounted {
                button.add_css_class("is-unmounted");
            }

            if !place.is_mounted
                && let Some(device) = place.block_device.clone()
            {
                let on_mount = self.on_mount.clone();
                button.connect_clicked(move |_| {
                    on_mount(device.clone());
                });
            } else {
                let target = place.path.clone();
                let on_select = self.on_select.clone();
                button.connect_clicked(move |_| {
                    on_select(target.clone());
                });
                attach_place_drop(&button, place.path.clone(), self.on_drop.clone());
            }

            if is_pinned {
                let unpin_btn = Button::from_icon_name("window-close-symbolic");
                unpin_btn.set_tooltip_text(Some("Desanclar acceso rápido"));
                unpin_btn.set_valign(Align::Center);
                unpin_btn.add_css_class("nixfile-unpin-btn");
                let target_unpin = place.path.clone();
                let on_unpin = self.on_unpin.clone();
                unpin_btn.connect_clicked(move |_| {
                    on_unpin(target_unpin.clone());
                });

                let row_wrap = GtkBox::new(Orientation::Horizontal, 2);
                row_wrap.add_css_class("nixfile-pinned-row");
                row_wrap.append(&button);
                row_wrap.append(&unpin_btn);
                self.container.append(&row_wrap);
            } else if place.is_mounted
                && let Some(device) = place.block_device.clone()
            {
                let eject_btn = Button::from_icon_name("media-eject-symbolic");
                eject_btn.set_tooltip_text(Some("Desmontar USB"));
                eject_btn.set_valign(Align::Center);
                eject_btn.add_css_class("nixfile-unpin-btn");
                let on_unmount = self.on_unmount.clone();
                eject_btn.connect_clicked(move |_| {
                    on_unmount(device.clone());
                });

                let row_wrap = GtkBox::new(Orientation::Horizontal, 2);
                row_wrap.add_css_class("nixfile-pinned-row");
                row_wrap.append(&button);
                row_wrap.append(&eject_btn);
                self.container.append(&row_wrap);
            } else {
                self.container.append(&button);
            }

            self.rows.borrow_mut().push(PlaceRow {
                place: place.clone(),
                button,
                icon,
            });
        }
    }
}

fn attach_sidebar_pin_drop(widget: &impl IsA<gtk4::Widget>, on_pin: OnPinFolder) {
    let drop_target = DropTarget::new(
        gdk::FileList::static_type(),
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );

    let w_enter = widget.clone();
    drop_target.connect_enter(move |_, _, _| {
        w_enter.add_css_class("is-pin-drop");
        gdk::DragAction::COPY
    });

    let w_leave = widget.clone();
    drop_target.connect_leave(move |_| {
        w_leave.remove_css_class("is-pin-drop");
    });

    let w_drop = widget.clone();
    drop_target.connect_drop(move |_, value, _, _| {
        w_drop.remove_css_class("is-pin-drop");
        let Ok(file_list) = value.get::<gdk::FileList>() else {
            return false;
        };
        let dirs: Vec<PathBuf> = file_list
            .files()
            .into_iter()
            .filter_map(|f| f.path())
            .filter(|p| p.is_dir())
            .collect();
        if dirs.is_empty() {
            return false;
        }
        for dir in dirs {
            on_pin(dir);
        }
        true
    });

    widget.add_controller(drop_target);
}

fn attach_place_drop(button: &Button, dest: PathBuf, on_drop: OnDropFiles) {
    let drop_target = DropTarget::new(
        gdk::FileList::static_type(),
        gdk::DragAction::MOVE | gdk::DragAction::COPY,
    );

    let b_enter = button.clone();
    drop_target.connect_enter(move |_, _, _| {
        b_enter.add_css_class("is-drop-target");
        gdk::DragAction::MOVE
    });

    let b_leave = button.clone();
    drop_target.connect_leave(move |_| {
        b_leave.remove_css_class("is-drop-target");
    });

    let b_drop = button.clone();
    drop_target.connect_drop(move |target, value, _, _| {
        b_drop.remove_css_class("is-drop-target");
        let Ok(file_list) = value.get::<gdk::FileList>() else {
            return false;
        };
        let paths: Vec<PathBuf> = file_list
            .files()
            .into_iter()
            .filter_map(|f| f.path())
            .filter(|p| p != &dest)
            .collect();
        if paths.is_empty() {
            return false;
        }
        let is_internal = target.current_drop().and_then(|d| d.drag()).is_some();
        let mode = if is_internal {
            TransferMode::Move
        } else {
            TransferMode::Copy
        };
        on_drop(paths, dest.clone(), mode);
        true
    });

    button.add_controller(drop_target);
}
