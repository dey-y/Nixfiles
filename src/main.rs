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

    // Manager mode uses a unique D-Bus application ID so if `nixfile --daemon`
    // is running in the background, `Win + E` opens a new window in < 25 ms.
    let app = Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    let hold_guard: Rc<RefCell<Option<gio::ApplicationHoldGuard>>> = Rc::new(RefCell::new(None));
    let hold_slot = hold_guard.clone();
    app.connect_command_line(move |app, cmd| {
        let args = cmd.arguments();
        let incoming = LaunchConfig::try_from_args(args).unwrap_or_else(|_| config.clone());
        if incoming.daemon {
            let mut guard = hold_slot.borrow_mut();
            if guard.is_none() {
                *guard = Some(app.hold());
            }
            return 0;
        }
        ui::window::build_window(app, &incoming);
        0
    });

    let exit_code = app.run();
    std::process::exit(exit_code.into());
}
