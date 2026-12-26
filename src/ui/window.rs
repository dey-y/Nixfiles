use crate::core::cli::{AppMode, LaunchConfig};
use crate::core::fs_ops::{
    FileEntry, FsRequest, FsResponse, FsWorker, SortField, SortOrder, TransferMode, filter_entries,
    parse_uri_list, paths_to_uri_list, sort_entries, write_picker_output,
};
use crate::core::icons::icon_theme_for_mode;
use crate::core::places::{PlaceKind, pin_folder, unpin_folder};
use crate::core::preview::{PreviewRequest, PreviewResponse, PreviewWorker, is_image_path};
use crate::core::theme::{ThemeWatcher, load_combined_css, load_palette};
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
    EventControllerKey, EventControllerScroll, EventControllerScrollFlags, HeaderBar, Label,
    Orientation, Overlay, Paned, PropagationPhase, Revealer, RevealerTransitionType,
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

struct WindowController {
    window: ApplicationWindow,
    config: LaunchConfig,
    worker: FsWorker,
    preview_worker: PreviewWorker,
    media: Rc<MediaManager>,
    sidebar: Rc<SidebarView>,
    file_view: Rc<FileView>,
    preview_panel: Rc<PreviewPanel>,
    terminal_panel: Rc<TerminalPanel>,
    right_preview_slot: GtkBox,
    bottom_preview_slot: GtkBox,
    image_viewer: Rc<ImageViewer>,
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
    current_dir: RefCell<PathBuf>,
    history: RefCell<Vec<PathBuf>>,
    history_index: Cell<usize>,
    show_hidden: Cell<bool>,
    sort_field: Cell<SortField>,
    sort_order: Cell<SortOrder>,
    active_request_id: Cell<u64>,
    search_request_id: Cell<u64>,
    search_generation: Cell<u64>,
    search_scope: Cell<SearchScope>,
    preview_request_id: Cell<u64>,
    inspector_pinned_off: Cell<bool>,
    all_entries: RefCell<Vec<FileEntry>>,
    visible_entries: RefCell<Vec<FileEntry>>,
    filter_query: RefCell<String>,
    clipboard: RefCell<Option<(TransferMode, Vec<PathBuf>)>>,
    pinned_paths: RefCell<HashSet<PathBuf>>,
    prompt_mode: RefCell<Option<InlinePromptMode>>,
}

