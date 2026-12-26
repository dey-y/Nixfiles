use crate::core::archive::{is_supported_archive, resolve_archive_path};
use crate::core::cli::{AppMode, LaunchConfig};
use crate::core::fs_ops::{
    FileEntry, FsRequest, FsResponse, FsWorker, SortField, SortOrder, TransferMode, filter_entries,
    parse_uri_list, paths_to_uri_list, sort_entries, write_picker_output,
};
use crate::core::places::{MountWatcher, Place, PlaceKind, pin_folder, unpin_folder};
use crate::core::preview::{PreviewRequest, PreviewResponse, PreviewWorker, is_image_path};
use crate::core::tabs::{PaneId, WorkspaceTabs, tab_title_for_path};
use crate::core::theme::{ThemePalette, ThemeWatcher, build_css};
use crate::core::undo::UndoStack;
use crate::ui::batch_rename_dialog::BatchRenameDialog;
use crate::ui::command_palette::{CommandPalette, PaletteEntry};
use crate::ui::file_view::{FileAction, FileView, GridDensity, ViewMode};
use crate::ui::image_viewer::ImageViewer;
use crate::ui::media::MediaManager;
use crate::ui::picker_bar::PickerBar;
use crate::ui::preview_panel::{PreviewDock, PreviewPanel};
use crate::ui::sidebar::SidebarView;
use crate::ui::terminal_panel::TerminalPanel;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider, Entry,
    EventControllerKey, EventControllerScroll, EventControllerScrollFlags, GestureClick, HeaderBar,
    Label, Orientation, Overlay, Paned, PropagationPhase, Revealer, RevealerTransitionType,
    STYLE_PROVIDER_PRIORITY_APPLICATION, SearchEntry, Separator, Stack, ToggleButton, gdk, gio,
    glib,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;

const DEFAULT_CSS: &str = include_str!("default.css");

type WakeHandler = Rc<dyn Fn()>;

thread_local! {
    static WAKE_HANDLERS: RefCell<HashMap<u64, WakeHandler>> = RefCell::new(HashMap::new());
}

