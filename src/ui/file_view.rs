use crate::core::archive::is_supported_archive;
use crate::core::fs_ops::{
    FileEntry, SortField, SortOrder, TransferMode, format_modified, format_size,
};
use crate::core::icons::outline_icon_for_entry;
use crate::core::preview::{is_image_path, is_video_path};
use crate::ui::media::MediaManager;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, ContentFit, DragSource, DropTarget, GestureClick, GridView,
    Image, Label, ListItem, ListView, MultiSelection, Orientation, Overflow, Overlay, Picture,
    Popover, ScrolledWindow, Separator, SignalListItemFactory, Stack, gdk, gio, glib,
};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridDensity {
    Compact,
    Medium,
    Large,
}

impl GridDensity {
    fn tile_size(self) -> (i32, i32) {
        match self {
            Self::Compact => (84, 78),
            Self::Medium => (104, 94),
            Self::Large => (130, 118),
        }
    }

    fn media_size(self) -> (i32, i32) {
        match self {
            Self::Compact => (60, 44),
            Self::Medium => (78, 56),
            Self::Large => (104, 76),
        }
    }

    fn icon_pixel_size(self) -> i32 {
        match self {
            Self::Compact => 34,
            Self::Medium => 44,
            Self::Large => 58,
        }
    }

    fn label_chars(self) -> i32 {
        match self {
            Self::Compact => 11,
            Self::Medium => 13,
            Self::Large => 16,
        }
    }

    fn max_columns(self) -> u32 {
        match self {
            Self::Compact => 16,
            Self::Medium => 12,
            Self::Large => 9,
        }
    }

