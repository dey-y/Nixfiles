use crate::core::cli::LaunchConfig;
use crate::core::places::default_places;
use crate::core::theme::load_combined_css;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider, HeaderBar, Label,
    Orientation, Paned, STYLE_PROVIDER_PRIORITY_APPLICATION,
};

const DEFAULT_CSS: &str = include_str!("default.css");

fn install_css() {
    let provider = CssProvider::new();
    let css = load_combined_css(DEFAULT_CSS);
    provider.load_from_string(&css);

    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

pub fn build_window(app: &Application, config: &LaunchConfig) {
    install_css();

    let header = HeaderBar::new();
    header.add_css_class("nixfile-header");

    let title_box = GtkBox::new(Orientation::Horizontal, 8);
    let title = Label::new(Some("Nixfile"));
    let badge = Label::new(Some(config.mode.badge_label()));
    badge.add_css_class("nixfile-badge");
    title_box.append(&title);
    title_box.append(&badge);
    header.set_title_widget(Some(&title_box));

    let sidebar = GtkBox::new(Orientation::Vertical, 4);
    sidebar.add_css_class("nixfile-sidebar");
    sidebar.set_width_request(190);

    for place in default_places() {
        let btn = Button::with_label(&place.label);
        btn.add_css_class("nixfile-place-btn");
        btn.set_halign(Align::Fill);
        sidebar.append(&btn);
    }

    let content = GtkBox::new(Orientation::Vertical, 8);
    content.add_css_class("nixfile-content");
    content.set_hexpand(true);
    content.set_vexpand(true);

    let path_label = Label::new(Some(&config.start_dir.to_string_lossy()));
    path_label.add_css_class("nixfile-path");
    path_label.set_halign(Align::Start);

    let hint = Label::new(Some(
        "Esqueleto GTK4 + Caelestia listo. Siguiente paso: Fase 1 (listado asíncrono, vista virtualizada y portal).",
    ));
    hint.set_halign(Align::Start);
    hint.set_wrap(true);

    content.append(&path_label);
    content.append(&hint);

    let paned = Paned::new(Orientation::Horizontal);
    paned.set_start_child(Some(&sidebar));
    paned.set_end_child(Some(&content));
    paned.set_position(200);
    paned.set_resize_start_child(false);
    paned.set_shrink_start_child(false);
    paned.set_vexpand(true);

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.append(&paned);

    if config.mode.is_picker() {
        let picker_bar = GtkBox::new(Orientation::Horizontal, 8);
        picker_bar.add_css_class("nixfile-picker-bar");
        picker_bar.set_halign(Align::End);

        let cancel_btn = Button::with_label("Cancelar");
        let confirm_btn = Button::with_label(config.mode.badge_label());
        confirm_btn.add_css_class("suggested-action");

        picker_bar.append(&cancel_btn);
        picker_bar.append(&confirm_btn);
        root.append(&picker_bar);
    }

    let window = ApplicationWindow::builder()
        .application(app)
        .title("Nixfile")
        .default_width(980)
        .default_height(640)
        .child(&root)
        .build();
    window.add_css_class("nixfile-window");
    window.set_titlebar(Some(&header));
    window.present();
}