static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
enum InlinePromptMode {
    Rename(PathBuf),
    NewFolder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchScope {
    CurrentDir,
    Subfolders,
    Home,
}

struct ActionToolbar {
    copy_btn: Button,
    cut_btn: Button,
    paste_btn: Button,
    rename_btn: Button,
    trash_btn: Button,
    density_box: GtkBox,
    density_s_btn: ToggleButton,
    density_m_btn: ToggleButton,
    density_l_btn: ToggleButton,
    sort_btn: Button,
}

struct PaneView {
    pane_id: PaneId,
    root: GtkBox,
    pane_header: GtkBox,
    pane_path_label: Label,
    tab_bar: GtkBox,
    file_view: Rc<FileView>,
    active_request_id: Cell<u64>,
    all_entries: RefCell<Vec<FileEntry>>,
    visible_entries: RefCell<Vec<FileEntry>>,
}

struct WindowController {
    window: ApplicationWindow,
    config: LaunchConfig,
    worker: FsWorker,
    preview_worker: PreviewWorker,
    media: Rc<MediaManager>,
    sidebar: Rc<SidebarView>,
    pane_paned: Paned,
    primary_pane: PaneView,
    secondary_pane: PaneView,
    workspace: RefCell<WorkspaceTabs>,
    preview_panel: Rc<PreviewPanel>,
    terminal_panel: Rc<TerminalPanel>,
    right_preview_slot: GtkBox,
    bottom_preview_slot: GtkBox,
    image_viewer: Rc<ImageViewer>,
    command_palette: Rc<CommandPalette>,
    batch_rename_dialog: Rc<BatchRenameDialog>,
    picker_bar: Option<Rc<PickerBar>>,
    toolbar: ActionToolbar,
    back_btn: Button,
    forward_btn: Button,
    up_btn: Button,
    path_stack: Stack,
    breadcrumbs_box: GtkBox,
    path_entry: Entry,
    grid_btn: ToggleButton,
    list_btn: ToggleButton,
    split_btn: ToggleButton,
    inspector_btn: ToggleButton,
    filter_btn: ToggleButton,
    filter_entry: SearchEntry,
    scope_here_btn: ToggleButton,
    scope_sub_btn: ToggleButton,
    scope_home_btn: ToggleButton,
    prompt_revealer: Revealer,
    prompt_title: Label,
    prompt_entry: Entry,
    status_count_label: Label,
    status_msg_label: Label,
    show_hidden: Cell<bool>,
    sort_field: Cell<SortField>,
    sort_order: Cell<SortOrder>,
    next_list_request_id: Cell<u64>,
    search_request_id: Cell<u64>,
    search_generation: Cell<u64>,
    search_scope: Cell<SearchScope>,
    preview_request_id: Cell<u64>,
    inspector_pinned_off: Cell<bool>,
    filter_query: RefCell<String>,
    clipboard: RefCell<Option<(TransferMode, Vec<PathBuf>)>>,
    undo_stack: RefCell<UndoStack>,
    known_places: RefCell<Vec<Place>>,
    pinned_paths: RefCell<HashSet<PathBuf>>,
    prompt_mode: RefCell<Option<InlinePromptMode>>,
}

fn install_css() -> CssProvider {
    let provider = CssProvider::new();
    let css = build_css(DEFAULT_CSS, &ThemePalette::default(), None);
    provider.load_from_string(&css);

    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
    provider
}

pub fn build_window(app: &Application, config: &LaunchConfig) {
    let css_provider = install_css();
    let initial_palette = ThemePalette::default();

    let window_id = NEXT_WINDOW_ID.fetch_add(1, AtomicOrdering::Relaxed);
    let wake_scheduled = Arc::new(AtomicBool::new(false));
    let wake_flag = wake_scheduled.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if !wake_flag.swap(true, AtomicOrdering::AcqRel) {
            let wake_reset = wake_flag.clone();
            glib::idle_add_once(move || {
                wake_reset.store(false, AtomicOrdering::Release);
                WAKE_HANDLERS.with(|handlers| {
                    let handler = handlers.borrow().get(&window_id).cloned();
                    if let Some(handler) = handler {
                        handler();
                    }
                });
            });
        }
    });

    let icon_dirs = gdk::Display::default()
        .map(|d| gtk4::IconTheme::for_display(&d).search_path())
        .unwrap_or_default();
    let theme_watcher = ThemeWatcher::spawn_with_notifier(DEFAULT_CSS, icon_dirs, wake.clone());
    let mount_watcher = MountWatcher::spawn_with_notifier(wake.clone());
    let media = Rc::new(MediaManager::new(initial_palette.clone(), wake.clone()));
    let worker = FsWorker::spawn_with_notifier(wake.clone());
    let preview_worker = PreviewWorker::spawn_with_notifier(wake);

    let header = HeaderBar::new();
    header.add_css_class("nixfile-header");

    let nav_box = GtkBox::new(Orientation::Horizontal, 2);
    nav_box.add_css_class("nixfile-nav-group");

    let back_btn = Button::from_icon_name("go-previous-symbolic");
    back_btn.set_tooltip_text(Some("Atrás (Alt+←)"));
    back_btn.add_css_class("nixfile-icon-btn");

    let forward_btn = Button::from_icon_name("go-next-symbolic");
    forward_btn.set_tooltip_text(Some("Adelante (Alt+→)"));
    forward_btn.add_css_class("nixfile-icon-btn");

    let up_btn = Button::from_icon_name("go-up-symbolic");
    up_btn.set_tooltip_text(Some("Subir carpeta (Alt+↑)"));
    up_btn.add_css_class("nixfile-icon-btn");

    let refresh_btn = Button::from_icon_name("view-refresh-symbolic");
    refresh_btn.set_tooltip_text(Some("Recargar carpeta (Ctrl+R)"));
    refresh_btn.add_css_class("nixfile-icon-btn");

    nav_box.append(&back_btn);
    nav_box.append(&forward_btn);
    nav_box.append(&up_btn);
    nav_box.append(&refresh_btn);
    header.pack_start(&nav_box);

    let breadcrumbs_box = GtkBox::new(Orientation::Horizontal, 2);
    breadcrumbs_box.add_css_class("nixfile-breadcrumbs");
    breadcrumbs_box.set_valign(Align::Center);

    let edit_path_btn = Button::from_icon_name("document-edit-symbolic");
    edit_path_btn.set_tooltip_text(Some("Editar ruta (Ctrl+L)"));
    edit_path_btn.add_css_class("nixfile-icon-btn");

    let crumbs_wrapper = GtkBox::new(Orientation::Horizontal, 4);
    crumbs_wrapper.set_hexpand(true);
    crumbs_wrapper.add_css_class("nixfile-path-pill");
    crumbs_wrapper.append(&breadcrumbs_box);
    crumbs_wrapper.append(&edit_path_btn);

    let path_entry = Entry::new();
    path_entry.set_hexpand(true);
    path_entry.add_css_class("nixfile-entry");
    path_entry.add_css_class("nixfile-path-entry");
    path_entry.set_placeholder_text(Some("Escribe una ruta y pulsa Enter..."));

    let filter_entry = SearchEntry::new();
    filter_entry.set_hexpand(true);
    filter_entry.set_placeholder_text(Some("Buscar archivos..."));
    filter_entry.add_css_class("nixfile-entry");
    filter_entry.add_css_class("nixfile-header-search");

    let scope_group = GtkBox::new(Orientation::Horizontal, 0);
    scope_group.add_css_class("nixfile-segmented");

    let scope_here_btn = ToggleButton::with_label("Aquí");
    scope_here_btn.set_tooltip_text(Some("Filtrar solo en la carpeta actual"));
    scope_here_btn.set_active(true);
    scope_here_btn.add_css_class("nixfile-seg-btn");
    scope_here_btn.add_css_class("nixfile-scope-btn");

    let scope_sub_btn = ToggleButton::with_label("Subcarpetas");
    scope_sub_btn.set_tooltip_text(Some("Buscar desde esta carpeta hacia abajo"));
    scope_sub_btn.set_group(Some(&scope_here_btn));
    scope_sub_btn.add_css_class("nixfile-seg-btn");
    scope_sub_btn.add_css_class("nixfile-scope-btn");

    let scope_home_btn = ToggleButton::with_label("Todo ~");
    scope_home_btn.set_tooltip_text(Some("Buscar en todo tu directorio personal (Ctrl+Shift+F)"));
    scope_home_btn.set_group(Some(&scope_here_btn));
    scope_home_btn.add_css_class("nixfile-seg-btn");
    scope_home_btn.add_css_class("nixfile-scope-btn");

    scope_group.append(&scope_here_btn);
    scope_group.append(&scope_sub_btn);
    scope_group.append(&scope_home_btn);

    let search_bar = GtkBox::new(Orientation::Horizontal, 6);
    search_bar.set_hexpand(true);
    search_bar.add_css_class("nixfile-search-bar");
    search_bar.append(&filter_entry);
    search_bar.append(&scope_group);

    let path_stack = Stack::new();
    path_stack.set_hexpand(true);
    path_stack.add_named(&crumbs_wrapper, Some("crumbs"));
    path_stack.add_named(&path_entry, Some("entry"));
    path_stack.add_named(&search_bar, Some("search"));
    path_stack.set_visible_child_name("crumbs");
    header.set_title_widget(Some(&path_stack));

    let actions_box = GtkBox::new(Orientation::Horizontal, 4);

    if config.mode.is_picker() {
        let badge = Label::new(Some(config.mode.badge_label()));
        badge.add_css_class("nixfile-badge");
        actions_box.append(&badge);
    }

    let view_switch = GtkBox::new(Orientation::Horizontal, 0);
    view_switch.add_css_class("nixfile-segmented");

    let grid_btn = ToggleButton::new();
    grid_btn.set_icon_name("view-grid-symbolic");
    grid_btn.set_tooltip_text(Some("Vista cuadrícula"));
    grid_btn.set_active(true);
    grid_btn.add_css_class("nixfile-seg-btn");

    let list_btn = ToggleButton::new();
    list_btn.set_icon_name("view-list-symbolic");
    list_btn.set_tooltip_text(Some("Vista lista"));
    list_btn.set_group(Some(&grid_btn));
    list_btn.add_css_class("nixfile-seg-btn");

    view_switch.append(&grid_btn);
    view_switch.append(&list_btn);
    actions_box.append(&view_switch);

    let split_btn = ToggleButton::new();
    split_btn.set_icon_name("view-dual-symbolic");
    split_btn.set_tooltip_text(Some("Vista dividida (F3)"));
    split_btn.add_css_class("nixfile-icon-btn");

    let inspector_btn = ToggleButton::new();
    inspector_btn.set_icon_name("sidebar-show-right-symbolic");
    inspector_btn.set_tooltip_text(Some("Panel de vista previa (Ctrl+I)"));
    inspector_btn.add_css_class("nixfile-icon-btn");

    let filter_btn = ToggleButton::new();
    filter_btn.set_icon_name("system-search-symbolic");
    filter_btn.set_tooltip_text(Some("Filtrar carpeta (Ctrl+F o /)"));
    filter_btn.add_css_class("nixfile-icon-btn");

    actions_box.append(&split_btn);
    actions_box.append(&inspector_btn);
    actions_box.append(&filter_btn);
    header.pack_end(&actions_box);

    // Direct action toolbar (visible buttons for common daily operations)
    let action_bar = GtkBox::new(Orientation::Horizontal, 4);
    action_bar.add_css_class("nixfile-action-bar");

    let new_folder_btn = make_toolbar_btn(
        "folder-new-symbolic",
        "Nueva carpeta",
        "Crear carpeta (Ctrl+Shift+N)",
    );
    let copy_btn = make_toolbar_btn("edit-copy-symbolic", "Copiar", "Copiar selección (Ctrl+C)");
    let cut_btn = make_toolbar_btn("edit-cut-symbolic", "Cortar", "Cortar selección (Ctrl+X)");
    let paste_btn = make_toolbar_btn("edit-paste-symbolic", "Pegar", "Pegar aquí (Ctrl+V)");
    let rename_btn = make_toolbar_btn(
        "document-edit-symbolic",
        "Renombrar",
        "Renombrar selección (F2)",
    );
    let trash_btn = make_toolbar_btn(
        "user-trash-symbolic",
        "Papelera",
        "Mover a la papelera (Supr)",
    );
    trash_btn.add_css_class("is-danger");

    let spacer = GtkBox::new(Orientation::Horizontal, 0);
    spacer.set_hexpand(true);

    let terminal_btn = Button::from_icon_name("utilities-terminal-symbolic");
    terminal_btn.set_tooltip_text(Some("Terminal embebida aquí (F4)"));
    terminal_btn.add_css_class("nixfile-icon-btn");

    let density_box = GtkBox::new(Orientation::Horizontal, 0);
    density_box.add_css_class("nixfile-segmented");
    density_box.add_css_class("nixfile-density-group");

    let density_s_btn = ToggleButton::with_label("S");
    density_s_btn.set_tooltip_text(Some("Carpetas compactas (Ctrl+rueda)"));
    density_s_btn.set_active(true);
    density_s_btn.add_css_class("nixfile-seg-btn");
    density_s_btn.add_css_class("nixfile-density-btn");

    let density_m_btn = ToggleButton::with_label("M");
    density_m_btn.set_tooltip_text(Some("Tamaño medio (Ctrl+rueda)"));
    density_m_btn.set_group(Some(&density_s_btn));
    density_m_btn.add_css_class("nixfile-seg-btn");
    density_m_btn.add_css_class("nixfile-density-btn");

    let density_l_btn = ToggleButton::with_label("L");
    density_l_btn.set_tooltip_text(Some("Tamaño grande (Ctrl+rueda)"));
    density_l_btn.set_group(Some(&density_s_btn));
    density_l_btn.add_css_class("nixfile-seg-btn");
    density_l_btn.add_css_class("nixfile-density-btn");

    density_box.append(&density_s_btn);
    density_box.append(&density_m_btn);
    density_box.append(&density_l_btn);

    let sort_btn = Button::with_label("Orden: Nombre ↑");
    sort_btn.set_tooltip_text(Some("Cambiar criterio de ordenación"));
    sort_btn.add_css_class("nixfile-tool-btn");
    sort_btn.add_css_class("nixfile-sort-pill");

    action_bar.append(&new_folder_btn);
    action_bar.append(&Separator::new(Orientation::Vertical));
    action_bar.append(&copy_btn);
    action_bar.append(&cut_btn);
    action_bar.append(&paste_btn);
    action_bar.append(&Separator::new(Orientation::Vertical));
    action_bar.append(&rename_btn);
    action_bar.append(&trash_btn);
    action_bar.append(&spacer);
    action_bar.append(&terminal_btn);
    action_bar.append(&density_box);
    action_bar.append(&sort_btn);

    let prompt_title = Label::new(None);
    prompt_title.add_css_class("nixfile-prompt-title");

    let prompt_entry = Entry::new();
    prompt_entry.set_hexpand(true);
    prompt_entry.add_css_class("nixfile-entry");

    let prompt_cancel_btn = Button::with_label("Cancelar");
    prompt_cancel_btn.add_css_class("nixfile-secondary-btn");

    let prompt_apply_btn = Button::with_label("Aplicar");
    prompt_apply_btn.add_css_class("suggested-action");

    let prompt_bar = GtkBox::new(Orientation::Horizontal, 8);
    prompt_bar.add_css_class("nixfile-subbar");
    prompt_bar.append(&prompt_title);
    prompt_bar.append(&prompt_entry);
    prompt_bar.append(&prompt_cancel_btn);
    prompt_bar.append(&prompt_apply_btn);

    let prompt_revealer = Revealer::builder()
        .transition_type(RevealerTransitionType::SlideDown)
        .transition_duration(150)
        .reveal_child(false)
        .child(&prompt_bar)
        .build();

    let status_count_label = Label::new(Some("Cargando..."));
    status_count_label.set_halign(Align::Start);
    status_count_label.add_css_class("nixfile-status-count");

    let status_msg_label = Label::new(None);
    status_msg_label.set_halign(Align::End);
    status_msg_label.set_hexpand(true);
    status_msg_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    status_msg_label.add_css_class("nixfile-status-msg");

    let status_bar = GtkBox::new(Orientation::Horizontal, 12);
    status_bar.add_css_class("nixfile-status-bar");
    status_bar.append(&status_count_label);
    status_bar.append(&status_msg_label);

    let window = ApplicationWindow::builder()
        .application(app)
        .title("Nixfile")
        .default_width(1160)
        .default_height(720)
        .build();
    window.add_css_class("nixfile-window");
    if initial_palette.mode.eq_ignore_ascii_case("light") {
        window.add_css_class("nixfile-light");
    }
    window.set_titlebar(Some(&header));

    let controller_slot: Rc<RefCell<Option<Rc<WindowController>>>> = Rc::new(RefCell::new(None));

    let slot_sb_sel = controller_slot.clone();
    let slot_sb_drop = controller_slot.clone();
    let slot_sb_pin = controller_slot.clone();
    let slot_sb_unpin = controller_slot.clone();
    let slot_sb_mount = controller_slot.clone();
    let slot_sb_unmount = controller_slot.clone();
    let sidebar = SidebarView::new(
        media.clone(),
        move |path| {
            if let Some(ctrl) = slot_sb_sel.borrow().as_ref() {
                ctrl.navigate_to(path, true);
            }
        },
        move |sources, dest, mode| {
            if let Some(ctrl) = slot_sb_drop.borrow().as_ref() {
                ctrl.handle_drop(sources, dest, mode);
            }
        },
        move |dir| {
            if let Some(ctrl) = slot_sb_pin.borrow().as_ref() {
                ctrl.pin_sidebar_folder(&dir);
            }
        },
        move |dir| {
            if let Some(ctrl) = slot_sb_unpin.borrow().as_ref() {
                ctrl.unpin_sidebar_folder(&dir);
            }
        },
        move |device| {
            if let Some(ctrl) = slot_sb_mount.borrow().as_ref() {
                ctrl.mount_device(device);
            }
        },
        move |device| {
            if let Some(ctrl) = slot_sb_unmount.borrow().as_ref() {
                ctrl.unmount_device(device);
            }
        },
    );

    let primary_pane = build_pane_view(
        PaneId::Primary,
        media.clone(),
        config.start_dir.clone(),
        controller_slot.clone(),
    );
    let secondary_pane = build_pane_view(
        PaneId::Secondary,
        media.clone(),
        config.start_dir.clone(),
        controller_slot.clone(),
    );

    let slot_prev_open = controller_slot.clone();
    let slot_prev_act = controller_slot.clone();
    let slot_prev_close = controller_slot.clone();
    let preview_panel = PreviewPanel::new(
        media.clone(),
        move |entry| {
            if let Some(ctrl) = slot_prev_open.borrow().as_ref() {
                ctrl.open_image_viewer(&entry);
            }
        },
        move |action| {
            if let Some(ctrl) = slot_prev_act.borrow().as_ref() {
                ctrl.dispatch_action(action);
            }
        },
        move || {
            if let Some(ctrl) = slot_prev_close.borrow().as_ref() {
                ctrl.close_inspector_panel();
            }
        },
    );

    let slot_term_ext = controller_slot.clone();
    let slot_term_close = controller_slot.clone();
    let terminal_panel = TerminalPanel::new(
        config.start_dir.clone(),
        &initial_palette,
        move |dir| {
            if let Some(ctrl) = slot_term_ext.borrow().as_ref()
                && let Err(err) = ctrl.worker.send(FsRequest::OpenTerminal { dir })
            {
                ctrl.set_status_message(&err, true);
            }
        },
        move || {
            if let Some(ctrl) = slot_term_close.borrow().as_ref() {
                ctrl.sync_preview_dock();
            }
        },
    );

    let slot_viewer_ext = controller_slot.clone();
    let image_viewer = ImageViewer::new(media.clone(), move |path| {
        if let Some(ctrl) = slot_viewer_ext.borrow().as_ref()
            && let Err(err) = ctrl.worker.send(FsRequest::OpenExternal { path })
        {
            ctrl.set_status_message(&err, true);
        }
    });

    let slot_palette = controller_slot.clone();
    let command_palette = CommandPalette::new(move |id| {
        if let Some(ctrl) = slot_palette.borrow().as_ref() {
            ctrl.execute_palette_command(&id);
        }
    });

    let slot_batch = controller_slot.clone();
    let batch_rename_dialog = BatchRenameDialog::new(move |pairs| {
        if let Some(ctrl) = slot_batch.borrow().as_ref()
            && let Err(err) = ctrl.worker.send(FsRequest::BatchRename { pairs })
        {
            ctrl.set_status_message(&err, true);
        }
    });

    let picker_bar = if config.mode.is_picker() {
        let slot_confirm = controller_slot.clone();
        let slot_cancel = controller_slot.clone();
        Some(PickerBar::new(
            config.mode.clone(),
            config.start_dir.clone(),
            move |paths| {
                if let Some(ctrl) = slot_confirm.borrow().as_ref() {
                    ctrl.confirm_picker(paths);
                }
            },
            move || {
                if let Some(ctrl) = slot_cancel.borrow().as_ref() {
                    ctrl.window.close();
                }
            },
        ))
    } else {
        None
    };

    let bottom_preview_slot = GtkBox::new(Orientation::Vertical, 0);
    bottom_preview_slot.set_overflow(gtk4::Overflow::Hidden);
    bottom_preview_slot.set_hexpand(true);

    let right_preview_slot = GtkBox::new(Orientation::Vertical, 0);
    right_preview_slot.set_overflow(gtk4::Overflow::Hidden);
    right_preview_slot.set_vexpand(true);
    right_preview_slot.append(preview_panel.widget());

    let terminal_slot = GtkBox::new(Orientation::Vertical, 0);
    terminal_slot.set_overflow(gtk4::Overflow::Hidden);
    terminal_slot.set_vexpand(true);
    terminal_slot.append(terminal_panel.widget());

    let pane_paned = Paned::new(Orientation::Horizontal);
    pane_paned.add_css_class("nixfile-split-paned");
    pane_paned.set_overflow(gtk4::Overflow::Hidden);
    pane_paned.set_hexpand(true);
    pane_paned.set_vexpand(true);
    pane_paned.set_wide_handle(false);
    pane_paned.set_resize_start_child(true);
    pane_paned.set_resize_end_child(true);
    pane_paned.set_shrink_start_child(false);
    pane_paned.set_shrink_end_child(false);
    pane_paned.set_start_child(Some(&primary_pane.root));

    let viewport_slot = GtkBox::new(Orientation::Vertical, 0);
    viewport_slot.set_overflow(gtk4::Overflow::Hidden);
    viewport_slot.set_hexpand(true);
    viewport_slot.set_vexpand(true);
    viewport_slot.append(&pane_paned);

    let center_column = GtkBox::new(Orientation::Vertical, 0);
    center_column.set_overflow(gtk4::Overflow::Hidden);
    center_column.set_hexpand(true);
    center_column.set_vexpand(true);
    center_column.append(&viewport_slot);
    center_column.append(&bottom_preview_slot);

    let main_area = GtkBox::new(Orientation::Horizontal, 0);
    main_area.set_overflow(gtk4::Overflow::Hidden);
    main_area.set_hexpand(true);
    main_area.set_vexpand(true);
    main_area.append(&center_column);
    main_area.append(&right_preview_slot);
    main_area.append(&terminal_slot);

    let content_box = GtkBox::new(Orientation::Vertical, 0);
    content_box.add_css_class("nixfile-content");
    content_box.set_hexpand(true);
    content_box.set_vexpand(true);
    content_box.append(&action_bar);
    content_box.append(&prompt_revealer);
    content_box.append(&main_area);
    content_box.append(&status_bar);

    let paned = Paned::new(Orientation::Horizontal);
    paned.set_start_child(Some(sidebar.widget()));
    paned.set_end_child(Some(&content_box));
    paned.set_position(170);
    paned.set_resize_start_child(false);
    paned.set_shrink_start_child(false);
    paned.set_vexpand(true);

    let base_root = GtkBox::new(Orientation::Vertical, 0);
    base_root.append(&paned);
    if let Some(bar) = &picker_bar {
        base_root.append(bar.widget());
    }

    let overlay = Overlay::new();
    overlay.set_child(Some(&base_root));
    overlay.add_overlay(image_viewer.widget());
    overlay.add_overlay(command_palette.widget());
    overlay.add_overlay(batch_rename_dialog.widget());
    window.set_child(Some(&overlay));

    let controller = Rc::new(WindowController {
        window: window.clone(),
        config: config.clone(),
        worker,
        preview_worker,
        media,
        sidebar,
        pane_paned,
        primary_pane,
        secondary_pane,
        workspace: RefCell::new(WorkspaceTabs::new(config.start_dir.clone())),
        preview_panel,
        terminal_panel,
        right_preview_slot,
        bottom_preview_slot,
        image_viewer,
        command_palette,
        batch_rename_dialog,
        picker_bar,
        toolbar: ActionToolbar {
            copy_btn: copy_btn.clone(),
            cut_btn: cut_btn.clone(),
            paste_btn: paste_btn.clone(),
            rename_btn: rename_btn.clone(),
            trash_btn: trash_btn.clone(),
            density_box: density_box.clone(),
            density_s_btn: density_s_btn.clone(),
            density_m_btn: density_m_btn.clone(),
            density_l_btn: density_l_btn.clone(),
            sort_btn: sort_btn.clone(),
        },
        back_btn: back_btn.clone(),
        forward_btn: forward_btn.clone(),
        up_btn: up_btn.clone(),
        path_stack: path_stack.clone(),
        breadcrumbs_box,
        path_entry: path_entry.clone(),
        grid_btn: grid_btn.clone(),
        list_btn: list_btn.clone(),
        split_btn: split_btn.clone(),
        inspector_btn: inspector_btn.clone(),
        filter_btn: filter_btn.clone(),
        filter_entry: filter_entry.clone(),
        scope_here_btn: scope_here_btn.clone(),
        scope_sub_btn: scope_sub_btn.clone(),
        scope_home_btn: scope_home_btn.clone(),
        prompt_revealer: prompt_revealer.clone(),
        prompt_title,
        prompt_entry: prompt_entry.clone(),
        status_count_label,
        status_msg_label,
        show_hidden: Cell::new(false),
        sort_field: Cell::new(SortField::Name),
        sort_order: Cell::new(SortOrder::Asc),
        next_list_request_id: Cell::new(0),
        search_request_id: Cell::new(0),
        search_generation: Cell::new(0),
        search_scope: Cell::new(SearchScope::CurrentDir),
        preview_request_id: Cell::new(0),
        inspector_pinned_off: Cell::new(false),
        filter_query: RefCell::new(String::new()),
        clipboard: RefCell::new(None),
        undo_stack: RefCell::new(UndoStack::default()),
        known_places: RefCell::new(Vec::new()),
        pinned_paths: RefCell::new(HashSet::new()),
        prompt_mode: RefCell::new(None),
    });

    *controller_slot.borrow_mut() = Some(controller.clone());

    wire_header_and_bars(
        &controller,
        &refresh_btn,
        &edit_path_btn,
        &new_folder_btn,
        &terminal_btn,
        &prompt_cancel_btn,
        &prompt_apply_btn,
    );
    wire_shortcuts(&controller);
    controller.update_toolbar_sensitivity(&[]);

    let closed = Rc::new(Cell::new(false));
    let closed_flag = closed.clone();
    let ctrl_close = controller.clone();
    let css_provider_close = css_provider.clone();
    window.connect_close_request(move |_| {
        closed_flag.set(true);
        WAKE_HANDLERS.with(|handlers| {
            handlers.borrow_mut().remove(&window_id);
        });
        if let Some(display) = gdk::Display::default() {
            gtk4::style_context_remove_provider_for_display(&display, &css_provider_close);
        }
        ctrl_close.preview_panel.stop_media();
        ctrl_close.primary_pane.file_view.unparent_popover();
        ctrl_close.secondary_pane.file_view.unparent_popover();
        glib::Propagation::Proceed
    });

    let ctrl_wake = controller.clone();
    let closed_wake = closed;
    let wake_handler: WakeHandler = Rc::new(move || {
        if closed_wake.get() {
            return;
        }
        ctrl_wake.poll_workers();
        if mount_watcher.take_changed() {
            ctrl_wake.handle_mounts_changed();
        }
        if let Some(update) = theme_watcher.try_recv_latest() {
            css_provider.load_from_string(&update.css);
            let palette = update.palette;
            if palette.mode.eq_ignore_ascii_case("light") {
                ctrl_wake.window.add_css_class("nixfile-light");
            } else {
                ctrl_wake.window.remove_css_class("nixfile-light");
            }
            if let Some(settings) = gtk4::Settings::default() {
                settings.set_gtk_icon_theme_name(Some(update.icon_theme));
            }
            ctrl_wake.media.update_palette(palette.clone());
            ctrl_wake.sidebar.refresh_icons();
            ctrl_wake.primary_pane.file_view.refresh_icons();
            ctrl_wake.secondary_pane.file_view.refresh_icons();
            ctrl_wake.preview_panel.refresh_icon();
            ctrl_wake.terminal_panel.apply_palette(&palette);
        }
    });
    WAKE_HANDLERS.with(|handlers| {
        handlers.borrow_mut().insert(window_id, wake_handler.clone());
    });
    wake_handler();

    controller.request_places_refresh();
    controller.navigate_to(config.start_dir.clone(), true);
    window.present();
    controller.active_file_view().focus_view();
}