fn install_css() -> CssProvider {
    let provider = CssProvider::new();
    let css = load_combined_css(DEFAULT_CSS);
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

fn apply_icon_theme(mode: &str) {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let search_paths = gtk4::IconTheme::for_display(&display).search_path();
    let has_theme = |name: &str| search_paths.iter().any(|dir| dir.join(name).is_dir());

    let preferred = icon_theme_for_mode(mode);
    let fallback = if mode.eq_ignore_ascii_case("dark") {
        "Papirus-Dark"
    } else {
        "Papirus-Light"
    };

    let chosen = if has_theme(preferred) {
        preferred
    } else if has_theme("WhiteSur") {
        "WhiteSur"
    } else if has_theme(fallback) {
        fallback
    } else {
        preferred
    };

    if let Some(settings) = gtk4::Settings::default() {
        settings.set_gtk_icon_theme_name(Some(chosen));
    }
}

pub fn build_window(app: &Application, config: &LaunchConfig) {
    let css_provider = install_css();
    let initial_palette = load_palette();
    apply_icon_theme(&initial_palette.mode);

    let window_id = NEXT_WINDOW_ID.fetch_add(1, AtomicOrdering::Relaxed);
    let wake_scheduled = Arc::new(AtomicBool::new(false));
    let wake_flag = wake_scheduled.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if !wake_flag.swap(true, AtomicOrdering::AcqRel) {
            let wake_reset = wake_flag.clone();
            glib::MainContext::default().invoke(move || {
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

    let theme_watcher = ThemeWatcher::spawn_with_notifier(DEFAULT_CSS, wake.clone());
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

    let inspector_btn = ToggleButton::new();
    inspector_btn.set_icon_name("sidebar-show-right-symbolic");
    inspector_btn.set_tooltip_text(Some("Panel de vista previa (Ctrl+I)"));
    inspector_btn.add_css_class("nixfile-icon-btn");

    let filter_btn = ToggleButton::new();
    filter_btn.set_icon_name("system-search-symbolic");
    filter_btn.set_tooltip_text(Some("Filtrar carpeta (Ctrl+F o /)"));
    filter_btn.add_css_class("nixfile-icon-btn");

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
    window.set_titlebar(Some(&header));

    let controller_slot: Rc<RefCell<Option<Rc<WindowController>>>> = Rc::new(RefCell::new(None));

    let slot_sb_sel = controller_slot.clone();
    let slot_sb_drop = controller_slot.clone();
    let slot_sb_pin = controller_slot.clone();
    let slot_sb_unpin = controller_slot.clone();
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
    );

    let slot_act = controller_slot.clone();
    let slot_sel = controller_slot.clone();
    let slot_sort = controller_slot.clone();
    let slot_action = controller_slot.clone();
    let slot_drop = controller_slot.clone();
    let slot_paste = controller_slot.clone();
    let file_view = FileView::new(
        media.clone(),
        config.start_dir.clone(),
        move |entry| {
            if let Some(ctrl) = slot_act.borrow().as_ref() {
                ctrl.activate_entry(entry);
            }
        },
        move |entries| {
            if let Some(ctrl) = slot_sel.borrow().as_ref() {
                ctrl.on_selection_changed(entries);
            }
        },
        move |field| {
            if let Some(ctrl) = slot_sort.borrow().as_ref() {
                ctrl.toggle_sort(field);
            }
        },
        move |action| {
            if let Some(ctrl) = slot_action.borrow().as_ref() {
                ctrl.dispatch_action(action);
            }
        },
        move |sources, dest, mode| {
            if let Some(ctrl) = slot_drop.borrow().as_ref() {
                ctrl.handle_drop(sources, dest, mode);
            }
        },
        move || {
            slot_paste
                .borrow()
                .as_ref()
                .is_some_and(|ctrl| ctrl.can_paste())
        },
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
    bottom_preview_slot.set_hexpand(true);

    let right_preview_slot = GtkBox::new(Orientation::Vertical, 0);
    right_preview_slot.set_vexpand(true);
    right_preview_slot.append(preview_panel.widget());

    let center_column = GtkBox::new(Orientation::Vertical, 0);
    center_column.set_hexpand(true);
    center_column.set_vexpand(true);
    center_column.append(file_view.widget());
    center_column.append(&bottom_preview_slot);

    let main_area = GtkBox::new(Orientation::Horizontal, 0);
    main_area.set_hexpand(true);
    main_area.set_vexpand(true);
    main_area.append(&center_column);
    main_area.append(&right_preview_slot);
    main_area.append(terminal_panel.widget());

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
    window.set_child(Some(&overlay));

    let controller = Rc::new(WindowController {
        window: window.clone(),
        config: config.clone(),
        worker,
        preview_worker,
        media,
        sidebar,
        file_view,
        preview_panel,
        terminal_panel,
        right_preview_slot,
        bottom_preview_slot,
        image_viewer,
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
        current_dir: RefCell::new(config.start_dir.clone()),
        history: RefCell::new(Vec::new()),
        history_index: Cell::new(0),
        show_hidden: Cell::new(false),
        sort_field: Cell::new(SortField::Name),
        sort_order: Cell::new(SortOrder::Asc),
        active_request_id: Cell::new(0),
        search_request_id: Cell::new(0),
        search_generation: Cell::new(0),
        search_scope: Cell::new(SearchScope::CurrentDir),
        preview_request_id: Cell::new(0),
        inspector_pinned_off: Cell::new(false),
        all_entries: RefCell::new(Vec::new()),
        visible_entries: RefCell::new(Vec::new()),
        filter_query: RefCell::new(String::new()),
        clipboard: RefCell::new(None),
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
    window.connect_close_request(move |_| {
        closed_flag.set(true);
        WAKE_HANDLERS.with(|handlers| {
            handlers.borrow_mut().remove(&window_id);
        });
        ctrl_close.preview_panel.stop_media();
        ctrl_close.file_view.unparent_popover();
        glib::Propagation::Proceed
    });

    let ctrl_wake = controller.clone();
    let closed_wake = closed;
    let wake_handler: WakeHandler = Rc::new(move || {
        if closed_wake.get() {
            return;
        }
        ctrl_wake.poll_workers();
        if let Some(new_css) = theme_watcher.try_recv_latest() {
            css_provider.load_from_string(&new_css);
            let palette = load_palette();
            apply_icon_theme(&palette.mode);
            ctrl_wake.media.update_palette(palette.clone());
            ctrl_wake.sidebar.refresh_icons();
            ctrl_wake.file_view.refresh_icons();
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
    controller.file_view.focus_view();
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
            c.file_view.set_view_mode(ViewMode::Grid);
            c.toolbar.density_box.set_visible(true);
        }
    });

    let c = ctrl.clone();
    ctrl.list_btn.connect_toggled(move |btn| {
        if btn.is_active() {
            c.file_view.set_view_mode(ViewMode::List);
            c.toolbar.density_box.set_visible(false);
        }
    });

    let wire_density = |btn: &ToggleButton, density: GridDensity| {
        let c = ctrl.clone();
        btn.connect_toggled(move |b| {
            if b.is_active() {
                c.file_view.set_grid_density(density);
            }
        });
    };
    wire_density(&ctrl.toolbar.density_s_btn, GridDensity::Compact);
    wire_density(&ctrl.toolbar.density_m_btn, GridDensity::Medium);
    wire_density(&ctrl.toolbar.density_l_btn, GridDensity::Large);

    let scroll_ctrl = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
    scroll_ctrl.set_propagation_phase(PropagationPhase::Capture);
    let c_scroll = ctrl.clone();
    scroll_ctrl.connect_scroll(move |controller, _, dy| {
        let mods = controller.current_event_state();
        if !mods.contains(gdk::ModifierType::CONTROL_MASK) || !c_scroll.grid_btn.is_active() {
            return glib::Propagation::Proceed;
        }
        let delta = if dy < 0.0 { 1 } else { -1 };
        let next = c_scroll.file_view.grid_density().step(delta);
        c_scroll.set_grid_density_ui(next);
        glib::Propagation::Stop
    });
    ctrl.file_view.widget().add_controller(scroll_ctrl);

    let c = ctrl.clone();
    ctrl.inspector_btn.connect_toggled(move |btn| {
        let active = btn.is_active();
        c.inspector_pinned_off.set(!active);
        c.sync_preview_dock();
        c.preview_panel.set_open(active);
        if active
            && let Some(entry) = c.file_view.selected_entries().into_iter().next()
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

        if key == gdk::Key::space
            && !has_ctrl
            && !has_alt
            && let Some(entry) = c.file_view.selected_entries().into_iter().next()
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
        if has_ctrl && !has_shift && matches!(key, gdk::Key::a | gdk::Key::A) {
            c.file_view.select_all();
            return glib::Propagation::Stop;
        }
        if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
            && let Some(bar) = &c.picker_bar
        {
            let selected = c.file_view.selected_entries();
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
    fn navigate_to(self: &Rc<Self>, dir: PathBuf, push_history: bool) {
        let dir_changed = *self.current_dir.borrow() != dir;
        if push_history {
            let mut history = self.history.borrow_mut();
            if history.is_empty() {
                history.push(dir.clone());
                self.history_index.set(0);
            } else {
                let idx = self.history_index.get();
                if history.get(idx) != Some(&dir) {
                    history.truncate(idx + 1);
                    history.push(dir.clone());
                    self.history_index.set(history.len() - 1);
                }
            }
        }

        *self.current_dir.borrow_mut() = dir.clone();
        self.file_view.set_current_dir(&dir);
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

        self.sidebar.set_active_path(&dir);
        self.rebuild_breadcrumbs(&dir);
        self.update_nav_buttons(&dir);

        if let Some(bar) = &self.picker_bar {
            bar.set_current_dir(&dir);
            bar.set_selection(Vec::new());
        }

        let title_name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.to_string_lossy().into_owned());
        self.window.set_title(Some(&format!("{title_name} — Nixfile")));

        let next_id = self.active_request_id.get().wrapping_add(1);
        self.active_request_id.set(next_id);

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

    fn reload_current_dir(self: &Rc<Self>) {
        let dir = self.current_dir.borrow().clone();
        self.navigate_to(dir, false);
    }

    fn go_back(self: &Rc<Self>) {
        let idx = self.history_index.get();
        if idx == 0 {
            return;
        }
        let target = self.history.borrow().get(idx - 1).cloned();
        if let Some(dir) = target {
            self.history_index.set(idx - 1);
            self.navigate_to(dir, false);
        }
    }

    fn go_forward(self: &Rc<Self>) {
        let idx = self.history_index.get();
        let target = self.history.borrow().get(idx + 1).cloned();
        if let Some(dir) = target {
            self.history_index.set(idx + 1);
            self.navigate_to(dir, false);
        }
    }

    fn go_up(self: &Rc<Self>) {
        let parent = self
            .current_dir
            .borrow()
            .parent()
            .map(Path::to_path_buf);
        if let Some(dir) = parent {
            self.navigate_to(dir, true);
        }
    }

    fn update_nav_buttons(&self, dir: &Path) {
        let len = self.history.borrow().len();
        let idx = self.history_index.get();
        self.back_btn.set_sensitive(idx > 0);
        self.forward_btn.set_sensitive(idx + 1 < len);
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
        let current = self.current_dir.borrow().to_string_lossy().into_owned();
        self.path_entry.set_text(&current);
        self.path_stack.set_visible_child_name("entry");
        self.path_entry.grab_focus();
        self.path_entry.select_region(0, -1);
    }

    fn close_path_entry(&self) {
        self.path_stack.set_visible_child_name("crumbs");
        self.file_view.focus_view();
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
        self.file_view.focus_view();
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
                SearchScope::Home => {
                    dirs::home_dir().unwrap_or_else(|| ctrl.current_dir.borrow().clone())
                }
                SearchScope::Subfolders | SearchScope::CurrentDir => {
                    ctrl.current_dir.borrow().clone()
                }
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
        let is_external_result = entry.path.parent() != Some(self.current_dir.borrow().as_path());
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
        self.file_view.set_grid_density(density);
        match density {
            GridDensity::Compact => self.toolbar.density_s_btn.set_active(true),
            GridDensity::Medium => self.toolbar.density_m_btn.set_active(true),
            GridDensity::Large => self.toolbar.density_l_btn.set_active(true),
        }
    }

    fn open_image_viewer(&self, entry: &FileEntry) {
        self.preview_panel.stop_media();
        let images: Vec<FileEntry> = self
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
        self.file_view.focus_view();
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
                parent: self.current_dir.borrow().clone(),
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
        self.file_view.update_sort_headers(field, order);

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

        sort_entries(&mut self.all_entries.borrow_mut(), field, order);
        self.apply_filter_and_render();
    }

    fn apply_filter_and_render(&self) {
        let all = self.all_entries.borrow();
        let query = self.filter_query.borrow();
        let visible = filter_entries(&all, &query);
        let empty_msg = if query.trim().is_empty() {
            "Carpeta vacía"
        } else {
            "Sin coincidencias para el filtro"
        };
        self.file_view.set_entries(&visible, empty_msg);
        *self.visible_entries.borrow_mut() = visible;
        self.update_status_count(&[]);
        self.update_toolbar_sensitivity(&[]);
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
        self.toolbar.rename_btn.set_sensitive(selected.len() == 1);
        self.toolbar.paste_btn.set_sensitive(self.can_paste());
    }

    fn update_status_count(&self, selected: &[FileEntry]) {
        let total = self.file_view.entry_count();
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
                if is_image_path(&entry.path) {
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
                let selected = self.file_view.selected_entries();
                if let Some(entry) = selected.into_iter().next() {
                    self.activate_entry(entry);
                }
            }
            FileAction::Copy => self.stage_clipboard(TransferMode::Copy),
            FileAction::Cut => self.stage_clipboard(TransferMode::Move),
            FileAction::Paste => self.paste_from_clipboard(),
            FileAction::Rename => {
                let selected = self.file_view.selected_entries();
                if selected.len() == 1 {
                    self.open_inline_prompt(InlinePromptMode::Rename(selected[0].path.clone()));
                }
            }
            FileAction::NewFolder => {
                self.open_inline_prompt(InlinePromptMode::NewFolder);
            }
            FileAction::Trash => {
                let paths = self.file_view.selected_paths();
                if !paths.is_empty()
                    && let Err(err) = self.worker.send(FsRequest::Trash { paths })
                {
                    self.set_status_message(&err, true);
                }
            }
            FileAction::CopyPath => {
                let paths = self.file_view.selected_paths();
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
                if let Some(entry) = self.file_view.selected_entries().into_iter().next()
                    && let Some(parent) = entry.path.parent().map(Path::to_path_buf)
                {
                    self.close_filter_bar();
                    self.navigate_to(parent, true);
                    self.set_status_message("Abierta carpeta contenedora", false);
                }
            }
            FileAction::TogglePin => {
                if let Some(entry) = self.file_view.selected_entries().into_iter().next()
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
                self.reload_current_dir();
            }
            FileAction::OpenTerminal => {
                if self.terminal_panel.is_open() {
                    self.terminal_panel.set_open(false);
                } else {
                    let dir = self.current_dir.borrow().clone();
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
                    self.reload_current_dir();
                    self.set_status_message("Carpeta actualizada", false);
                }
            }
        }
    }

    fn request_places_refresh(&self) {
        if let Err(err) = self.worker.send(FsRequest::ListPlaces) {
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
        let paths = self.file_view.selected_paths();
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
        let dest_dir = self.current_dir.borrow().clone();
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
                    if request_id != self.active_request_id.get() {
                        continue;
                    }
                    match entries {
                        Ok(list) => {
                            *self.all_entries.borrow_mut() = list;
                            self.apply_filter_and_render();
                        }
                        Err(err) => {
                            self.all_entries.borrow_mut().clear();
                            self.visible_entries.borrow_mut().clear();
                            self.file_view.show_error(&err);
                            self.set_status_message(&err, true);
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
                    self.file_view.set_entries(&entries, &empty_msg);
                    *self.visible_entries.borrow_mut() = entries;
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
                    *self.pinned_paths.borrow_mut() = pinned.clone();
                    self.file_view.set_pinned_paths(pinned);
                    self.sidebar.apply_places(places);
                }
                FsResponse::OpFinished {
                    refresh_dir,
                    result,
                } => {
                    match result {
                        Ok(msg) => self.set_status_message(&msg, false),
                        Err(err) => self.set_status_message(&err, true),
                    }
                    if refresh_dir.is_some() {
                        self.reload_current_dir();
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