    pub fn step(self, delta: i32) -> Self {
        let idx = match self {
            Self::Compact => 0,
            Self::Medium => 1,
            Self::Large => 2,
        };
        match (idx + delta).clamp(0, 2) {
            0 => Self::Compact,
            1 => Self::Medium,
            _ => Self::Large,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAction {
    Open,
    OpenInNewTab,
    ExtractArchive,
    Copy,
    Cut,
    Paste,
    Rename,
    NewFolder,
    Trash,
    CopyPath,
    OpenParent,
    TogglePin,
    ToggleHidden,
    OpenTerminal,
    Refresh,
}

struct ContextMenuItem {
    action: FileAction,
    button: Button,
    title_label: Label,
    requires_selection: bool,
    single_only: bool,
    dir_only: bool,
    requires_paste: bool,
}

struct MenuSpec {
    title: &'static str,
    shortcut: &'static str,
    action: FileAction,
    req_sel: bool,
    single_only: bool,
    dir_only: bool,
    req_paste: bool,
}

type OnDropFiles = Rc<dyn Fn(Vec<PathBuf>, PathBuf, TransferMode)>;
type OnOpenNewTab = Rc<dyn Fn(PathBuf)>;

pub struct FileView {
    root: GtkBox,
    col_header: GtkBox,
    outer_stack: Stack,
    view_stack: Stack,
    grid_view: GridView,
    list_view: ListView,
    store: gio::ListStore,
    selection: MultiSelection,
    view_mode: Cell<ViewMode>,
    grid_density: Rc<Cell<GridDensity>>,
    current_dir: RefCell<PathBuf>,
    empty_label: Label,
    error_label: Label,
    sort_name_btn: Button,
    sort_size_btn: Button,
    sort_mod_btn: Button,
    popover: Popover,
    menu_items: RefCell<Vec<ContextMenuItem>>,
    pinned_paths: RefCell<HashSet<PathBuf>>,
}

impl FileView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        media: Rc<MediaManager>,
        initial_dir: PathBuf,
        on_activate: impl Fn(FileEntry) + 'static,
        on_selection_changed: impl Fn(Vec<FileEntry>) + 'static,
        on_sort_clicked: impl Fn(SortField) + 'static,
        on_action: impl Fn(FileAction) + 'static,
        on_drop: impl Fn(Vec<PathBuf>, PathBuf, TransferMode) + 'static,
        on_open_new_tab: impl Fn(PathBuf) + 'static,
        can_paste: impl Fn() -> bool + 'static,
    ) -> Rc<Self> {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = MultiSelection::new(Some(store.clone()));
        let on_drop: OnDropFiles = Rc::new(on_drop);
        let on_open_new_tab: OnOpenNewTab = Rc::new(on_open_new_tab);
        let grid_density = Rc::new(Cell::new(GridDensity::Compact));

        let grid_factory = build_grid_factory(
            media.clone(),
            store.clone(),
            selection.clone(),
            grid_density.clone(),
            on_drop.clone(),
            on_open_new_tab.clone(),
        );
        let grid_view = GridView::new(Some(selection.clone()), Some(grid_factory));
        grid_view.set_single_click_activate(false);
        grid_view.set_enable_rubberband(true);
        grid_view.set_min_columns(2);
        grid_view.set_max_columns(GridDensity::Compact.max_columns());
        grid_view.add_css_class("nixfile-grid");

        let grid_scroll = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .child(&grid_view)
            .build();

        let list_factory = build_list_factory(
            media,
            store.clone(),
            selection.clone(),
            on_drop.clone(),
            on_open_new_tab,
        );
        let list_view = ListView::new(Some(selection.clone()), Some(list_factory));
        list_view.set_single_click_activate(false);
        list_view.set_enable_rubberband(true);
        list_view.add_css_class("nixfile-list");

        let list_scroll = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .child(&list_view)
            .build();

        let view_stack = Stack::new();
        view_stack.set_hexpand(true);
        view_stack.set_vexpand(true);
        view_stack.add_named(&grid_scroll, Some("grid"));
        view_stack.add_named(&list_scroll, Some("list"));
        view_stack.set_visible_child_name("grid");

        let empty_label = Label::new(Some("Carpeta vacía"));
        empty_label.add_css_class("nixfile-empty-state");
        empty_label.set_halign(Align::Center);
        empty_label.set_valign(Align::Center);

        let error_label = Label::new(None);
        error_label.add_css_class("nixfile-error-state");
        error_label.set_wrap(true);
        error_label.set_halign(Align::Center);
        error_label.set_valign(Align::Center);

        let outer_stack = Stack::new();
        outer_stack.set_hexpand(true);
        outer_stack.set_vexpand(true);
        outer_stack.add_named(&view_stack, Some("content"));
        outer_stack.add_named(&empty_label, Some("empty"));
        outer_stack.add_named(&error_label, Some("error"));
        outer_stack.set_visible_child_name("content");

        let (col_header, sort_name_btn, sort_size_btn, sort_mod_btn) =
            build_column_header(Rc::new(on_sort_clicked));
        col_header.set_visible(false);

        let root = GtkBox::new(Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.append(&col_header);
        root.append(&outer_stack);

        let popover = Popover::new();
        popover.set_has_arrow(false);
        popover.set_parent(&outer_stack);
        popover.add_css_class("nixfile-context-menu");

        let menu_items = build_context_menu(&popover, Rc::new(on_action));

        let view = Rc::new(Self {
            root,
            col_header,
            outer_stack,
            view_stack,
            grid_view,
            list_view,
            store,
            selection,
            view_mode: Cell::new(ViewMode::Grid),
            grid_density,
            current_dir: RefCell::new(initial_dir),
            empty_label,
            error_label,
            sort_name_btn,
            sort_size_btn,
            sort_mod_btn,
            popover,
            menu_items: RefCell::new(menu_items),
            pinned_paths: RefCell::new(HashSet::new()),
        });

        let on_activate = Rc::new(on_activate);
        let view_grid_act = view.clone();
        let act_grid = on_activate.clone();
        view.grid_view.connect_activate(move |_, pos| {
            if let Some(entry) = view_grid_act.entry_at(pos) {
                act_grid(entry);
            }
        });

        let view_list_act = view.clone();
        view.list_view.connect_activate(move |_, pos| {
            if let Some(entry) = view_list_act.entry_at(pos) {
                on_activate(entry);
            }
        });

        let view_sel = view.clone();
        let on_sel = Rc::new(on_selection_changed);
        view.selection.connect_selection_changed(move |_, _, _| {
            on_sel(view_sel.selected_entries());
        });

        let can_paste = Rc::new(can_paste);
        let attach_right_click = |target_widget: &gtk4::Widget| {
            let view_ctx = view.clone();
            let can_paste_cb = can_paste.clone();
            let click = GestureClick::builder().button(3).build();
            click.connect_pressed(move |_, _, x, y| {
                view_ctx.open_context_menu(x, y, can_paste_cb());
            });
            target_widget.add_controller(click);
        };
        attach_right_click(view.outer_stack.upcast_ref());

        // Drop target on background area -> drop into current directory
        let bg_drop = DropTarget::new(
            gdk::FileList::static_type(),
            gdk::DragAction::MOVE | gdk::DragAction::COPY,
        );
        let stack_enter = view.outer_stack.clone();
        bg_drop.connect_enter(move |_, _, _| {
            stack_enter.add_css_class("is-drop-canvas");
            gdk::DragAction::MOVE
        });
        let stack_leave = view.outer_stack.clone();
        bg_drop.connect_leave(move |_| {
            stack_leave.remove_css_class("is-drop-canvas");
        });
        let view_drop = view.clone();
        bg_drop.connect_drop(move |drop_target, value, _, _| {
            view_drop.outer_stack.remove_css_class("is-drop-canvas");
            let Ok(file_list) = value.get::<gdk::FileList>() else {
                return false;
            };
            let paths: Vec<PathBuf> = file_list
                .files()
                .into_iter()
                .filter_map(|f| f.path())
                .collect();
            if paths.is_empty() {
                return false;
            }
            let dest = view_drop.current_dir.borrow().clone();
            let is_internal = drop_target.current_drop().and_then(|d| d.drag()).is_some();
            let mode = if is_internal {
                TransferMode::Move
            } else {
                TransferMode::Copy
            };
            on_drop(paths, dest, mode);
            true
        });
        view.outer_stack.add_controller(bg_drop);

        view.update_sort_headers(SortField::Name, SortOrder::Asc);
        view
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    pub fn set_current_dir(&self, dir: &Path) {
        *self.current_dir.borrow_mut() = dir.to_path_buf();
    }

    pub fn set_view_mode(&self, mode: ViewMode) {
        self.view_mode.set(mode);
        match mode {
            ViewMode::Grid => {
                self.col_header.set_visible(false);
                self.view_stack.set_visible_child_name("grid");
            }
            ViewMode::List => {
                self.col_header.set_visible(true);
                self.view_stack.set_visible_child_name("list");
            }
        }
    }

    pub fn grid_density(&self) -> GridDensity {
        self.grid_density.get()
    }

    pub fn set_grid_density(&self, density: GridDensity) {
        if self.grid_density.get() == density {
            return;
        }
        self.grid_density.set(density);
        self.grid_view.set_max_columns(density.max_columns());
        self.refresh_icons();
    }

    pub fn focus_view(&self) {
        match self.view_mode.get() {
            ViewMode::Grid => self.grid_view.grab_focus(),
            ViewMode::List => self.list_view.grab_focus(),
        };
    }

    pub fn unparent_popover(&self) {
        if self.popover.parent().is_some() {
            self.popover.unparent();
        }
    }

    pub fn set_entries(&self, entries: &[FileEntry], empty_message: &str) {
        let items: Vec<glib::BoxedAnyObject> = entries
            .iter()
            .cloned()
            .map(glib::BoxedAnyObject::new)
            .collect();
        self.store.splice(0, self.store.n_items(), &items);

        if entries.is_empty() {
            self.empty_label.set_text(empty_message);
            self.outer_stack.set_visible_child_name("empty");
        } else {
            self.outer_stack.set_visible_child_name("content");
        }
    }

    pub fn refresh_icons(&self) {
        let count = self.store.n_items();
        if count == 0 {
            return;
        }
        // Rebind visible rows without replacing entries or losing selection.
        let grid = self.grid_view.factory();
        self.grid_view.set_factory(None::<&gtk4::ListItemFactory>);
        self.grid_view.set_factory(grid.as_ref());
        let list = self.list_view.factory();
        self.list_view.set_factory(None::<&gtk4::ListItemFactory>);
        self.list_view.set_factory(list.as_ref());
    }

    pub fn show_error(&self, message: &str) {
        self.store
            .splice(0, self.store.n_items(), &[] as &[glib::BoxedAnyObject]);
        self.error_label.set_text(message);
        self.outer_stack.set_visible_child_name("error");
    }

    pub fn update_sort_headers(&self, field: SortField, order: SortOrder) {
        let arrow = match order {
            SortOrder::Asc => " ↑",
            SortOrder::Desc => " ↓",
        };
        let label_for = |base: &str, target: SortField| -> String {
            if field == target {
                format!("{base}{arrow}")
            } else {
                base.to_string()
            }
        };
        self.sort_name_btn
            .set_label(&label_for("Nombre", SortField::Name));
        self.sort_size_btn
            .set_label(&label_for("Tamaño", SortField::Size));
        self.sort_mod_btn
            .set_label(&label_for("Modificado", SortField::Modified));
    }

    pub fn entry_at(&self, pos: u32) -> Option<FileEntry> {
        entry_at_store(&self.store, pos)
    }

    pub fn selected_entries(&self) -> Vec<FileEntry> {
        selected_entries_from(&self.store, &self.selection)
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected_entries()
            .into_iter()
            .map(|entry| entry.path)
            .collect()
    }

    pub fn select_all(&self) {
        self.selection.select_all();
    }

    pub fn set_pinned_paths(&self, paths: HashSet<PathBuf>) {
        *self.pinned_paths.borrow_mut() = paths;
    }

    pub fn entry_count(&self) -> u32 {
        self.store.n_items()
    }

    fn open_context_menu(&self, x: f64, y: f64, has_paste_data: bool) {
        let selected = self.selected_entries();
        let selected_len = selected.len();
        let single_dir = selected_len == 1 && selected[0].is_dir;
        let single_archive =
            selected_len == 1 && !selected[0].is_dir && is_supported_archive(&selected[0].path);
        for item in self.menu_items.borrow().iter() {
            let enabled = (!item.requires_selection || selected_len > 0)
                && (!item.single_only || selected_len == 1)
                && (!item.dir_only || single_dir)
                && (!item.requires_paste || has_paste_data);
            item.button.set_sensitive(enabled);
            if item.action == FileAction::OpenInNewTab {
                item.button.set_visible(single_dir);
            }
            if item.action == FileAction::ExtractArchive {
                item.button.set_visible(single_archive);
                item.button.set_sensitive(single_archive);
            }
            if item.action == FileAction::Rename {
                item.button.set_sensitive(selected_len >= 1);
                item.title_label.set_text(if selected_len > 1 {
                    "Renombrar en lote..."
                } else {
                    "Renombrar"
                });
            }
            if item.action == FileAction::TogglePin {
                item.button.set_visible(single_dir);
                if single_dir {
                    let pinned = self.pinned_paths.borrow().contains(&selected[0].path);
                    item.title_label.set_text(if pinned {
                        "Desanclar de barra lateral"
                    } else {
                        "Anclar en barra lateral"
                    });
                }
            }
        }

        self.popover
            .set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        self.popover.popup();
    }
}

fn build_grid_factory(
    media: Rc<MediaManager>,
    store: gio::ListStore,
    selection: MultiSelection,
    density: Rc<Cell<GridDensity>>,
    on_drop: OnDropFiles,
    on_open_new_tab: OnOpenNewTab,
) -> SignalListItemFactory {
    let factory = SignalListItemFactory::new();
    let media_setup = media.clone();

    factory.connect_setup(move |_, obj| {
        let Some(item) = obj.downcast_ref::<ListItem>() else {
            return;
        };
        let tile = GtkBox::new(Orientation::Vertical, 4);
        tile.add_css_class("nixfile-tile");
        tile.set_halign(Align::Fill);
        tile.set_valign(Align::Start);

        let thumb_frame = GtkBox::new(Orientation::Vertical, 0);
        thumb_frame.add_css_class("nixfile-tile-thumb");
        thumb_frame.set_halign(Align::Center);
        thumb_frame.set_valign(Align::Center);
        thumb_frame.set_overflow(Overflow::Hidden);

        let icon_img = Image::new();
        icon_img.set_pixel_size(GridDensity::Compact.icon_pixel_size());
        icon_img.set_halign(Align::Center);
        icon_img.set_valign(Align::Center);
        icon_img.add_css_class("nixfile-tile-icon");

        let picture = Picture::new();
        picture.set_content_fit(ContentFit::Cover);
        picture.set_can_shrink(true);
        picture.set_halign(Align::Center);
        picture.set_valign(Align::Center);
        picture.add_css_class("nixfile-tile-picture");
        picture.add_css_class("is-photo");

        let visual_stack = Stack::new();
        visual_stack.add_named(&icon_img, Some("icon"));
        visual_stack.add_named(&picture, Some("thumb"));
        visual_stack.set_visible_child_name("icon");

        let video_badge = Label::new(Some("▶"));
        video_badge.add_css_class("nixfile-video-badge");
        video_badge.set_halign(Align::End);
        video_badge.set_valign(Align::End);
        video_badge.set_visible(false);

        let overlay = Overlay::new();
        overlay.set_child(Some(&visual_stack));
        overlay.add_overlay(&video_badge);
        thumb_frame.append(&overlay);

        let name = Label::new(None);
        name.set_justify(gtk4::Justification::Center);
        name.set_halign(Align::Center);
        name.set_wrap(true);
        name.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        name.set_lines(2);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        name.add_css_class("nixfile-tile-name");

        tile.append(&thumb_frame);
        tile.append(&name);

        attach_item_dnd(
            &tile,
            item,
            media_setup.clone(),
            store.clone(),
            selection.clone(),
            on_drop.clone(),
            on_open_new_tab.clone(),
        );
        item.set_child(Some(&tile));
    });

    factory.connect_bind(move |_, obj| {
        let Some(item) = obj.downcast_ref::<ListItem>() else {
            return;
        };
        let Some(boxed) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let Some(tile) = item.child().and_downcast::<GtkBox>() else {
            return;
        };

        let entry = boxed.borrow::<FileEntry>();
        toggle_entry_classes(&tile, &entry);

        let Some(thumb_frame) = tile.first_child().and_downcast::<GtkBox>() else {
            return;
        };
        let Some(overlay) = thumb_frame.first_child().and_downcast::<Overlay>() else {
            return;
        };
        let Some(visual_stack) = overlay.child().and_downcast::<Stack>() else {
            return;
        };
        let Some(icon_img) = visual_stack.child_by_name("icon").and_downcast::<Image>() else {
            return;
        };
        let Some(picture) = visual_stack.child_by_name("thumb").and_downcast::<Picture>() else {
            return;
        };
        let Some(name_lbl) = thumb_frame.next_sibling().and_downcast::<Label>() else {
            return;
        };

        let current_density = density.get();
        let (tile_w, tile_h) = current_density.tile_size();
        let (media_w, media_h) = current_density.media_size();
        let is_video = !entry.is_dir && is_video_path(&entry.path);

        tile.set_size_request(tile_w, tile_h);
        thumb_frame.set_size_request(media_w, media_h);
        icon_img.set_pixel_size(current_density.icon_pixel_size());
        picture.set_size_request(media_w, media_h);

        if let Some(badge) = overlay.last_child().and_downcast::<Label>() {
            badge.set_visible(is_video);
        }

        bind_entry_visual(
            &media,
            &visual_stack,
            &icon_img,
            &picture,
            &entry,
            current_density.icon_pixel_size(),
        );
        name_lbl.set_max_width_chars(current_density.label_chars());
        name_lbl.set_text(&entry.name);
        tile.set_tooltip_text(Some(&entry.name));
    });

    factory
}

fn build_list_factory(
    media: Rc<MediaManager>,
    store: gio::ListStore,
    selection: MultiSelection,
    on_drop: OnDropFiles,
    on_open_new_tab: OnOpenNewTab,
) -> SignalListItemFactory {
    let factory = SignalListItemFactory::new();
    let media_setup = media.clone();

    factory.connect_setup(move |_, obj| {
        let Some(item) = obj.downcast_ref::<ListItem>() else {
            return;
        };
        let row = GtkBox::new(Orientation::Horizontal, 12);
        row.add_css_class("nixfile-row");

        let icon_img = Image::new();
        icon_img.set_pixel_size(20);
        icon_img.set_halign(Align::Center);
        icon_img.set_valign(Align::Center);

        let picture = Picture::new();
        picture.set_size_request(24, 24);
        picture.set_content_fit(ContentFit::Cover);
        picture.set_can_shrink(true);
        picture.set_overflow(Overflow::Hidden);
        picture.add_css_class("nixfile-row-picture");
        picture.add_css_class("is-photo");

        let visual_stack = Stack::new();
        visual_stack.set_size_request(24, 24);
        visual_stack.add_named(&icon_img, Some("icon"));
        visual_stack.add_named(&picture, Some("thumb"));
        visual_stack.set_visible_child_name("icon");

        let name = Label::new(None);
        name.set_halign(Align::Start);
        name.set_hexpand(true);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        name.add_css_class("nixfile-row-name");

        let size = Label::new(None);
        size.set_width_chars(10);
        size.set_xalign(1.0);
        size.add_css_class("nixfile-row-meta");

        let modified = Label::new(None);
        modified.set_width_chars(17);
        modified.set_xalign(1.0);
        modified.add_css_class("nixfile-row-meta");

        row.append(&visual_stack);
        row.append(&name);
        row.append(&size);
        row.append(&modified);

        attach_item_dnd(
            &row,
            item,
            media_setup.clone(),
            store.clone(),
            selection.clone(),
            on_drop.clone(),
            on_open_new_tab.clone(),
        );
        item.set_child(Some(&row));
    });

    factory.connect_bind(move |_, obj| {
        let Some(item) = obj.downcast_ref::<ListItem>() else {
            return;
        };
        let Some(boxed) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let Some(row) = item.child().and_downcast::<GtkBox>() else {
            return;
        };

        let entry = boxed.borrow::<FileEntry>();
        toggle_entry_classes(&row, &entry);

        let Some(visual_stack) = row.first_child().and_downcast::<Stack>() else {
            return;
        };
        let Some(icon_img) = visual_stack.child_by_name("icon").and_downcast::<Image>() else {
            return;
        };
        let Some(picture) = visual_stack.child_by_name("thumb").and_downcast::<Picture>() else {
            return;
        };
        let Some(name_w) = visual_stack.next_sibling().and_downcast::<Label>() else {
            return;
        };
        let Some(size_w) = name_w.next_sibling().and_downcast::<Label>() else {
            return;
        };
        let Some(mod_w) = size_w.next_sibling().and_downcast::<Label>() else {
            return;
        };

        bind_entry_visual(&media, &visual_stack, &icon_img, &picture, &entry, 20);
        name_w.set_text(&entry.name);
        size_w.set_text(&format_size(entry.size_bytes, entry.is_dir));
        mod_w.set_text(&format_modified(entry.modified));
    });

    factory
}

fn attach_item_dnd(
    widget: &GtkBox,
    list_item: &ListItem,
    media: Rc<MediaManager>,
    store: gio::ListStore,
    selection: MultiSelection,
    on_drop: OnDropFiles,
    on_open_new_tab: OnOpenNewTab,
) {
    let middle_click = GestureClick::builder().button(2).build();
    let item_mid = list_item.downgrade();
    middle_click.connect_released(move |_, _, _, _| {
        let Some(entry) = item_mid
            .upgrade()
            .and_then(|it| it.item())
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|b| b.borrow::<FileEntry>().clone())
        else {
            return;
        };
        if entry.is_dir {
            on_open_new_tab(entry.path);
        }
    });
    widget.add_controller(middle_click);

    let drag_source = DragSource::builder()
        .actions(gdk::DragAction::MOVE | gdk::DragAction::COPY)
        .build();

    let item_weak = list_item.downgrade();
    let store_drag = store.clone();
    let sel_drag = selection.clone();
    drag_source.connect_prepare(move |source, _, _| {
        let item = item_weak.upgrade()?;
        let boxed = item.item().and_downcast::<glib::BoxedAnyObject>()?;
        let current = boxed.borrow::<FileEntry>().clone();

        let selected = selected_entries_from(&store_drag, &sel_drag);
        let paths: Vec<PathBuf> = if selected.iter().any(|e| e.path == current.path) {
            selected.into_iter().map(|e| e.path).collect()
        } else {
            vec![current.path.clone()]
        };

        if let Some(paintable) = media.outline_icon(outline_icon_for_entry(&current), 32) {
            source.set_icon(Some(&paintable), 16, 16);
        }

        let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
        let file_list = gdk::FileList::from_array(&files);
        Some(gdk::ContentProvider::for_value(&file_list.to_value()))
    });
    widget.add_controller(drag_source);

    let drop_target = DropTarget::new(
        gdk::FileList::static_type(),
        gdk::DragAction::MOVE | gdk::DragAction::COPY,
    );

    let item_enter = list_item.downgrade();
    let w_enter = widget.clone();
    drop_target.connect_enter(move |_, _, _| {
        let is_dir = item_enter
            .upgrade()
            .and_then(|it| it.item())
            .and_downcast::<glib::BoxedAnyObject>()
            .is_some_and(|b| b.borrow::<FileEntry>().is_dir);
        if is_dir {
            w_enter.add_css_class("is-drop-target");
            gdk::DragAction::MOVE
        } else {
            gdk::DragAction::empty()
        }
    });

    let w_leave = widget.clone();
    drop_target.connect_leave(move |_| {
        w_leave.remove_css_class("is-drop-target");
    });

    let item_drop = list_item.downgrade();
    let w_drop = widget.clone();
    drop_target.connect_drop(move |target, value, _, _| {
        w_drop.remove_css_class("is-drop-target");
        let Some(entry) = item_drop
            .upgrade()
            .and_then(|it| it.item())
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|b| b.borrow::<FileEntry>().clone())
        else {
            return false;
        };
        if !entry.is_dir {
            return false;
        }
        let Ok(file_list) = value.get::<gdk::FileList>() else {
            return false;
        };
        let paths: Vec<PathBuf> = file_list
            .files()
            .into_iter()
            .filter_map(|f| f.path())
            .filter(|p| p != &entry.path)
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
        on_drop(paths, entry.path, mode);
        true
    });
    widget.add_controller(drop_target);
}

fn bind_entry_visual(
    media: &MediaManager,
    stack: &Stack,
    icon_img: &Image,
    picture: &Picture,
    entry: &FileEntry,
    icon_pixel_size: i32,
) {
    media.bind_outline_icon(icon_img, outline_icon_for_entry(entry), icon_pixel_size);
    if !entry.is_dir && (is_image_path(&entry.path) || is_video_path(&entry.path)) {
        media.bind_thumbnail(stack, picture, &entry.path, entry.modified);
    } else {
        picture.set_tooltip_text(None);
        stack.set_visible_child_name("icon");
    }
}

fn toggle_entry_classes(widget: &GtkBox, entry: &FileEntry) {
    if entry.is_dir {
        widget.add_css_class("is-dir");
    } else {
        widget.remove_css_class("is-dir");
    }
    if entry.is_hidden {
        widget.add_css_class("is-hidden");
    } else {
        widget.remove_css_class("is-hidden");
    }
}

fn entry_at_store(store: &gio::ListStore, pos: u32) -> Option<FileEntry> {
    store
        .item(pos)
        .and_downcast::<glib::BoxedAnyObject>()
        .map(|boxed| boxed.borrow::<FileEntry>().clone())
}

fn selected_entries_from(store: &gio::ListStore, selection: &MultiSelection) -> Vec<FileEntry> {
    let bitset = selection.selection();
    let count = bitset.size();
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let pos = bitset.nth(i as u32);
        if let Some(entry) = entry_at_store(store, pos) {
            out.push(entry);
        }
    }
    out
}