fn build_pane_view(
    pane_id: PaneId,
    media: Rc<MediaManager>,
    initial_dir: PathBuf,
    controller_slot: Rc<RefCell<Option<Rc<WindowController>>>>,
) -> PaneView {
    let slot_act = controller_slot.clone();
    let slot_sel = controller_slot.clone();
    let slot_sort = controller_slot.clone();
    let slot_action = controller_slot.clone();
    let slot_drop = controller_slot.clone();
    let slot_new_tab = controller_slot.clone();
    let slot_paste = controller_slot.clone();

    let file_view = FileView::new(
        media,
        initial_dir,
        move |entry| {
            if let Some(ctrl) = slot_act.borrow().as_ref() {
                ctrl.set_active_pane(pane_id);
                ctrl.activate_entry(entry);
            }
        },
        move |entries| {
            if let Some(ctrl) = slot_sel.borrow().as_ref()
                && ctrl.active_pane_id() == pane_id
            {
                ctrl.on_selection_changed(entries);
            }
        },
        move |field| {
            if let Some(ctrl) = slot_sort.borrow().as_ref() {
                ctrl.set_active_pane(pane_id);
                ctrl.toggle_sort(field);
            }
        },
        move |action| {
            if let Some(ctrl) = slot_action.borrow().as_ref() {
                ctrl.set_active_pane(pane_id);
                ctrl.dispatch_action(action);
            }
        },
        move |sources, dest, mode| {
            if let Some(ctrl) = slot_drop.borrow().as_ref() {
                ctrl.handle_drop(sources, dest, mode);
            }
        },
        move |dir| {
            if let Some(ctrl) = slot_new_tab.borrow().as_ref() {
                ctrl.set_active_pane(pane_id);
                ctrl.open_new_tab(pane_id, dir);
            }
        },
        move || {
            slot_paste
                .borrow()
                .as_ref()
                .is_some_and(|ctrl| ctrl.can_paste())
        },
    );

    let pane_path_label = Label::new(None);
    pane_path_label.set_halign(Align::Start);
    pane_path_label.set_hexpand(true);
    pane_path_label.set_ellipsize(gtk4::pango::EllipsizeMode::Start);
    pane_path_label.add_css_class("nixfile-pane-path");

    let pane_header = GtkBox::new(Orientation::Horizontal, 6);
    pane_header.add_css_class("nixfile-pane-header");
    pane_header.set_visible(false);
    pane_header.append(&pane_path_label);

    if pane_id == PaneId::Secondary {
        let close_split_btn = Button::from_icon_name("window-close-symbolic");
        close_split_btn.set_tooltip_text(Some("Cerrar panel dividido (F3)"));
        close_split_btn.add_css_class("nixfile-pane-close-btn");
        let slot_close = controller_slot.clone();
        close_split_btn.connect_clicked(move |_| {
            if let Some(ctrl) = slot_close.borrow().as_ref() {
                ctrl.set_split_enabled(false);
            }
        });
        pane_header.append(&close_split_btn);
    }

    let tab_bar = GtkBox::new(Orientation::Horizontal, 2);
    tab_bar.add_css_class("nixfile-tab-bar");
    tab_bar.set_visible(false);

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.add_css_class("nixfile-pane");
    root.set_overflow(gtk4::Overflow::Hidden);
    root.set_hexpand(true);
    root.set_vexpand(true);
    root.append(&pane_header);
    root.append(&tab_bar);
    root.append(file_view.widget());

    let focus_click = GestureClick::builder().button(0).build();
    focus_click.set_propagation_phase(PropagationPhase::Capture);
    let slot_focus = controller_slot;
    focus_click.connect_pressed(move |_, _, _, _| {
        if let Some(ctrl) = slot_focus.borrow().as_ref() {
            ctrl.set_active_pane(pane_id);
        }
    });
    root.add_controller(focus_click);

    PaneView {
        pane_id,
        root,
        pane_header,
        pane_path_label,
        tab_bar,
        file_view,
        active_request_id: Cell::new(0),
        all_entries: RefCell::new(Vec::new()),
        visible_entries: RefCell::new(Vec::new()),
    }
}

fn make_toolbar_btn(icon_name: &str, label: &str, tooltip: &str) -> Button {
    let inner = GtkBox::new(Orientation::Horizontal, 6);
    let icon = gtk4::Image::from_icon_name(icon_name);
    icon.set_pixel_size(15);
    let text = Label::new(Some(label));
    inner.append(&icon);
    inner.append(&text);

    let btn = Button::builder()
        .child(&inner)
        .tooltip_text(tooltip)
        .build();
    btn.add_css_class("nixfile-tool-btn");
    btn
}

