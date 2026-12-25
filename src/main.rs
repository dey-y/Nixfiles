mod core;
mod ui;

use crate::core::cli::LaunchConfig;
use gtk4::prelude::*;
use gtk4::Application;

const APP_ID: &str = "dev.dey.Nixfile";

fn main() {
    let config = LaunchConfig::from_env();

    let app = Application::builder()
        .application_id(APP_ID)
        .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
        .build();

    app.connect_activate(move |app| {
        ui::window::build_window(app, &config);
    });

    // clap ya procesó los flags CLI; evitamos que GTK rechace flags propios como --pick-file.
    let exit_code = app.run_with_args::<&str>(&[]);
    std::process::exit(exit_code.into());
}
