use crate::core::fs_ops::{FileEntry, format_modified, format_size};
use crate::core::icons::outline_icon_for_entry;
use crate::core::preview::{
    EntryPreviewInfo, PreviewKind, PreviewLayoutState, is_audio_path, is_image_path, is_video_path,
};
use crate::ui::file_view::FileAction;
use crate::ui::media::{ImageSize, MediaManager};
use gtk4::graphene;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, ContentFit, GestureClick, GestureDrag, Image, Label, Orientation,
    Overlay, Picture, ScrolledWindow, Separator, Stack, Video, gdk, gio, glib,
};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewDock {
    Right,
    Bottom,
}

#[derive(Debug, Clone, Copy)]
struct DragAnchor {
    start_local: (f32, f32),
    origin_root: (f32, f32),
    start_size: (i32, i32),
    moved: bool,
}

pub struct PreviewPanel {
    root: GtkBox,
    body: GtkBox,
    stage_frame: ScrolledWindow,
    details_scroll: ScrolledWindow,
    media: Rc<MediaManager>,
    dock: Cell<PreviewDock>,
    layout: RefCell<PreviewLayoutState>,
    last_applied: Cell<(PreviewDock, i32, i32)>,
    animating: Cell<bool>,
    type_pill: Label,
    stage_stack: Stack,
    image_picture: Picture,
    video_widget: Video,
    icon_image: Image,
    text_label: Label,
    name_label: Label,
    primary_action_btn: Button,
    open_parent_btn: Button,
    meta_box: GtkBox,
    current_entry: RefCell<Option<FileEntry>>,
}