fn build_column_header(on_sort: Rc<dyn Fn(SortField)>) -> (GtkBox, Button, Button, Button) {
    let header = GtkBox::new(Orientation::Horizontal, 10);
    header.add_css_class("nixfile-col-header");

    let make_btn = |label: &str, field: SortField, align_end: bool, width_chars: Option<i32>| {
        let btn = Button::with_label(label);
        btn.add_css_class("nixfile-col-btn");
        if align_end {
            btn.set_halign(Align::End);
        } else {
            btn.set_halign(Align::Start);
            btn.set_hexpand(true);
        }
        if let Some(chars) = width_chars
            && let Some(child) = btn.child().and_downcast::<Label>()
        {
            child.set_width_chars(chars);
            child.set_xalign(1.0);
        }
        let cb = on_sort.clone();
        btn.connect_clicked(move |_| cb(field));
        btn
    };

    let name_btn = make_btn("Nombre", SortField::Name, false, None);
    let size_btn = make_btn("Tamaño", SortField::Size, true, Some(10));
    let mod_btn = make_btn("Modificado", SortField::Modified, true, Some(17));

    header.append(&name_btn);
    header.append(&size_btn);
    header.append(&mod_btn);

    (header, name_btn, size_btn, mod_btn)
}

fn build_context_menu(
    popover: &Popover,
    on_action: Rc<dyn Fn(FileAction)>,
) -> Vec<ContextMenuItem> {
    let menu_box = GtkBox::new(Orientation::Vertical, 2);
    menu_box.add_css_class("nixfile-menu-box");

    let specs: &[Option<MenuSpec>] = &[
        Some(MenuSpec {
            title: "Abrir",
            shortcut: "Enter",
            action: FileAction::Open,
            req_sel: true,
            single_only: true,
            dir_only: false,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Abrir en nueva pestaña",
            shortcut: "",
            action: FileAction::OpenInNewTab,
            req_sel: true,
            single_only: true,
            dir_only: true,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Extraer aquí",
            shortcut: "",
            action: FileAction::ExtractArchive,
            req_sel: true,
            single_only: true,
            dir_only: false,
            req_paste: false,
        }),
        None,
        Some(MenuSpec {
            title: "Copiar",
            shortcut: "Ctrl+C",
            action: FileAction::Copy,
            req_sel: true,
            single_only: false,
            dir_only: false,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Cortar",
            shortcut: "Ctrl+X",
            action: FileAction::Cut,
            req_sel: true,
            single_only: false,
            dir_only: false,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Pegar aquí",
            shortcut: "Ctrl+V",
            action: FileAction::Paste,
            req_sel: false,
            single_only: false,
            dir_only: false,
            req_paste: true,
        }),
        None,
        Some(MenuSpec {
            title: "Renombrar",
            shortcut: "F2",
            action: FileAction::Rename,
            req_sel: true,
            single_only: true,
            dir_only: false,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Nueva carpeta",
            shortcut: "Ctrl+Shift+N",
            action: FileAction::NewFolder,
            req_sel: false,
            single_only: false,
            dir_only: false,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Anclar en barra lateral",
            shortcut: "",
            action: FileAction::TogglePin,
            req_sel: true,
            single_only: true,
            dir_only: true,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Ir a su carpeta",
            shortcut: "",
            action: FileAction::OpenParent,
            req_sel: true,
            single_only: true,
            dir_only: false,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Copiar ruta",
            shortcut: "",
            action: FileAction::CopyPath,
            req_sel: true,
            single_only: false,
            dir_only: false,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Mostrar ocultos",
            shortcut: "Ctrl+H",
            action: FileAction::ToggleHidden,
            req_sel: false,
            single_only: false,
            dir_only: false,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Abrir terminal aquí",
            shortcut: "F4",
            action: FileAction::OpenTerminal,
            req_sel: false,
            single_only: false,
            dir_only: false,
            req_paste: false,
        }),
        None,
        Some(MenuSpec {
            title: "Mover a la papelera",
            shortcut: "Supr",
            action: FileAction::Trash,
            req_sel: true,
            single_only: false,
            dir_only: false,
            req_paste: false,
        }),
        Some(MenuSpec {
            title: "Recargar",
            shortcut: "F5",
            action: FileAction::Refresh,
            req_sel: false,
            single_only: false,
            dir_only: false,
            req_paste: false,
        }),
    ];

    let mut items = Vec::new();
    for spec in specs {
        let Some(spec) = spec else {
            let sep = Separator::new(Orientation::Horizontal);
            sep.add_css_class("nixfile-menu-sep");
            menu_box.append(&sep);
            continue;
        };

        let row = GtkBox::new(Orientation::Horizontal, 16);
        let title_lbl = Label::new(Some(spec.title));
        title_lbl.set_halign(Align::Start);
        title_lbl.set_hexpand(true);
        row.append(&title_lbl);

        if !spec.shortcut.is_empty() {
            let key_lbl = Label::new(Some(spec.shortcut));
            key_lbl.add_css_class("nixfile-menu-shortcut");
            row.append(&key_lbl);
        }

        let button = Button::builder().child(&row).halign(Align::Fill).build();
        button.add_css_class("nixfile-menu-btn");
        if spec.action == FileAction::Trash {
            button.add_css_class("is-danger");
        }

        let cb = on_action.clone();
        let pop = popover.clone();
        let action = spec.action;
        button.connect_clicked(move |_| {
            pop.popdown();
            cb(action);
        });

        menu_box.append(&button);
        items.push(ContextMenuItem {
            action: spec.action,
            button,
            title_label: title_lbl,
            requires_selection: spec.req_sel,
            single_only: spec.single_only,
            dir_only: spec.dir_only,
            requires_paste: spec.req_paste,
        });
    }

    popover.set_child(Some(&menu_box));
    items
}