fn wire_header_and_bars(
    ctrl: &Rc<WindowController>,
    refresh_btn: &Button,
    edit_path_btn: &Button,
    new_folder_btn: &Button,
    terminal_btn: &Button,
    prompt_cancel_btn: &Button,
    prompt_apply_btn: &Button,
) {
    let c = ctrl.clone();
    ctrl.back_btn.connect_clicked(move |_| c.go_back());

    let c = ctrl.clone();
    ctrl.forward_btn.connect_clicked(move |_| c.go_forward());

    let c = ctrl.clone();
    ctrl.up_btn.connect_clicked(move |_| c.go_up());

    let c = ctrl.clone();
    refresh_btn.connect_clicked(move |_| c.dispatch_action(FileAction::Refresh));

    let c = ctrl.clone();
    edit_path_btn.connect_clicked(move |_| c.open_path_entry());

    let c = ctrl.clone();
    ctrl.path_entry.connect_activate(move |entry| {
        let target = expand_user_path(entry.text().trim());
        c.close_path_entry();
        if !target.as_os_str().is_empty() {
            c.navigate_to(target, true);
        }
    });

    let c = ctrl.clone();
    ctrl.grid_btn.connect_toggled(move |btn| {
        if btn.is_active() {
            c.primary_pane.file_view.set_view_mode(ViewMode::Grid);
            c.secondary_pane.file_view.set_view_mode(ViewMode::Grid);
            c.toolbar.density_box.set_visible(true);
        }
    });

    let c = ctrl.clone();
    ctrl.list_btn.connect_toggled(move |btn| {
        if btn.is_active() {
            c.primary_pane.file_view.set_view_mode(ViewMode::List);
            c.secondary_pane.file_view.set_view_mode(ViewMode::List);
            c.toolbar.density_box.set_visible(false);
        }
    });

    let c = ctrl.clone();
    ctrl.split_btn.connect_toggled(move |btn| {
        c.set_split_enabled(btn.is_active());
    });

    let wire_density = |btn: &ToggleButton, density: GridDensity| {
        let c = ctrl.clone();
        btn.connect_toggled(move |b| {
            if b.is_active() {
                c.primary_pane.file_view.set_grid_density(density);
                c.secondary_pane.file_view.set_grid_density(density);
            }
        });
    };
    wire_density(&ctrl.toolbar.density_s_btn, GridDensity::Compact);
    wire_density(&ctrl.toolbar.density_m_btn, GridDensity::Medium);
    wire_density(&ctrl.toolbar.density_l_btn, GridDensity::Large);

    for pane in [&ctrl.primary_pane, &ctrl.secondary_pane] {
        let scroll_ctrl = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        scroll_ctrl.set_propagation_phase(PropagationPhase::Capture);
        let c_scroll = ctrl.clone();
        scroll_ctrl.connect_scroll(move |controller, _, dy| {
            let mods = controller.current_event_state();
            if !mods.contains(gdk::ModifierType::CONTROL_MASK) || !c_scroll.grid_btn.is_active() {
                return glib::Propagation::Proceed;
            }
            let delta = if dy < 0.0 { 1 } else { -1 };
            let next = c_scroll.primary_pane.file_view.grid_density().step(delta);
            c_scroll.set_grid_density_ui(next);
            glib::Propagation::Stop
        });
        pane.file_view.widget().add_controller(scroll_ctrl);
    }

    let c = ctrl.clone();
    ctrl.inspector_btn.connect_toggled(move |btn| {
        let active = btn.is_active();
        c.inspector_pinned_off.set(!active);
        c.sync_preview_dock();
        c.preview_panel.set_open(active);
        if active
            && let Some(entry) = c.active_file_view().selected_entries().into_iter().next()
        {
            c.inspect_selected_entry(&entry);
        }
    });

    let c = ctrl.clone();
    ctrl.filter_btn.connect_toggled(move |btn| {
        if btn.is_active() {
            c.path_stack.set_visible_child_name("search");
            c.filter_entry.grab_focus();
        } else {
            c.close_filter_bar();
        }
    });

    let c = ctrl.clone();
    ctrl.filter_entry.connect_search_changed(move |entry| {
        *c.filter_query.borrow_mut() = entry.text().to_string();
        c.trigger_search_or_filter();
    });

    let wire_scope = |btn: &ToggleButton, scope: SearchScope| {
        let c = ctrl.clone();
        btn.connect_toggled(move |b| {
            if b.is_active() {
                c.search_scope.set(scope);
                c.trigger_search_or_filter();
                c.filter_entry.grab_focus();
            }
        });
    };
    wire_scope(&ctrl.scope_here_btn, SearchScope::CurrentDir);
    wire_scope(&ctrl.scope_sub_btn, SearchScope::Subfolders);
    wire_scope(&ctrl.scope_home_btn, SearchScope::Home);

    // Action toolbar buttons -> single shared dispatch_action
    let wire_act = |btn: &Button, action: FileAction| {
        let c = ctrl.clone();
        btn.connect_clicked(move |_| c.dispatch_action(action));
    };
    wire_act(new_folder_btn, FileAction::NewFolder);
    wire_act(terminal_btn, FileAction::OpenTerminal);
    wire_act(&ctrl.toolbar.copy_btn, FileAction::Copy);
    wire_act(&ctrl.toolbar.cut_btn, FileAction::Cut);
    wire_act(&ctrl.toolbar.paste_btn, FileAction::Paste);
    wire_act(&ctrl.toolbar.rename_btn, FileAction::Rename);
    wire_act(&ctrl.toolbar.trash_btn, FileAction::Trash);

    let c = ctrl.clone();
    ctrl.toolbar.sort_btn.connect_clicked(move |_| {
        let next = match (c.sort_field.get(), c.sort_order.get()) {
            (SortField::Name, SortOrder::Asc) => (SortField::Name, SortOrder::Desc),
            (SortField::Name, SortOrder::Desc) => (SortField::Modified, SortOrder::Desc),
            (SortField::Modified, SortOrder::Desc) => (SortField::Size, SortOrder::Desc),
            _ => (SortField::Name, SortOrder::Asc),
        };
        c.apply_sort(next.0, next.1);
    });

    let c = ctrl.clone();
    prompt_cancel_btn.connect_clicked(move |_| c.close_inline_prompt());

    let c = ctrl.clone();
    prompt_apply_btn.connect_clicked(move |_| c.submit_inline_prompt());

    let c = ctrl.clone();
    ctrl.prompt_entry
        .connect_activate(move |_| c.submit_inline_prompt());
}