impl PreviewPanel {
    pub fn new(
        media: Rc<MediaManager>,
        on_open_large: impl Fn(FileEntry) + 'static,
        on_action: impl Fn(FileAction) + 'static,
        on_close: impl Fn() + 'static,
    ) -> Rc<Self> {
        let on_open_large = Rc::new(on_open_large);
        let on_action = Rc::new(on_action);
        let initial_layout = PreviewLayoutState::new();
        let (init_w, init_h) = initial_layout.current_size(false);

        let type_pill = Label::new(Some("Inspector"));
        type_pill.set_halign(Align::Start);
        type_pill.set_hexpand(true);
        type_pill.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        type_pill.add_css_class("nixfile-preview-pill");

        let close_btn = Button::from_icon_name("window-close-symbolic");
        close_btn.set_tooltip_text(Some("Cerrar panel"));
        close_btn.add_css_class("nixfile-icon-btn");
        close_btn.connect_clicked(move |_| on_close());

        let header = GtkBox::new(Orientation::Horizontal, 8);
        header.add_css_class("nixfile-preview-header");
        header.append(&type_pill);
        header.append(&close_btn);

        // Frameless Picture constrained strictly by stage_frame so large photos never hijack layout.
        let image_picture = Picture::new();
        image_picture.set_content_fit(ContentFit::Contain);
        image_picture.set_can_shrink(true);
        image_picture.set_hexpand(true);
        image_picture.set_vexpand(true);
        image_picture.set_halign(Align::Fill);
        image_picture.set_valign(Align::Fill);
        image_picture.set_tooltip_text(Some("Clic para ver en grande"));
        image_picture.set_cursor_from_name(Some("pointer"));
        image_picture.add_css_class("nixfile-preview-photo");

        let video_widget = Video::new();
        video_widget.set_autoplay(false);
        video_widget.set_loop(false);
        video_widget.set_hexpand(true);
        video_widget.set_vexpand(true);
        video_widget.add_css_class("nixfile-preview-video");

        let icon_image = Image::new();
        icon_image.set_pixel_size(72);
        icon_image.set_halign(Align::Center);
        icon_image.set_valign(Align::Center);

        let icon_stage = GtkBox::new(Orientation::Vertical, 0);
        icon_stage.set_halign(Align::Center);
        icon_stage.set_valign(Align::Center);
        icon_stage.set_hexpand(true);
        icon_stage.set_vexpand(true);
        icon_stage.append(&icon_image);

        let text_label = Label::new(None);
        text_label.set_halign(Align::Start);
        text_label.set_valign(Align::Start);
        text_label.set_selectable(true);
        text_label.set_wrap(true);
        text_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        text_label.add_css_class("nixfile-preview-code");

        let text_scroll = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .child(&text_label)
            .build();
        text_scroll.add_css_class("nixfile-preview-code-scroll");

        let stage_stack = Stack::new();
        stage_stack.set_vhomogeneous(false);
        stage_stack.set_hhomogeneous(false);
        stage_stack.set_hexpand(true);
        stage_stack.set_vexpand(true);
        stage_stack.add_css_class("nixfile-preview-stage");
        stage_stack.add_named(&image_picture, Some("image"));
        stage_stack.add_named(&video_widget, Some("video"));
        stage_stack.add_named(&icon_stage, Some("icon"));
        stage_stack.add_named(&text_scroll, Some("text"));
        stage_stack.set_visible_child_name("icon");

        // Bottom-left interactive resize grip right on the preview image.
        let resize_grip_glyph = Label::new(Some("⤢"));
        resize_grip_glyph.set_halign(Align::Center);
        resize_grip_glyph.set_valign(Align::Center);
        let resize_grip = GtkBox::new(Orientation::Horizontal, 0);
        resize_grip.set_size_request(24, 24);
        resize_grip.set_halign(Align::Start);
        resize_grip.set_valign(Align::End);
        resize_grip.set_cursor_from_name(Some("nesw-resize"));
        resize_grip.set_tooltip_text(Some(
            "Arrastra para redimensionar · Clic rápido para minimizar/restaurar",
        ));
        resize_grip.add_css_class("nixfile-preview-resize-grip");
        resize_grip.append(&resize_grip_glyph);

        let stage_overlay = Overlay::new();
        stage_overlay.set_hexpand(true);
        stage_overlay.set_vexpand(true);
        stage_overlay.set_child(Some(&stage_stack));
        stage_overlay.add_overlay(&resize_grip);

        // Non-propagating ScrolledWindow enforces exact animated dimensions cleanly in GTK4.
        let stage_frame = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_width(false)
            .propagate_natural_height(false)
            .hexpand(true)
            .vexpand(false)
            .child(&stage_overlay)
            .build();
        stage_frame.set_size_request((init_w - 28).max(180), init_h);
        stage_frame.add_css_class("nixfile-preview-stage-frame");

        let name_label = Label::new(None);
        name_label.set_halign(Align::Start);
        name_label.set_wrap(true);
        name_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        name_label.set_selectable(true);
        name_label.add_css_class("nixfile-preview-name");

        let primary_action_btn = Button::with_label("Abrir");
        primary_action_btn.add_css_class("suggested-action");
        primary_action_btn.set_hexpand(true);

        let open_parent_btn = Button::from_icon_name("folder-open-symbolic");
        open_parent_btn.set_tooltip_text(Some("Ir a la carpeta que contiene este archivo"));
        open_parent_btn.add_css_class("nixfile-secondary-btn");
        open_parent_btn.set_visible(false);
        let act_parent = on_action.clone();
        open_parent_btn.connect_clicked(move |_| act_parent(FileAction::OpenParent));

        let copy_btn = Button::from_icon_name("edit-copy-symbolic");
        copy_btn.set_tooltip_text(Some("Copiar (Ctrl+C)"));
        copy_btn.add_css_class("nixfile-secondary-btn");
        let act_copy = on_action.clone();
        copy_btn.connect_clicked(move |_| act_copy(FileAction::Copy));

        let rename_btn = Button::from_icon_name("document-edit-symbolic");
        rename_btn.set_tooltip_text(Some("Renombrar (F2)"));
        rename_btn.add_css_class("nixfile-secondary-btn");
        let act_rename = on_action.clone();
        rename_btn.connect_clicked(move |_| act_rename(FileAction::Rename));

        let trash_btn = Button::from_icon_name("user-trash-symbolic");
        trash_btn.set_tooltip_text(Some("Papelera (Supr)"));
        trash_btn.add_css_class("nixfile-secondary-btn");
        trash_btn.add_css_class("is-danger");
        let act_trash = on_action.clone();
        trash_btn.connect_clicked(move |_| act_trash(FileAction::Trash));

        let quick_actions = GtkBox::new(Orientation::Horizontal, 6);
        quick_actions.add_css_class("nixfile-preview-actions");
        quick_actions.append(&primary_action_btn);
        quick_actions.append(&open_parent_btn);
        quick_actions.append(&copy_btn);
        quick_actions.append(&rename_btn);
        quick_actions.append(&trash_btn);

        let meta_box = GtkBox::new(Orientation::Vertical, 6);
        meta_box.add_css_class("nixfile-meta-list");

        let details_box = GtkBox::new(Orientation::Vertical, 10);
        details_box.set_hexpand(true);
        details_box.append(&name_label);
        details_box.append(&quick_actions);
        details_box.append(&Separator::new(Orientation::Horizontal));
        details_box.append(&meta_box);

        let details_scroll = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .propagate_natural_width(false)
            .hexpand(true)
            .vexpand(true)
            .child(&details_box)
            .build();

        let body = GtkBox::new(Orientation::Vertical, 12);
        body.set_hexpand(true);
        body.set_vexpand(true);
        body.add_css_class("nixfile-preview-body");
        body.append(&stage_frame);
        body.append(&details_scroll);

        let root = GtkBox::new(Orientation::Vertical, 0);
        root.set_width_request(init_w);
        root.set_hexpand(false);
        root.set_vexpand(true);
        root.set_visible(false);
        root.add_css_class("nixfile-preview-panel");
        root.set_overflow(gtk4::Overflow::Hidden);
        root.add_css_class("is-right");
        root.append(&header);
        root.append(&body);

        let panel = Rc::new(Self {
            root,
            body,
            stage_frame,
            details_scroll,
            media,
            dock: Cell::new(PreviewDock::Right),
            layout: RefCell::new(initial_layout),
            last_applied: Cell::new((PreviewDock::Right, init_w, init_h)),
            animating: Cell::new(false),
            type_pill,
            stage_stack,
            image_picture,
            video_widget,
            icon_image,
            text_label,
            name_label,
            primary_action_btn,
            open_parent_btn,
            meta_box,
            current_entry: RefCell::new(None),
        });

        // Wire stable window-space drag-resize + 1-click smooth compact toggle on the bottom-left grip.
        let drag = GestureDrag::new();
        let anchor: Rc<Cell<Option<DragAnchor>>> = Rc::new(Cell::new(None));

        let p_begin = panel.clone();
        let grip_begin = resize_grip.clone();
        let anc_begin = anchor.clone();
        drag.connect_drag_begin(move |_, sx, sy| {
            grip_begin.add_css_class("is-resizing");
            let is_bottom = p_begin.dock.get() == PreviewDock::Bottom;
            let start_size = p_begin.layout.borrow().target_size(is_bottom);
            let origin_root = grip_point_in_window(&grip_begin, sx as f32, sy as f32)
                .unwrap_or((sx as f32, sy as f32));
            anc_begin.set(Some(DragAnchor {
                start_local: (sx as f32, sy as f32),
                origin_root,
                start_size,
                moved: false,
            }));
        });

        let p_upd = panel.clone();
        let grip_upd = resize_grip.clone();
        let anc_upd = anchor.clone();
        drag.connect_drag_update(move |_, ox, oy| {
            let Some(mut state) = anc_upd.get() else {
                return;
            };
            let cur_local_x = state.start_local.0 + ox as f32;
            let cur_local_y = state.start_local.1 + oy as f32;
            let (dx, dy) = match grip_point_in_window(&grip_upd, cur_local_x, cur_local_y) {
                Some((rx, ry)) => (
                    (rx - state.origin_root.0) as f64,
                    (ry - state.origin_root.1) as f64,
                ),
                None => (ox, oy),
            };
            if dx.abs() >= 3.0 || dy.abs() >= 3.0 {
                state.moved = true;
                anc_upd.set(Some(state));
            }
            if !state.moved {
                return;
            }
            let is_bottom = p_upd.dock.get() == PreviewDock::Bottom;
            p_upd.layout.borrow_mut().apply_drag_delta(
                is_bottom,
                state.start_size.0,
                state.start_size.1,
                dx,
                dy,
            );
            p_upd.ensure_animating();
        });

        let p_end = panel.clone();
        let grip_end = resize_grip.clone();
        let anc_end = anchor;
        drag.connect_drag_end(move |_, _, _| {
            grip_end.remove_css_class("is-resizing");
            if let Some(state) = anc_end.take()
                && !state.moved
            {
                let is_bottom = p_end.dock.get() == PreviewDock::Bottom;
                p_end.layout.borrow_mut().toggle_compact(is_bottom);
                p_end.ensure_animating();
            }
        });
        resize_grip.add_controller(drag);

        let click = GestureClick::new();
        let panel_img = panel.clone();
        let open_img = on_open_large.clone();
        click.connect_released(move |_, _, _, _| {
            let entry = panel_img.current_entry.borrow().clone();
            if let Some(entry) = entry {
                open_img(entry);
            }
        });
        panel.image_picture.add_controller(click);

        let panel_primary = panel.clone();
        let open_primary = on_open_large;
        let act_open = on_action;
        panel.primary_action_btn.connect_clicked(move |_| {
            let Some(entry) = panel_primary.current_entry.borrow().clone() else {
                return;
            };
            if !entry.is_dir && is_image_path(&entry.path) {
                open_primary(entry);
            } else {
                act_open(FileAction::Open);
            }
        });

        panel
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    pub fn dock(&self) -> PreviewDock {
        self.dock.get()
    }

    pub fn set_dock(&self, dock: PreviewDock) {
        if self.dock.get() == dock {
            return;
        }
        self.dock.set(dock);
        self.apply_layout_dimensions(true);
    }

    fn ensure_animating(self: &Rc<Self>) {
        if self.animating.get() {
            return;
        }
        self.animating.set(true);
        let panel = self.clone();
        let last_frame_us: Cell<Option<i64>> = Cell::new(None);
        self.root.add_tick_callback(move |_, clock| {
            let now_us = clock.frame_time();
            let dt_secs = match last_frame_us.replace(Some(now_us)) {
                Some(prev) => ((now_us - prev) as f64 / 1_000_000.0).clamp(0.004, 0.05),
                None => 1.0 / 60.0,
            };
            let still_moving = panel.layout.borrow_mut().step(dt_secs);
            panel.apply_layout_dimensions(false);
            if still_moving {
                glib::ControlFlow::Continue
            } else {
                panel.animating.set(false);
                glib::ControlFlow::Break
            }
        });
    }

    fn apply_layout_dimensions(&self, force: bool) {
        let dock = self.dock.get();
        let is_bottom = dock == PreviewDock::Bottom;
        let (w, h) = self.layout.borrow().current_size(is_bottom);
        let key = (dock, w, h);
        if !force && self.last_applied.get() == key {
            return;
        }
        self.last_applied.set(key);

        match dock {
            PreviewDock::Right => {
                self.root.remove_css_class("is-bottom");
                self.root.add_css_class("is-right");
                self.root.set_width_request(w);
                self.root.set_height_request(-1);
                self.root.set_hexpand(false);
                self.root.set_vexpand(true);
                self.body.set_orientation(Orientation::Vertical);
                self.stage_frame.set_size_request((w - 28).max(180), h);
                self.stage_frame.set_hexpand(true);
                self.stage_frame.set_vexpand(false);
                self.stage_frame.set_valign(Align::Start);
                self.details_scroll.set_vexpand(true);
            }
            PreviewDock::Bottom => {
                self.root.remove_css_class("is-right");
                self.root.add_css_class("is-bottom");
                self.root.set_width_request(-1);
                self.root.set_height_request((h + 62).clamp(170, 340));
                self.root.set_hexpand(true);
                self.root.set_vexpand(false);
                self.body.set_orientation(Orientation::Horizontal);
                self.stage_frame.set_size_request(w, h);
                self.stage_frame.set_hexpand(false);
                self.stage_frame.set_vexpand(false);
                self.stage_frame.set_valign(Align::Center);
                self.details_scroll.set_vexpand(true);
            }
        }
    }

    pub fn is_open(&self) -> bool {
        self.root.is_visible()
    }

    pub fn set_open(&self, open: bool) {
        if !open {
            self.stop_media();
        }
        self.root.set_visible(open);
    }

    pub fn stop_media(&self) {
        if let Some(stream) = self.video_widget.media_stream() {
            stream.set_playing(false);
        }
        self.video_widget.set_file(gio::File::NONE);
    }

    pub fn show_entry(&self, entry: &FileEntry) {
        self.stop_media();
        *self.current_entry.borrow_mut() = Some(entry.clone());

        self.name_label.set_text(&entry.name);
        let is_image = !entry.is_dir && is_image_path(&entry.path);
        let is_video = !entry.is_dir && is_video_path(&entry.path);
        let is_audio = !entry.is_dir && is_audio_path(&entry.path);

        self.type_pill.set_text(if entry.is_dir {
            "Carpeta"
        } else if is_image {
            "Imagen"
        } else if is_video {
            "Vídeo"
        } else if is_audio {
            "Audio"
        } else {
            "Archivo"
        });
        self.primary_action_btn.set_label(if is_image {
            "Ver en grande"
        } else if is_video {
            "Abrir en reproductor"
        } else if entry.is_dir {
            "Entrar"
        } else {
            "Abrir"
        });

        self.media
            .bind_outline_icon(&self.icon_image, outline_icon_for_entry(entry), 72);

        if is_image {
            if let Some(tex) =
                self.media
                    .request_image(entry.path.clone(), entry.modified, ImageSize::Preview)
            {
                self.image_picture.set_paintable(Some(&tex));
                self.stage_stack.set_visible_child_name("image");
            } else if let Some(thumb) =
                self.media
                    .cached_image(&entry.path, entry.modified, ImageSize::Thumbnail)
            {
                self.image_picture.set_paintable(Some(&thumb));
                self.stage_stack.set_visible_child_name("image");
            } else {
                self.stage_stack.set_visible_child_name("icon");
            }
        } else if is_video || is_audio {
            let file = gio::File::for_path(&entry.path);
            self.video_widget.set_file(Some(&file));
            self.stage_stack.set_visible_child_name("video");
        } else {
            self.stage_stack.set_visible_child_name("icon");
        }

        self.rebuild_metadata_rows(&[
            ("Tamaño", format_size(entry.size_bytes, entry.is_dir)),
            ("Modificado", format_modified(entry.modified)),
            ("Ubicación", entry.path.to_string_lossy().into_owned()),
        ]);
    }

    pub fn apply_info(&self, info: &EntryPreviewInfo) {
        let matches_current = self
            .current_entry
            .borrow()
            .as_ref()
            .is_some_and(|e| e.path == info.path);
        if !matches_current {
            return;
        }

        self.type_pill.set_text(&info.mime_label);

        let mut rows: Vec<(&str, String)> = vec![("Tipo", info.mime_label.clone())];

        match &info.kind {
            PreviewKind::Image { width, height } | PreviewKind::Video { width, height } => {
                if let (Some(w), Some(h)) = (width, height) {
                    rows.push(("Dimensiones", format!("{w} × {h} px")));
                }
                rows.push(("Tamaño", format_size(info.size_bytes, false)));
            }
            PreviewKind::Directory {
                item_count,
                dir_count,
                file_count,
                truncated,
            } => {
                let plus = if *truncated { "+" } else { "" };
                rows.push((
                    "Contenido",
                    format!(
                        "{item_count}{plus} elementos ({dir_count} carpetas, {file_count} archivos)"
                    ),
                ));
            }
            PreviewKind::Text {
                snippet,
                line_count,
            } => {
                if !snippet.trim().is_empty() {
                    self.text_label.set_text(snippet);
                    self.stage_stack.set_visible_child_name("text");
                }
                rows.push(("Líneas", format!("{line_count} líneas")));
                rows.push(("Tamaño", format_size(info.size_bytes, false)));
            }
            PreviewKind::Audio | PreviewKind::Generic { .. } => {
                rows.push(("Tamaño", format_size(info.size_bytes, false)));
            }
        }

        rows.push(("Modificado", format_modified(info.modified)));
        if !info.permissions.is_empty() {
            rows.push(("Permisos", info.permissions.clone()));
        }
        rows.push(("Ruta", info.path.to_string_lossy().into_owned()));

        self.rebuild_metadata_rows(&rows);
    }

    pub fn on_image_ready(&self, path: &Path, size: ImageSize, texture: &gdk::Texture) {
        if size != ImageSize::Preview {
            return;
        }
        let matches = self
            .current_entry
            .borrow()
            .as_ref()
            .is_some_and(|e| e.path == path);
        if matches {
            self.image_picture.set_paintable(Some(texture));
            self.stage_stack.set_visible_child_name("image");
        }
    }

    pub fn refresh_icon(&self) {
        if let Some(entry) = self.current_entry.borrow().as_ref() {
            self.media
                .bind_outline_icon(&self.icon_image, outline_icon_for_entry(entry), 72);
        }
    }

    pub fn set_show_open_parent(&self, show: bool) {
        self.open_parent_btn.set_visible(show);
    }

    pub fn clear(&self) {
        self.stop_media();
        *self.current_entry.borrow_mut() = None;
        self.set_open(false);
    }

    fn rebuild_metadata_rows(&self, rows: &[(&str, String)]) {
        while let Some(child) = self.meta_box.first_child() {
            self.meta_box.remove(&child);
        }

        for (label, value) in rows {
            let item = GtkBox::new(Orientation::Vertical, 2);
            let k = Label::new(Some(label));
            k.set_halign(Align::Start);
            k.add_css_class("nixfile-meta-key");

            let v = Label::new(Some(value));
            v.set_halign(Align::Start);
            v.set_wrap(true);
            v.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
            v.set_selectable(true);
            v.add_css_class("nixfile-meta-val");

            item.append(&k);
            item.append(&v);
            self.meta_box.append(&item);
        }
    }
}

fn grip_point_in_window(grip: &GtkBox, x: f32, y: f32) -> Option<(f32, f32)> {
    let root = grip.root()?;
    let root_widget: gtk4::Widget = root.upcast();
    let pt = grip.compute_point(&root_widget, &graphene::Point::new(x, y))?;
    Some((pt.x(), pt.y()))
}
