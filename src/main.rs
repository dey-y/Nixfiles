mod core;
mod ui;

use crate::core::cli::LaunchConfig;
use gtk4::prelude::*;
use gtk4::{Application, gio};
use std::cell::RefCell;
use std::rc::Rc;

const APP_ID: &str = "dev.dey.Nixfile";

fn main() {
    let config = LaunchConfig::from_env();

    // Picker modes (portal file chooser) stay isolated in their own process so
    // the caller can wait for process exit and read `--out`.
    if config.mode.is_picker() {
        let app = Application::builder()
            .application_id(APP_ID)
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();

        app.connect_activate(move |app| {
            ui::window::build_window(app, &config);
        });

        let exit_code = app.run_with_args::<&str>(&[]);
        std::process::exit(exit_code.into());
    }

    // The launcher can activate the running manager directly over D-Bus.
    let app = Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    app.connect_activate(|app| {
        let home = LaunchConfig::from_args(["nixfile"]);
        ui::window::build_window(app, &home);
    });

    let hold_guard: Rc<RefCell<Option<gio::ApplicationHoldGuard>>> = Rc::new(RefCell::new(None));
    let hold_slot = hold_guard.clone();
    app.connect_command_line(move |app, cmd| {
        let args = cmd.arguments();
        let incoming = LaunchConfig::try_from_args(args).unwrap_or_else(|_| config.clone());
        if incoming.daemon {
            let mut guard = hold_slot.borrow_mut();
            if guard.is_none() {
                *guard = Some(app.hold());
                // Initialize GTK styles and the renderer without mapping a window.
                let warmup = gtk4::Window::new();
                let header = gtk4::HeaderBar::new();
                header.pack_start(&gtk4::Button::from_icon_name("go-previous-symbolic"));
                warmup.set_titlebar(Some(&header));
                warmup.set_child(Some(&gtk4::Label::new(Some("Nixfile"))));
                gtk4::prelude::WidgetExt::realize(&warmup);
                warmup.measure(gtk4::Orientation::Horizontal, -1);
                warmup.destroy();
            }
            return 0;
        }
        ui::window::build_window(app, &incoming);
        0
    });

    let exit_code = app.run();
    std::process::exit(exit_code.into());
}