fn wire_shortcuts(ctrl: &Rc<WindowController>) {
    let key_ctrl = EventControllerKey::new();
    key_ctrl.set_propagation_phase(PropagationPhase::Capture);

    let c = ctrl.clone();
    key_ctrl.connect_key_pressed(move |_, key, _, mods| {
        let has_ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let has_alt = mods.contains(gdk::ModifierType::ALT_MASK);
        let has_shift = mods.contains(gdk::ModifierType::SHIFT_MASK);

        if c.image_viewer.is_open() {
            match key {
                gdk::Key::Escape | gdk::Key::space => {
                    c.image_viewer.close();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Left => {
                    c.image_viewer.step(-1);
                    return glib::Propagation::Stop;
                }
                gdk::Key::Right => {
                    c.image_viewer.step(1);
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Stop,
            }
        }

        if c.batch_rename_dialog.is_open() {
            if key == gdk::Key::Escape {
                c.batch_rename_dialog.close();
                c.active_file_view().focus_view();
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        if c.command_palette.is_open() {
            if key == gdk::Key::Escape {
                c.command_palette.close();
                c.active_file_view().focus_view();
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        if has_ctrl && !has_shift && matches!(key, gdk::Key::k | gdk::Key::K) {
            c.open_command_palette();
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F3 && !has_ctrl && !has_alt {
            c.split_btn.set_active(!c.split_btn.is_active());
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F4 && !has_ctrl && !has_alt {
            c.dispatch_action(FileAction::OpenTerminal);
            return glib::Propagation::Stop;
        }
        if c.terminal_panel.focus_terminal() {
            return glib::Propagation::Proceed;
        }
        if key == gdk::Key::Escape {
            return c.handle_escape();
        }
        if has_ctrl && !has_shift && matches!(key, gdk::Key::t | gdk::Key::T) {
            let pane = c.active_pane_id();
            let dir = c.active_dir();
            c.open_new_tab(pane, dir);
            return glib::Propagation::Stop;
        }
        if has_ctrl && !has_shift && matches!(key, gdk::Key::w | gdk::Key::W) {
            c.close_current_tab_or_split();
            return glib::Propagation::Stop;
        }
        if has_ctrl && (key == gdk::Key::Tab || key == gdk::Key::Page_Down) {
            c.cycle_active_tab(1);
            return glib::Propagation::Stop;
        }
        if has_ctrl && (key == gdk::Key::ISO_Left_Tab || key == gdk::Key::Page_Up) {
            c.cycle_active_tab(-1);
            return glib::Propagation::Stop;
        }
        if has_alt && !has_ctrl {
            let digit_idx = match key {
                gdk::Key::_1 => Some(0),
                gdk::Key::_2 => Some(1),
                gdk::Key::_3 => Some(2),
                gdk::Key::_4 => Some(3),
                gdk::Key::_5 => Some(4),
                gdk::Key::_6 => Some(5),
                gdk::Key::_7 => Some(6),
                gdk::Key::_8 => Some(7),
                gdk::Key::_9 => Some(8),
                _ => None,
            };
            if let Some(idx) = digit_idx {
                let pane = c.active_pane_id();
                c.switch_to_tab(pane, idx);
                return glib::Propagation::Stop;
            }
        }
        if has_ctrl && matches!(key, gdk::Key::l | gdk::Key::L) {
            c.open_path_entry();
            return glib::Propagation::Stop;
        }
        if has_ctrl && has_shift && matches!(key, gdk::Key::f | gdk::Key::F) {
            c.open_global_search();
            return glib::Propagation::Stop;
        }
        if has_ctrl && !has_shift && matches!(key, gdk::Key::f | gdk::Key::F) {
            c.open_filter_bar();
            return glib::Propagation::Stop;
        }
        if has_ctrl && matches!(key, gdk::Key::h | gdk::Key::H) {
            c.dispatch_action(FileAction::ToggleHidden);
            return glib::Propagation::Stop;
        }
        if has_ctrl && matches!(key, gdk::Key::i | gdk::Key::I) {
            c.inspector_btn.set_active(!c.inspector_btn.is_active());
            return glib::Propagation::Stop;
        }
        if has_alt && key == gdk::Key::Left {
            c.go_back();
            return glib::Propagation::Stop;
        }
        if has_alt && key == gdk::Key::Right {
            c.go_forward();
            return glib::Propagation::Stop;
        }
        if has_alt && key == gdk::Key::Up {
            c.go_up();
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F5 || (has_ctrl && matches!(key, gdk::Key::r | gdk::Key::R)) {
            c.dispatch_action(FileAction::Refresh);
            return glib::Propagation::Stop;
        }
        if has_ctrl
            && matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
            && let Some(bar) = &c.picker_bar
            && bar.trigger_confirm()
        {
            return glib::Propagation::Stop;
        }

        if is_text_input_focused(&c.window) {
            return glib::Propagation::Proceed;
        }

        if key == gdk::Key::Tab && !has_ctrl && !has_alt && c.workspace.borrow().is_split() {
            let other = c.active_pane_id().other();
            c.set_active_pane(other);
            c.active_file_view().focus_view();
            return glib::Propagation::Stop;
        }

        if key == gdk::Key::space
            && !has_ctrl
            && !has_alt
            && let Some(entry) = c.active_file_view().selected_entries().into_iter().next()
        {
            if !entry.is_dir && is_image_path(&entry.path) {
                c.open_image_viewer(&entry);
            } else {
                c.inspector_btn.set_active(!c.inspector_btn.is_active());
            }
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::slash && !has_ctrl && !has_alt {
            c.open_filter_bar();
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::BackSpace && !has_ctrl && !has_alt {
            c.go_up();
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F2 && !has_ctrl && !has_alt {
            c.dispatch_action(FileAction::Rename);
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::Delete && !has_ctrl && !has_alt {
            c.dispatch_action(FileAction::Trash);
            return glib::Propagation::Stop;
        }
        if has_ctrl && has_shift && matches!(key, gdk::Key::n | gdk::Key::N) {
            c.dispatch_action(FileAction::NewFolder);
            return glib::Propagation::Stop;
        }
        if has_ctrl && !has_shift && matches!(key, gdk::Key::c | gdk::Key::C) {
            c.dispatch_action(FileAction::Copy);
            return glib::Propagation::Stop;
        }
        if has_ctrl && !has_shift && matches!(key, gdk::Key::x | gdk::Key::X) {
            c.dispatch_action(FileAction::Cut);
            return glib::Propagation::Stop;
        }
        if has_ctrl && !has_shift && matches!(key, gdk::Key::v | gdk::Key::V) {
            c.dispatch_action(FileAction::Paste);
            return glib::Propagation::Stop;
        }
        if has_ctrl && !has_shift && matches!(key, gdk::Key::z | gdk::Key::Z) {
            c.undo_last_action();
            return glib::Propagation::Stop;
        }
        if has_ctrl && !has_shift && matches!(key, gdk::Key::a | gdk::Key::A) {
            c.active_file_view().select_all();
            return glib::Propagation::Stop;
        }
        if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
            && let Some(bar) = &c.picker_bar
        {
            let selected = c.active_file_view().selected_entries();
            let entering_single_dir = selected.len() == 1 && selected[0].is_dir;
            if !entering_single_dir && bar.trigger_confirm() {
                return glib::Propagation::Stop;
            }
        }

        glib::Propagation::Proceed
    });

    ctrl.window.add_controller(key_ctrl);
}

impl WindowController {
    fn pane_view(&self, pane: PaneId) -> &PaneView {
        match pane {
            PaneId::Primary => &self.primary_pane,
            PaneId::Secondary => &self.secondary_pane,
        }
    }

    fn active_pane_id(&self) -> PaneId {
        self.workspace.borrow().active_pane()
    }

    fn active_pane_view(&self) -> &PaneView {
        self.pane_view(self.active_pane_id())
    }

    fn active_file_view(&self) -> &Rc<FileView> {
        &self.active_pane_view().file_view
    }

    fn active_dir(&self) -> PathBuf {
        self.workspace
            .borrow()
            .active_pane_tabs()
            .active_tab()
            .dir
            .clone()
    }

    fn navigate_to(self: &Rc<Self>, dir: PathBuf, push_history: bool) {
        let pane = self.active_pane_id();
        self.navigate_pane(pane, dir, push_history);
    }

    fn navigate_pane(self: &Rc<Self>, pane: PaneId, dir: PathBuf, push_history: bool) {
        let dir_changed = {
            let mut ws = self.workspace.borrow_mut();
            ws.pane_mut(pane)
                .active_tab_mut()
                .navigate(dir.clone(), push_history)
        };

        let pv = self.pane_view(pane);
        pv.file_view.set_current_dir(&dir);
        pv.pane_path_label.set_text(&format_compact_pane_path(&dir));
        self.rebuild_tab_bar(pane);

        let is_active = pane == self.active_pane_id();
        if is_active {
            self.terminal_panel.set_current_dir(&dir);

            if dir_changed {
                self.search_request_id
                    .set(self.search_request_id.get().wrapping_add(1));
                self.search_generation
                    .set(self.search_generation.get().wrapping_add(1));
                if !self.filter_query.borrow().is_empty() {
                    self.filter_query.borrow_mut().clear();
                    self.filter_entry.set_text("");
                }
                if self.path_stack.visible_child_name().as_deref() == Some("search") {
                    self.path_stack.set_visible_child_name("crumbs");
                    if self.filter_btn.is_active() {
                        self.filter_btn.set_active(false);
                    }
                }
                self.preview_panel.clear();
                if self.inspector_btn.is_active() {
                    self.inspector_btn.set_active(false);
                }
                self.inspector_pinned_off.set(false);
            }

            self.sync_active_pane_chrome();
        }

        let next_id = self.next_list_request_id.get().wrapping_add(1);
        self.next_list_request_id.set(next_id);
        pv.active_request_id.set(next_id);

        if let Err(err) = self.worker.send(FsRequest::ListDir {
            request_id: next_id,
            dir,
            show_hidden: self.show_hidden.get(),
            sort_field: self.sort_field.get(),
            sort_order: self.sort_order.get(),
        }) {
            self.set_status_message(&err, true);
        }
    }

    fn reload_all_open_panes(self: &Rc<Self>) {
        let (primary_dir, secondary_dir) = {
            let ws = self.workspace.borrow();
            let p = ws.pane(PaneId::Primary).active_tab().dir.clone();
            let s = ws
                .is_split()
                .then(|| ws.pane(PaneId::Secondary).active_tab().dir.clone());
            (p, s)
        };
        self.navigate_pane(PaneId::Primary, primary_dir, false);
        if let Some(dir) = secondary_dir {
            self.navigate_pane(PaneId::Secondary, dir, false);
        }
    }

    fn set_active_pane(self: &Rc<Self>, pane: PaneId) {
        let changed = self.workspace.borrow_mut().set_active_pane(pane);
        if !changed {
            return;
        }
        self.sync_active_pane_chrome();
        let selected = self.active_file_view().selected_entries();
        self.update_status_count(&selected);
        self.update_toolbar_sensitivity(&selected);
        if let Some(first) = selected.first() {
            self.inspect_selected_entry(first);
        } else if !self.inspector_btn.is_active() {
            self.preview_panel.clear();
        }
    }

    fn set_split_enabled(self: &Rc<Self>, enabled: bool) {
        let currently_split = self.workspace.borrow().is_split();
        if enabled == currently_split {
            return;
        }
        if enabled {
            let split_dir = self.workspace.borrow_mut().open_split();
            self.pane_paned
                .set_end_child(Some(&self.secondary_pane.root));
            let width = self.pane_paned.width();
            if width > 200 {
                self.pane_paned.set_position(width / 2);
            }
            if !self.split_btn.is_active() {
                self.split_btn.set_active(true);
            }
            self.navigate_pane(PaneId::Secondary, split_dir, false);
            self.sync_active_pane_chrome();
            self.secondary_pane.file_view.focus_view();
        } else {
            self.workspace.borrow_mut().close_split();
            self.pane_paned.set_end_child(None::<&gtk4::Widget>);
            if self.split_btn.is_active() {
                self.split_btn.set_active(false);
            }
            self.sync_active_pane_chrome();
            self.primary_pane.file_view.focus_view();
        }
    }

    fn open_new_tab(self: &Rc<Self>, pane: PaneId, dir: PathBuf) {
        self.workspace.borrow_mut().pane_mut(pane).open_tab(dir.clone());
        self.navigate_pane(pane, dir, false);
        self.pane_view(pane).file_view.focus_view();
    }

    fn close_tab_at(self: &Rc<Self>, pane: PaneId, idx: usize) {
        let next_dir = {
            let mut ws = self.workspace.borrow_mut();
            if ws.pane_mut(pane).close_tab(idx).is_some() {
                Some(ws.pane(pane).active_tab().dir.clone())
            } else {
                None
            }
        };
        if let Some(dir) = next_dir {
            self.navigate_pane(pane, dir, false);
            self.pane_view(pane).file_view.focus_view();
        }
    }

    fn close_current_tab_or_split(self: &Rc<Self>) {
        let pane = self.active_pane_id();
        let (tab_count, active_idx, is_split) = {
            let ws = self.workspace.borrow();
            let tabs = ws.pane(pane);
            (tabs.len(), tabs.active_index(), ws.is_split())
        };
        if tab_count > 1 {
            self.close_tab_at(pane, active_idx);
        } else if is_split {
            self.set_split_enabled(false);
        }
    }

    fn switch_to_tab(self: &Rc<Self>, pane: PaneId, idx: usize) {
        let next_dir = {
            let mut ws = self.workspace.borrow_mut();
            if ws.pane_mut(pane).switch_to(idx) {
                Some(ws.pane(pane).active_tab().dir.clone())
            } else {
                None
            }
        };
        if let Some(dir) = next_dir {
            self.navigate_pane(pane, dir, false);
            self.pane_view(pane).file_view.focus_view();
        }
    }

    fn cycle_active_tab(self: &Rc<Self>, delta: isize) {
        let pane = self.active_pane_id();
        let next_dir = {
            let mut ws = self.workspace.borrow_mut();
            if ws.pane_mut(pane).cycle(delta) {
                Some(ws.pane(pane).active_tab().dir.clone())
            } else {
                None
            }
        };
        if let Some(dir) = next_dir {
            self.navigate_pane(pane, dir, false);
            self.pane_view(pane).file_view.focus_view();
        }
    }

    fn rebuild_tab_bar(self: &Rc<Self>, pane: PaneId) {
        let pv = self.pane_view(pane);
        while let Some(child) = pv.tab_bar.first_child() {
            pv.tab_bar.remove(&child);
        }

        let (show_bar, tab_items, active_idx) = {
            let ws = self.workspace.borrow();
            let tabs = ws.pane(pane);
            let items: Vec<(String, PathBuf)> = tabs
                .tabs()
                .iter()
                .map(|t| (t.title(), t.dir.clone()))
                .collect();
            (tabs.show_tab_bar(), items, tabs.active_index())
        };

        pv.tab_bar.set_visible(show_bar);
        if !show_bar {
            return;
        }

        for (idx, (title, dir)) in tab_items.into_iter().enumerate() {
            let tab_item = GtkBox::new(Orientation::Horizontal, 2);
            tab_item.add_css_class("nixfile-tab-item");
            if idx == active_idx {
                tab_item.add_css_class("is-active");
            }

            let title_btn = Button::with_label(&title);
            title_btn.add_css_class("nixfile-tab-btn");
            title_btn.set_tooltip_text(Some(&dir.to_string_lossy()));
            if let Some(lbl) = title_btn.child().and_downcast::<Label>() {
                lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                lbl.set_max_width_chars(18);
            }
            let ctrl_sw = self.clone();
            title_btn.connect_clicked(move |_| {
                ctrl_sw.set_active_pane(pane);
                ctrl_sw.switch_to_tab(pane, idx);
            });

            // Middle-click on tab closes it
            let mid_close = GestureClick::builder().button(2).build();
            let ctrl_mid = self.clone();
            mid_close.connect_released(move |_, _, _, _| {
                ctrl_mid.close_tab_at(pane, idx);
            });
            title_btn.add_controller(mid_close);

            let close_btn = Button::from_icon_name("window-close-symbolic");
            close_btn.add_css_class("nixfile-tab-close");
            close_btn.set_tooltip_text(Some("Cerrar pestaña (Ctrl+W)"));
            let ctrl_cl = self.clone();
            close_btn.connect_clicked(move |_| {
                ctrl_cl.close_tab_at(pane, idx);
            });

            tab_item.append(&title_btn);
            tab_item.append(&close_btn);
            pv.tab_bar.append(&tab_item);
        }

        let add_btn = Button::from_icon_name("list-add-symbolic");
        add_btn.add_css_class("nixfile-tab-add");
        add_btn.set_tooltip_text(Some("Nueva pestaña (Ctrl+T)"));
        let ctrl_add = self.clone();
        add_btn.connect_clicked(move |_| {
            ctrl_add.set_active_pane(pane);
            let dir = ctrl_add.workspace.borrow().pane(pane).active_tab().dir.clone();
            ctrl_add.open_new_tab(pane, dir);
        });
        pv.tab_bar.append(&add_btn);
    }

    fn sync_active_pane_chrome(self: &Rc<Self>) {
        let (is_split, active_pane, dir, primary_dir, secondary_dir) = {
            let ws = self.workspace.borrow();
            let active = ws.active_pane();
            let dir = ws.active_pane_tabs().active_tab().dir.clone();
            let p_dir = ws.pane(PaneId::Primary).active_tab().dir.clone();
            let s_dir = ws.pane(PaneId::Secondary).active_tab().dir.clone();
            (ws.is_split(), active, dir, p_dir, s_dir)
        };

        self.primary_pane.pane_header.set_visible(is_split);
        self.secondary_pane.pane_header.set_visible(is_split);
        self.primary_pane
            .pane_path_label
            .set_text(&format_compact_pane_path(&primary_dir));
        self.secondary_pane
            .pane_path_label
            .set_text(&format_compact_pane_path(&secondary_dir));

        for pv in [&self.primary_pane, &self.secondary_pane] {
            if is_split && pv.pane_id == active_pane {
                pv.root.add_css_class("is-active-pane");
                pv.root.remove_css_class("is-inactive-pane");
            } else if is_split {
                pv.root.remove_css_class("is-active-pane");
                pv.root.add_css_class("is-inactive-pane");
            } else {
                pv.root.remove_css_class("is-active-pane");
                pv.root.remove_css_class("is-inactive-pane");
            }
        }

        self.sidebar.set_active_path(&dir);
        self.rebuild_breadcrumbs(&dir);
        self.update_nav_buttons(&dir);
        self.terminal_panel.set_current_dir(&dir);

        if let Some(bar) = &self.picker_bar {
            bar.set_current_dir(&dir);
            bar.set_selection(self.active_file_view().selected_entries());
        }

        let title_name = tab_title_for_path(&dir);
        self.window.set_title(Some(&format!("{title_name} — Nixfile")));
    }

    fn handle_mounts_changed(self: &Rc<Self>) {
        self.request_places_refresh();

        let fallback = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let (primary_missing, secondary_missing) = {
            let ws = self.workspace.borrow();
            let p_dir = &ws.pane(PaneId::Primary).active_tab().dir;
            let p_missing = !p_dir.exists() && resolve_archive_path(p_dir).is_none();
            let s_missing = ws.is_split() && {
                let s_dir = &ws.pane(PaneId::Secondary).active_tab().dir;
                !s_dir.exists() && resolve_archive_path(s_dir).is_none()
            };
            (p_missing, s_missing)
        };

        if primary_missing {
            self.navigate_pane(PaneId::Primary, fallback.clone(), true);
        }
        if secondary_missing {
            self.navigate_pane(PaneId::Secondary, fallback, true);
        }
        if primary_missing || secondary_missing {
            self.set_status_message("Dispositivo desconectado — volviendo a Inicio", false);
        }
    }

    fn go_back(self: &Rc<Self>) {
        let pane = self.active_pane_id();
        let target = self
            .workspace
            .borrow_mut()
            .pane_mut(pane)
            .active_tab_mut()
            .go_back();
        if let Some(dir) = target {
            self.navigate_pane(pane, dir, false);
        }
    }

    fn go_forward(self: &Rc<Self>) {
        let pane = self.active_pane_id();
        let target = self
            .workspace
            .borrow_mut()
            .pane_mut(pane)
            .active_tab_mut()
            .go_forward();
        if let Some(dir) = target {
            self.navigate_pane(pane, dir, false);
        }
    }

    fn go_up(self: &Rc<Self>) {
        let parent = self.active_dir().parent().map(Path::to_path_buf);
        if let Some(dir) = parent {
            self.navigate_to(dir, true);
        }
    }

    fn update_nav_buttons(&self, dir: &Path) {
        let (can_back, can_forward) = {
            let ws = self.workspace.borrow();
            let tab = ws.active_pane_tabs().active_tab();
            (tab.can_go_back(), tab.can_go_forward())
        };
        self.back_btn.set_sensitive(can_back);
        self.forward_btn.set_sensitive(can_forward);
        self.up_btn.set_sensitive(dir.parent().is_some());
    }

    fn rebuild_breadcrumbs(self: &Rc<Self>, dir: &Path) {
        while let Some(child) = self.breadcrumbs_box.first_child() {
            self.breadcrumbs_box.remove(&child);
        }

        let mut accumulated = PathBuf::new();
        let components: Vec<(String, PathBuf)> = dir
            .components()
            .filter_map(|comp| match comp {
                Component::RootDir => {
                    accumulated.push("/");
                    Some(("/".to_string(), accumulated.clone()))
                }
                Component::Normal(part) => {
                    accumulated.push(part);
                    Some((part.to_string_lossy().into_owned(), accumulated.clone()))
                }
                _ => None,
            })
            .collect();

        let last_idx = components.len().saturating_sub(1);
        for (i, (label, path)) in components.into_iter().enumerate() {
            if i > 0 {
                let sep = Label::new(Some("›"));
                sep.add_css_class("nixfile-crumb-sep");
                self.breadcrumbs_box.append(&sep);
            }

            let btn = Button::with_label(&label);
            btn.add_css_class("nixfile-crumb-btn");
            if i == last_idx {
                btn.add_css_class("is-current");
            }

            let ctrl = self.clone();
            btn.connect_clicked(move |_| {
                ctrl.navigate_to(path.clone(), true);
            });
            self.breadcrumbs_box.append(&btn);
        }
    }

    fn open_path_entry(&self) {
        let current = self.active_dir().to_string_lossy().into_owned();
        self.path_entry.set_text(&current);
        self.path_stack.set_visible_child_name("entry");
        self.path_entry.grab_focus();
        self.path_entry.select_region(0, -1);
    }

    fn close_path_entry(&self) {
        self.path_stack.set_visible_child_name("crumbs");
        self.active_file_view().focus_view();
    }

    fn open_filter_bar(&self) {
        self.filter_btn.set_active(true);
        self.path_stack.set_visible_child_name("search");
        self.filter_entry.grab_focus();
    }

    fn open_global_search(&self) {
        self.scope_home_btn.set_active(true);
        self.open_filter_bar();
    }

    fn close_filter_bar(&self) {
        self.search_request_id
            .set(self.search_request_id.get().wrapping_add(1));
        self.search_generation
            .set(self.search_generation.get().wrapping_add(1));
        if self.path_stack.visible_child_name().as_deref() == Some("search") {
            self.path_stack.set_visible_child_name("crumbs");
        }
        if self.filter_btn.is_active() {
            self.filter_btn.set_active(false);
        }
        if !self.filter_query.borrow().is_empty() {
            self.filter_query.borrow_mut().clear();
            self.filter_entry.set_text("");
        }
        self.apply_filter_and_render();
        self.set_status_message("", false);
        self.active_file_view().focus_view();
    }

    fn trigger_search_or_filter(self: &Rc<Self>) {
        let query = self.filter_query.borrow().trim().to_string();
        let scope = self.search_scope.get();
        let generation = self.search_generation.get().wrapping_add(1);
        self.search_generation.set(generation);

        if query.is_empty() || scope == SearchScope::CurrentDir {
            self.search_request_id
                .set(self.search_request_id.get().wrapping_add(1));
            self.apply_filter_and_render();
            if query.is_empty() {
                self.set_status_message("", false);
            }
            return;
        }

        let ctrl = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(160), move || {
            if ctrl.search_generation.get() != generation {
                return;
            }
            let current_query = ctrl.filter_query.borrow().trim().to_string();
            let current_scope = ctrl.search_scope.get();
            if current_query.is_empty() || current_scope == SearchScope::CurrentDir {
                return;
            }
            let root = match current_scope {
                SearchScope::Home => dirs::home_dir().unwrap_or_else(|| ctrl.active_dir()),
                SearchScope::Subfolders | SearchScope::CurrentDir => ctrl.active_dir(),
            };
            let req_id = ctrl.search_request_id.get().wrapping_add(1);
            ctrl.search_request_id.set(req_id);
            let scope_label = match current_scope {
                SearchScope::Home => "~",
                SearchScope::Subfolders => "subcarpetas",
                SearchScope::CurrentDir => "esta carpeta",
            };
            ctrl.set_status_message(&format!("Buscando '{current_query}' en {scope_label}..."), false);
            if let Err(err) = ctrl.worker.send(FsRequest::Search {
                request_id: req_id,
                root,
                query: current_query,
                show_hidden: ctrl.show_hidden.get(),
                max_results: 250,
            }) {
                ctrl.set_status_message(&err, true);
            }
        });
    }

    fn sync_preview_dock(&self) {
        let desired = if self.terminal_panel.is_open() {
            PreviewDock::Bottom
        } else {
            PreviewDock::Right
        };
        if self.preview_panel.dock() == desired {
            return;
        }

        let preview_w = self.preview_panel.widget();
        if let Some(parent) = preview_w.parent().and_downcast::<GtkBox>() {
            parent.remove(preview_w);
        }
        match desired {
            PreviewDock::Right => self.right_preview_slot.append(preview_w),
            PreviewDock::Bottom => self.bottom_preview_slot.append(preview_w),
        }
        self.preview_panel.set_dock(desired);
    }

    fn close_inspector_panel(&self) {
        self.inspector_pinned_off.set(true);
        self.preview_panel.set_open(false);
        if self.inspector_btn.is_active() {
            self.inspector_btn.set_active(false);
        }
    }

    fn inspect_selected_entry(&self, entry: &FileEntry) {
        self.sync_preview_dock();
        let active_dir = self.active_dir();
        let is_external_result = entry.path.parent() != Some(active_dir.as_path());
        self.preview_panel.set_show_open_parent(is_external_result);
        self.preview_panel.show_entry(entry);
        if !self.inspector_pinned_off.get() {
            self.preview_panel.set_open(true);
            if !self.inspector_btn.is_active() {
                self.inspector_btn.set_active(true);
            }
        }

        let next_id = self.preview_request_id.get().wrapping_add(1);
        self.preview_request_id.set(next_id);
        let _ = self.preview_worker.send(PreviewRequest::Inspect {
            request_id: next_id,
            path: entry.path.clone(),
            is_dir: entry.is_dir,
        });
    }

    fn set_grid_density_ui(&self, density: GridDensity) {
        self.primary_pane.file_view.set_grid_density(density);
        self.secondary_pane.file_view.set_grid_density(density);
        match density {
            GridDensity::Compact => self.toolbar.density_s_btn.set_active(true),
            GridDensity::Medium => self.toolbar.density_m_btn.set_active(true),
            GridDensity::Large => self.toolbar.density_l_btn.set_active(true),
        }
    }

    fn open_image_viewer(&self, entry: &FileEntry) {
        self.preview_panel.stop_media();
        let images: Vec<FileEntry> = self
            .active_pane_view()
            .visible_entries
            .borrow()
            .iter()
            .filter(|e| !e.is_dir && is_image_path(&e.path))
            .cloned()
            .collect();
        if images.is_empty() {
            self.image_viewer.open(vec![entry.clone()], &entry.path);
        } else {
            self.image_viewer.open(images, &entry.path);
        }
    }

    fn open_inline_prompt(&self, mode: InlinePromptMode) {
        match &mode {
            InlinePromptMode::Rename(path) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.prompt_title.set_text("Renombrar:");
                self.prompt_entry.set_text(&name);
                self.prompt_revealer.set_reveal_child(true);
                self.prompt_entry.grab_focus();
                let stem_chars = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().chars().count() as i32)
                    .unwrap_or(-1);
                if stem_chars > 0 && !path.is_dir() {
                    self.prompt_entry.select_region(0, stem_chars);
                } else {
                    self.prompt_entry.select_region(0, -1);
                }
            }
            InlinePromptMode::NewFolder => {
                self.prompt_title.set_text("Nueva carpeta:");
                self.prompt_entry.set_text("");
                self.prompt_entry
                    .set_placeholder_text(Some("Nombre de la nueva carpeta..."));
                self.prompt_revealer.set_reveal_child(true);
                self.prompt_entry.grab_focus();
            }
        }
        *self.prompt_mode.borrow_mut() = Some(mode);
    }

    fn close_inline_prompt(&self) {
        *self.prompt_mode.borrow_mut() = None;
        self.prompt_revealer.set_reveal_child(false);
        self.active_file_view().focus_view();
    }

    fn submit_inline_prompt(&self) {
        let Some(mode) = self.prompt_mode.borrow().clone() else {
            return;
        };
        let input = self.prompt_entry.text().trim().to_string();
        if input.is_empty() || input.contains('/') {
            self.set_status_message("Nombre no válido", true);
            return;
        }

        let req = match mode {
            InlinePromptMode::Rename(from) => FsRequest::Rename {
                from,
                new_name: input,
            },
            InlinePromptMode::NewFolder => FsRequest::CreateDir {
                parent: self.active_dir(),
                name: input,
            },
        };

        self.close_inline_prompt();
        if let Err(err) = self.worker.send(req) {
            self.set_status_message(&err, true);
        }
    }

    fn handle_escape(&self) -> glib::Propagation {
        if self.prompt_revealer.reveals_child() {
            self.close_inline_prompt();
            return glib::Propagation::Stop;
        }
        if self.path_stack.visible_child_name().as_deref() == Some("entry") {
            self.close_path_entry();
            return glib::Propagation::Stop;
        }
        if self.path_stack.visible_child_name().as_deref() == Some("search") {
            self.close_filter_bar();
            return glib::Propagation::Stop;
        }
        if self.config.mode.is_picker() {
            self.window.close();
            return glib::Propagation::Stop;
        }
        if self.preview_panel.is_open() {
            self.close_inspector_panel();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    fn toggle_sort(&self, field: SortField) {
        let next_order = if self.sort_field.get() == field {
            match self.sort_order.get() {
                SortOrder::Asc => SortOrder::Desc,
                SortOrder::Desc => SortOrder::Asc,
            }
        } else {
            SortOrder::Asc
        };
        self.apply_sort(field, next_order);
    }

    fn apply_sort(&self, field: SortField, order: SortOrder) {
        self.sort_field.set(field);
        self.sort_order.set(order);
        self.primary_pane.file_view.update_sort_headers(field, order);
        self.secondary_pane
            .file_view
            .update_sort_headers(field, order);

        let field_name = match field {
            SortField::Name => "Nombre",
            SortField::Size => "Tamaño",
            SortField::Modified => "Fecha",
        };
        let arrow = match order {
            SortOrder::Asc => "↑",
            SortOrder::Desc => "↓",
        };
        self.toolbar
            .sort_btn
            .set_label(&format!("Orden: {field_name} {arrow}"));

        sort_entries(&mut self.primary_pane.all_entries.borrow_mut(), field, order);
        self.apply_filter_and_render_pane(PaneId::Primary);
        if self.workspace.borrow().is_split() {
            sort_entries(
                &mut self.secondary_pane.all_entries.borrow_mut(),
                field,
                order,
            );
            self.apply_filter_and_render_pane(PaneId::Secondary);
        }
    }

    fn apply_filter_and_render(&self) {
        self.apply_filter_and_render_pane(self.active_pane_id());
    }

    fn apply_filter_and_render_pane(&self, pane: PaneId) {
        let pv = self.pane_view(pane);
        let all = pv.all_entries.borrow();
        let is_active = pane == self.active_pane_id();
        let query = if is_active {
            self.filter_query.borrow().clone()
        } else {
            String::new()
        };
        let visible = filter_entries(&all, &query);
        let empty_msg = if query.trim().is_empty() {
            "Carpeta vacía"
        } else {
            "Sin coincidencias para el filtro"
        };
        pv.file_view.set_entries(&visible, empty_msg);
        *pv.visible_entries.borrow_mut() = visible;
        if is_active {
            self.update_status_count(&[]);
            self.update_toolbar_sensitivity(&[]);
        }
    }

    fn on_selection_changed(&self, selected: Vec<FileEntry>) {
        self.update_status_count(&selected);
        self.update_toolbar_sensitivity(&selected);

        if let Some(first) = selected.first() {
            self.inspect_selected_entry(first);
        } else if !self.inspector_btn.is_active() {
            self.preview_panel.clear();
        }

        if let Some(bar) = &self.picker_bar {
            bar.set_selection(selected);
        }
    }

    fn update_toolbar_sensitivity(&self, selected: &[FileEntry]) {
        let has_sel = !selected.is_empty();
        self.toolbar.copy_btn.set_sensitive(has_sel);
        self.toolbar.cut_btn.set_sensitive(has_sel);
        self.toolbar.trash_btn.set_sensitive(has_sel);
        self.toolbar.rename_btn.set_sensitive(has_sel);
        self.toolbar.paste_btn.set_sensitive(self.can_paste());
    }

    fn update_status_count(&self, selected: &[FileEntry]) {
        let total = self.active_file_view().entry_count();
        let text = if selected.is_empty() {
            format_count_label(total, "elemento", "elementos")
        } else {
            format!("{} de {} seleccionados", selected.len(), total)
        };
        self.status_count_label.set_text(&text);
    }

    fn set_status_message(&self, msg: &str, is_error: bool) {
        self.status_msg_label.set_text(msg);
        if is_error {
            self.status_msg_label.add_css_class("is-error");
        } else {
            self.status_msg_label.remove_css_class("is-error");
        }
    }

    fn activate_entry(self: &Rc<Self>, entry: FileEntry) {
        if entry.is_dir {
            self.navigate_to(entry.path, true);
            return;
        }

        match &self.config.mode {
            AppMode::Manager => {
                if is_supported_archive(&entry.path) && entry.path.is_file() {
                    self.navigate_to(entry.path, true);
                } else if resolve_archive_path(&entry.path).is_some() {
                    self.set_status_message(
                        "Archivo dentro de comprimido — usa Ctrl+K → Extraer archivo o clic derecho en el comprimido",
                        false,
                    );
                } else if is_image_path(&entry.path) {
                    self.open_image_viewer(&entry);
                } else if let Err(err) =
                    self.worker.send(FsRequest::OpenExternal { path: entry.path })
                {
                    self.set_status_message(&err, true);
                }
            }
            AppMode::PickFile | AppMode::PickFiles | AppMode::Save { .. } => {
                self.confirm_picker(vec![entry.path]);
            }
            AppMode::PickDir => {}
        }
    }

    fn handle_drop(&self, sources: Vec<PathBuf>, dest_dir: PathBuf, mode: TransferMode) {
        let sources: Vec<PathBuf> = sources
            .into_iter()
            .filter(|src| src.parent() != Some(dest_dir.as_path()) || mode == TransferMode::Copy)
            .collect();
        if sources.is_empty() {
            return;
        }
        if let Err(err) = self.worker.send(FsRequest::Transfer {
            sources,
            dest_dir,
            mode,
        }) {
            self.set_status_message(&err, true);
        }
    }

    fn confirm_picker(&self, paths: Vec<PathBuf>) {
        match write_picker_output(self.config.out_file.as_deref(), &paths) {
            Ok(()) => self.window.close(),
            Err(err) => self.set_status_message(&err, true),
        }
    }

    fn dispatch_action(self: &Rc<Self>, action: FileAction) {
        match action {
            FileAction::Open => {
                let selected = self.active_file_view().selected_entries();
                if let Some(entry) = selected.into_iter().next() {
                    self.activate_entry(entry);
                }
            }
            FileAction::OpenInNewTab => {
                if let Some(entry) = self.active_file_view().selected_entries().into_iter().next()
                    && entry.is_dir
                {
                    let pane = self.active_pane_id();
                    self.open_new_tab(pane, entry.path);
                }
            }
            FileAction::ExtractArchive => {
                let archive = self
                    .active_file_view()
                    .selected_entries()
                    .into_iter()
                    .next()
                    .map(|e| e.path)
                    .filter(|p| is_supported_archive(p) && p.is_file())
                    .or_else(|| resolve_archive_path(&self.active_dir()).map(|(a, _)| a));
                if let Some(archive) = archive {
                    self.set_status_message(
                        &format!("Extrayendo {}...", archive.display()),
                        false,
                    );
                    if let Err(err) = self.worker.send(FsRequest::ExtractArchive { archive }) {
                        self.set_status_message(&err, true);
                    }
                }
            }
            FileAction::Copy => self.stage_clipboard(TransferMode::Copy),
            FileAction::Cut => self.stage_clipboard(TransferMode::Move),
            FileAction::Paste => self.paste_from_clipboard(),
            FileAction::Rename => {
                let selected = self.active_file_view().selected_entries();
                if selected.len() == 1 {
                    self.open_inline_prompt(InlinePromptMode::Rename(selected[0].path.clone()));
                } else if selected.len() > 1 {
                    let paths = selected.into_iter().map(|e| e.path).collect();
                    self.batch_rename_dialog.open(paths);
                }
            }
            FileAction::NewFolder => {
                self.open_inline_prompt(InlinePromptMode::NewFolder);
            }
            FileAction::Trash => {
                let paths = self.active_file_view().selected_paths();
                if !paths.is_empty()
                    && let Err(err) = self.worker.send(FsRequest::Trash { paths })
                {
                    self.set_status_message(&err, true);
                }
            }
            FileAction::CopyPath => {
                let paths = self.active_file_view().selected_paths();
                if !paths.is_empty() {
                    let joined = paths
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("\n");
                    if let Some(display) = gdk::Display::default() {
                        display.clipboard().set_text(&joined);
                        self.set_status_message("Ruta copiada al portapapeles", false);
                    }
                }
            }
            FileAction::OpenParent => {
                if let Some(entry) = self.active_file_view().selected_entries().into_iter().next()
                    && let Some(parent) = entry.path.parent().map(Path::to_path_buf)
                {
                    self.close_filter_bar();
                    self.navigate_to(parent, true);
                    self.set_status_message("Abierta carpeta contenedora", false);
                }
            }
            FileAction::TogglePin => {
                if let Some(entry) = self.active_file_view().selected_entries().into_iter().next()
                    && entry.is_dir
                {
                    if self.pinned_paths.borrow().contains(&entry.path) {
                        self.unpin_sidebar_folder(&entry.path);
                    } else {
                        self.pin_sidebar_folder(&entry.path);
                    }
                }
            }
            FileAction::ToggleHidden => {
                let next = !self.show_hidden.get();
                self.show_hidden.set(next);
                self.set_status_message(
                    if next {
                        "Mostrando archivos ocultos"
                    } else {
                        "Archivos ocultos ocultados"
                    },
                    false,
                );
                self.reload_all_open_panes();
            }
            FileAction::OpenTerminal => {
                if self.terminal_panel.is_open() {
                    self.terminal_panel.set_open(false);
                } else {
                    let dir = self.active_dir();
                    self.terminal_panel.open_in(&dir);
                }
                self.sync_preview_dock();
            }
            FileAction::Refresh => {
                self.media.clear_image_cache();
                self.request_places_refresh();
                let active_global_search = self.search_scope.get() != SearchScope::CurrentDir
                    && !self.filter_query.borrow().trim().is_empty();
                if active_global_search {
                    self.trigger_search_or_filter();
                } else {
                    self.reload_all_open_panes();
                    self.set_status_message("Carpeta actualizada", false);
                }
            }
        }
    }

    fn undo_last_action(&self) {
        let Some(action) = self.undo_stack.borrow_mut().pop() else {
            self.set_status_message("Nada que deshacer", false);
            return;
        };
        self.set_status_message(&action.description(), false);
        if let Err(err) = self.worker.send(FsRequest::Undo { action }) {
            self.set_status_message(&err, true);
        }
    }

    fn open_command_palette(&self) {
        if self.command_palette.is_open() {
            self.command_palette.close();
            self.active_file_view().focus_view();
            return;
        }

        let mut entries = vec![
            PaletteEntry {
                id: "cmd:split".to_string(),
                title: "Alternar vista dividida (Dual-Pane)".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "F3".to_string(),
            },
            PaletteEntry {
                id: "cmd:new_tab".to_string(),
                title: "Nueva pestaña en esta carpeta".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "Ctrl+T".to_string(),
            },
            PaletteEntry {
                id: "cmd:terminal".to_string(),
                title: "Alternar terminal embebida".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "F4".to_string(),
            },
            PaletteEntry {
                id: "cmd:undo".to_string(),
                title: "Deshacer última operación".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "Ctrl+Z".to_string(),
            },
            PaletteEntry {
                id: "cmd:new_folder".to_string(),
                title: "Crear nueva carpeta".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "Ctrl+Shift+N".to_string(),
            },
            PaletteEntry {
                id: "cmd:rename".to_string(),
                title: "Renombrar / Renombrado masivo".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "F2".to_string(),
            },
            PaletteEntry {
                id: "cmd:global_search".to_string(),
                title: "Búsqueda global en todo ~".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "Ctrl+Shift+F".to_string(),
            },
            PaletteEntry {
                id: "cmd:hidden".to_string(),
                title: "Mostrar u ocultar archivos ocultos".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "Ctrl+H".to_string(),
            },
            PaletteEntry {
                id: "cmd:inspector".to_string(),
                title: "Alternar panel Inspector / Vista previa".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "Ctrl+I".to_string(),
            },
            PaletteEntry {
                id: "cmd:refresh".to_string(),
                title: "Recargar carpeta y discos".to_string(),
                subtitle: "Acción".to_string(),
                shortcut: "Ctrl+R".to_string(),
            },
        ];

        if resolve_archive_path(&self.active_dir()).is_some()
            || self
                .active_file_view()
                .selected_entries()
                .first()
                .is_some_and(|e| is_supported_archive(&e.path))
        {
            entries.insert(
                0,
                PaletteEntry {
                    id: "cmd:extract".to_string(),
                    title: "Extraer archivo comprimido aquí".to_string(),
                    subtitle: "Comprimido".to_string(),
                    shortcut: String::new(),
                },
            );
        }

        for place in self.known_places.borrow().iter() {
            if place.is_mounted {
                entries.push(PaletteEntry {
                    id: format!("go:{}", place.path.display()),
                    title: format!("Ir a {}", place.label),
                    subtitle: place.path.display().to_string(),
                    shortcut: String::new(),
                });
            }
        }

        self.command_palette.open(entries);
    }

    fn execute_palette_command(self: &Rc<Self>, id: &str) {
        if let Some(raw_path) = id.strip_prefix("go:") {
            self.navigate_to(PathBuf::from(raw_path), true);
            self.active_file_view().focus_view();
            return;
        }
        match id {
            "cmd:split" => self.split_btn.set_active(!self.split_btn.is_active()),
            "cmd:new_tab" => {
                let pane = self.active_pane_id();
                let dir = self.active_dir();
                self.open_new_tab(pane, dir);
            }
            "cmd:terminal" => self.dispatch_action(FileAction::OpenTerminal),
            "cmd:undo" => self.undo_last_action(),
            "cmd:new_folder" => self.dispatch_action(FileAction::NewFolder),
            "cmd:rename" => self.dispatch_action(FileAction::Rename),
            "cmd:global_search" => self.open_global_search(),
            "cmd:hidden" => self.dispatch_action(FileAction::ToggleHidden),
            "cmd:inspector" => self.inspector_btn.set_active(!self.inspector_btn.is_active()),
            "cmd:refresh" => self.dispatch_action(FileAction::Refresh),
            "cmd:extract" => self.dispatch_action(FileAction::ExtractArchive),
            _ => {}
        }
    }

    fn request_places_refresh(&self) {
        if let Err(err) = self.worker.send(FsRequest::ListPlaces) {
            self.set_status_message(&err, true);
        }
    }

    fn mount_device(&self, device: PathBuf) {
        self.set_status_message(&format!("Montando {}...", device.display()), false);
        if let Err(err) = self.worker.send(FsRequest::MountDevice { device }) {
            self.set_status_message(&err, true);
        }
    }

    fn unmount_device(&self, device: PathBuf) {
        self.set_status_message(&format!("Desmontando {}...", device.display()), false);
        if let Err(err) = self.worker.send(FsRequest::UnmountDevice { device }) {
            self.set_status_message(&err, true);
        }
    }

    fn pin_sidebar_folder(&self, dir: &Path) {
        match pin_folder(dir) {
            Ok(true) => {
                self.request_places_refresh();
                self.set_status_message("Carpeta anclada en la barra lateral", false);
            }
            Ok(false) => {
                self.set_status_message("Esta carpeta ya está anclada", false);
            }
            Err(err) => self.set_status_message(&err, true),
        }
    }

    fn unpin_sidebar_folder(&self, dir: &Path) {
        match unpin_folder(dir) {
            Ok(true) => {
                self.request_places_refresh();
                self.set_status_message("Carpeta desanclada", false);
            }
            Ok(false) => {}
            Err(err) => self.set_status_message(&err, true),
        }
    }

    fn stage_clipboard(&self, mode: TransferMode) {
        let paths = self.active_file_view().selected_paths();
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        let uri_list = paths_to_uri_list(&paths);
        *self.clipboard.borrow_mut() = Some((mode, paths));
        self.toolbar.paste_btn.set_sensitive(true);

        if let Some(display) = gdk::Display::default() {
            let provider = gdk::ContentProvider::for_bytes(
                "text/uri-list",
                &glib::Bytes::from_owned(uri_list.into_bytes()),
            );
            let _ = display.clipboard().set_content(Some(&provider));
        }

        let verb = match mode {
            TransferMode::Copy => "copiado",
            TransferMode::Move => "cortado",
        };
        self.set_status_message(&format!("{count} elemento(s) {verb}(s)"), false);
    }

    fn can_paste(&self) -> bool {
        if self.clipboard.borrow().is_some() {
            return true;
        }
        gdk::Display::default()
            .is_some_and(|d| d.clipboard().formats().contain_mime_type("text/uri-list"))
    }

    fn paste_from_clipboard(self: &Rc<Self>) {
        let dest_dir = self.active_dir();
        let Some(display) = gdk::Display::default() else {
            self.paste_from_internal_clipboard(dest_dir);
            return;
        };

        let clipboard = display.clipboard();
        if !clipboard.formats().contain_mime_type("text/uri-list") {
            self.paste_from_internal_clipboard(dest_dir);
            return;
        }

        let ctrl = self.clone();
        clipboard.read_async(
            &["text/uri-list"],
            glib::Priority::DEFAULT,
            gio::Cancellable::NONE,
            move |res| {
                let Ok((stream, _)) = res else {
                    ctrl.paste_from_internal_clipboard(dest_dir);
                    return;
                };

                let ctrl_read = ctrl.clone();
                stream.read_bytes_async(
                    65536,
                    glib::Priority::DEFAULT,
                    gio::Cancellable::NONE,
                    move |bytes_res| {
                        let parsed = bytes_res
                            .ok()
                            .map(|b| parse_uri_list(&String::from_utf8_lossy(&b)))
                            .unwrap_or_default();

                        if parsed.is_empty() {
                            ctrl_read.paste_from_internal_clipboard(dest_dir);
                            return;
                        }

                        let mode = {
                            let mut internal = ctrl_read.clipboard.borrow_mut();
                            if matches!(internal.as_ref(), Some((TransferMode::Move, paths)) if paths == &parsed)
                            {
                                *internal = None;
                                TransferMode::Move
                            } else {
                                TransferMode::Copy
                            }
                        };

                        if let Err(err) = ctrl_read.worker.send(FsRequest::Transfer {
                            sources: parsed,
                            dest_dir,
                            mode,
                        }) {
                            ctrl_read.set_status_message(&err, true);
                        }
                    },
                );
            },
        );
    }

    fn paste_from_internal_clipboard(&self, dest_dir: PathBuf) {
        let staged = {
            let mut internal = self.clipboard.borrow_mut();
            match internal.as_ref() {
                Some((TransferMode::Move, _)) => internal.take(),
                Some((TransferMode::Copy, paths)) => Some((TransferMode::Copy, paths.clone())),
                None => None,
            }
        };

        let Some((mode, sources)) = staged else {
            return;
        };
        if let Err(err) = self.worker.send(FsRequest::Transfer {
            sources,
            dest_dir,
            mode,
        }) {
            self.set_status_message(&err, true);
        }
    }

    fn poll_workers(self: &Rc<Self>) {
        while let Some(resp) = self.worker.try_recv() {
            match resp {
                FsResponse::DirListed {
                    request_id,
                    entries,
                } => {
                    let target_pane = if request_id == self.primary_pane.active_request_id.get() {
                        Some(PaneId::Primary)
                    } else if request_id == self.secondary_pane.active_request_id.get() {
                        Some(PaneId::Secondary)
                    } else {
                        None
                    };
                    let Some(pane) = target_pane else {
                        continue;
                    };
                    let pv = self.pane_view(pane);
                    match entries {
                        Ok(list) => {
                            *pv.all_entries.borrow_mut() = list;
                            self.apply_filter_and_render_pane(pane);
                        }
                        Err(err) => {
                            pv.all_entries.borrow_mut().clear();
                            pv.visible_entries.borrow_mut().clear();
                            pv.file_view.show_error(&err);
                            if pane == self.active_pane_id() {
                                self.set_status_message(&err, true);
                            }
                        }
                    }
                }
                FsResponse::SearchFinished {
                    request_id,
                    root,
                    query,
                    entries,
                    truncated,
                } => {
                    if request_id != self.search_request_id.get()
                        || self.search_scope.get() == SearchScope::CurrentDir
                    {
                        continue;
                    }
                    let count = entries.len();
                    let empty_msg = format!("Sin resultados para '{query}'");
                    let pv = self.active_pane_view();
                    pv.file_view.set_entries(&entries, &empty_msg);
                    *pv.visible_entries.borrow_mut() = entries;
                    self.update_status_count(&[]);
                    self.update_toolbar_sensitivity(&[]);

                    let root_label = if dirs::home_dir().as_deref() == Some(root.as_path()) {
                        "~".to_string()
                    } else {
                        root.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| root.to_string_lossy().into_owned())
                    };
                    let suffix = if truncated { "+" } else { "" };
                    self.set_status_message(
                        &format!("{count}{suffix} resultado(s) para '{query}' en {root_label}"),
                        false,
                    );
                }
                FsResponse::PlacesListed { places } => {
                    let pinned: HashSet<PathBuf> = places
                        .iter()
                        .filter(|place| place.kind == PlaceKind::Pinned)
                        .map(|place| place.path.clone())
                        .collect();
                    *self.known_places.borrow_mut() = places.clone();
                    *self.pinned_paths.borrow_mut() = pinned.clone();
                    self.primary_pane.file_view.set_pinned_paths(pinned.clone());
                    self.secondary_pane.file_view.set_pinned_paths(pinned);
                    self.sidebar.apply_places(places);
                }
                FsResponse::DeviceMounted { result } => match result {
                    Ok(mountpoint) => {
                        self.request_places_refresh();
                        self.set_status_message(
                            &format!("USB montado en {}", mountpoint.display()),
                            false,
                        );
                        self.navigate_to(mountpoint, true);
                    }
                    Err(err) => self.set_status_message(&err, true),
                },
                FsResponse::DeviceUnmounted { result } => match result {
                    Ok(msg) => {
                        self.handle_mounts_changed();
                        self.set_status_message(&msg, false);
                    }
                    Err(err) => self.set_status_message(&err, true),
                },
                FsResponse::OpFinished {
                    refresh_dir,
                    result,
                    undo,
                } => {
                    if let Some(action) = undo {
                        self.undo_stack.borrow_mut().push(action);
                    }
                    match result {
                        Ok(msg) => self.set_status_message(&msg, false),
                        Err(err) => self.set_status_message(&err, true),
                    }
                    if refresh_dir.is_some() {
                        self.reload_all_open_panes();
                    }
                }
            }
        }

        while let Some(resp) = self.preview_worker.try_recv() {
            let PreviewResponse::Inspected { request_id, info } = resp;
            if request_id != self.preview_request_id.get() {
                continue;
            }
            if let Ok(info) = info {
                self.preview_panel.apply_info(&info);
            }
        }

        for ready in self.media.poll_ready() {
            self.preview_panel
                .on_image_ready(&ready.path, ready.size, &ready.texture);
            self.image_viewer
                .on_image_ready(&ready.path, ready.size, &ready.texture);
        }
    }
}

fn is_text_input_focused(window: &ApplicationWindow) -> bool {
    let Some(focus) = gtk4::prelude::GtkWindowExt::focus(window) else {
        return false;
    };
    focus.is::<gtk4::Text>()
        || focus.is::<Entry>()
        || focus.is::<SearchEntry>()
        || focus.ancestor(Entry::static_type()).is_some()
        || focus.ancestor(SearchEntry::static_type()).is_some()
}

fn expand_user_path(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

fn format_count_label(count: u32, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

fn format_compact_pane_path(path: &Path) -> String {
    if let Some(home) = dirs::home_dir() {
        if path == home {
            return "~".to_string();
        }
        if let Ok(rel) = path.strip_prefix(&home) {
            return format!("~/{}", rel.display());
        }
    }
    path.display().to_string()
}
