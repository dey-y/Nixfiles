use crate::core::fs_ops::resolve_user_shell;
use crate::core::theme::ThemePalette;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, Label, Orientation, ScrolledWindow, gdk, gio, glib, pango,
};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use vte4::prelude::*;

pub struct TerminalPanel {
    root: GtkBox,
    term_body: GtkBox,
    terminal: RefCell<Option<vte4::Terminal>>,
    palette: RefCell<ThemePalette>,
    on_closed: Rc<dyn Fn()>,
    spawned: Cell<bool>,
    current_dir: RefCell<PathBuf>,
    last_cd_dir: RefCell<Option<PathBuf>>,
}

impl TerminalPanel {
    pub fn new(
        initial_dir: PathBuf,
        palette: &ThemePalette,
        on_open_external: impl Fn(PathBuf) + 'static,
        on_closed: impl Fn() + 'static,
    ) -> Rc<Self> {
        let on_closed: Rc<dyn Fn()> = Rc::new(on_closed);

        let title = Label::new(Some("Terminal"));
        title.set_halign(Align::Start);
        title.set_hexpand(true);
        title.add_css_class("nixfile-terminal-title");

        let sync_btn = Button::with_label("cd aquí");
        sync_btn.set_tooltip_text(Some("Mover terminal a la carpeta actual"));
        sync_btn.add_css_class("nixfile-term-btn");

        let external_btn = Button::from_icon_name("window-new-symbolic");
        external_btn.set_tooltip_text(Some("Abrir en ventana externa (Kitty)"));
        external_btn.add_css_class("nixfile-icon-btn");

        let close_btn = Button::from_icon_name("window-close-symbolic");
        close_btn.set_tooltip_text(Some("Cerrar terminal (F4)"));
        close_btn.add_css_class("nixfile-icon-btn");

        let header = GtkBox::new(Orientation::Horizontal, 4);
        header.add_css_class("nixfile-terminal-header");
        header.append(&title);
        header.append(&sync_btn);
        header.append(&external_btn);
        header.append(&close_btn);

        let term_body = GtkBox::new(Orientation::Vertical, 0);
        term_body.set_hexpand(true);
        term_body.set_vexpand(true);
        term_body.add_css_class("nixfile-terminal-body");

        // Non-propagating ScrolledWindow prevents VTE's 80-column natural width from expanding the pane.
        let term_frame = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_width(false)
            .propagate_natural_height(false)
            .hexpand(true)
            .vexpand(true)
            .child(&term_body)
            .build();

        let root = GtkBox::new(Orientation::Vertical, 0);
        root.set_width_request(340);
        root.set_hexpand(false);
        root.set_vexpand(true);
        root.set_visible(false);
        root.add_css_class("nixfile-terminal-panel");
        root.set_overflow(gtk4::Overflow::Hidden);
        root.append(&header);
        root.append(&term_frame);

        let panel = Rc::new(Self {
            root,
            term_body,
            terminal: RefCell::new(None),
            palette: RefCell::new(palette.clone()),
            on_closed: on_closed.clone(),
            spawned: Cell::new(false),
            current_dir: RefCell::new(initial_dir),
            last_cd_dir: RefCell::new(None),
        });

        let p_sync = panel.clone();
        sync_btn.connect_clicked(move |_| {
            let dir = p_sync.current_dir.borrow().clone();
            p_sync.cd_to(&dir);
            if let Some(term) = p_sync.terminal.borrow().as_ref() {
                term.grab_focus();
            }
        });

        let p_ext = panel.clone();
        external_btn.connect_clicked(move |_| {
            let dir = p_ext.current_dir.borrow().clone();
            on_open_external(dir);
        });

        let p_close = panel.clone();
        let cb_close = on_closed;
        close_btn.connect_clicked(move |_| {
            p_close.set_open(false);
            cb_close();
        });

        panel
    }

    fn ensure_terminal(self: &Rc<Self>) -> vte4::Terminal {
        if let Some(existing) = self.terminal.borrow().as_ref() {
            return existing.clone();
        }

        let terminal = vte4::Terminal::new();
        terminal.set_hexpand(true);
        terminal.set_vexpand(true);
        terminal.set_size(46, 20);
        terminal.set_scrollback_lines(4000);
        terminal.set_audible_bell(false);
        terminal.set_cursor_shape(vte4::CursorShape::Ibeam);
        terminal.set_cursor_blink_mode(vte4::CursorBlinkMode::On);
        let font = pango::FontDescription::from_string("JetBrainsMono Nerd Font 9");
        terminal.set_font(Some(&font));

        let palette = self.palette.borrow().clone();
        apply_palette_to_terminal(&terminal, &palette);

        let p_exit = self.clone();
        let on_closed = self.on_closed.clone();
        terminal.connect_child_exited(move |_, _| {
            p_exit.spawned.set(false);
            *p_exit.last_cd_dir.borrow_mut() = None;
            p_exit.root.set_visible(false);
            on_closed();
        });

        self.term_body.append(&terminal);
        *self.terminal.borrow_mut() = Some(terminal.clone());
        terminal
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    pub fn is_open(&self) -> bool {
        self.root.is_visible()
    }

    pub fn set_current_dir(&self, dir: &Path) {
        *self.current_dir.borrow_mut() = dir.to_path_buf();
    }

    pub fn set_open(self: &Rc<Self>, open: bool) {
        self.root.set_visible(open);
        if open {
            let terminal = self.ensure_terminal();
            if !self.spawned.get() {
                self.spawn_shell(&terminal);
            }
            terminal.grab_focus();
        }
    }

    pub fn open_in(self: &Rc<Self>, dir: &Path) {
        self.set_current_dir(dir);
        let was_spawned = self.spawned.get();
        self.set_open(true);
        if was_spawned && self.last_cd_dir.borrow().as_deref() != Some(dir) {
            self.cd_to(dir);
        }
    }

    pub fn focus_terminal(&self) -> bool {
        self.terminal
            .borrow()
            .as_ref()
            .is_some_and(|t| t.has_focus())
    }

    pub fn apply_palette(&self, palette: &ThemePalette) {
        *self.palette.borrow_mut() = palette.clone();
        if let Some(terminal) = self.terminal.borrow().as_ref() {
            apply_palette_to_terminal(terminal, palette);
        }
    }

    fn spawn_shell(&self, terminal: &vte4::Terminal) {
        let shell = resolve_user_shell();
        let cwd = self.current_dir.borrow().clone();
        let cwd_str = cwd.to_string_lossy().into_owned();
        let env_owned = build_clean_shell_env(&shell);
        let env_refs: Vec<&str> = env_owned.iter().map(String::as_str).collect();

        self.spawned.set(true);
        *self.last_cd_dir.borrow_mut() = Some(cwd);
        terminal.spawn_async(
            vte4::PtyFlags::DEFAULT,
            Some(&cwd_str),
            &[shell.as_str()],
            &env_refs,
            glib::SpawnFlags::DEFAULT,
            || {},
            -1,
            gio::Cancellable::NONE,
            |_| {},
        );
    }

    fn cd_to(&self, dir: &Path) {
        *self.last_cd_dir.borrow_mut() = Some(dir.to_path_buf());
        let raw = dir.to_string_lossy();
        let escaped = raw.replace('\'', "'\\''");
        let cmd = format!("cd '{escaped}'\n");
        if let Some(terminal) = self.terminal.borrow().as_ref() {
            terminal.feed_child(cmd.as_bytes());
        }
    }
}

fn apply_palette_to_terminal(terminal: &vte4::Terminal, palette: &ThemePalette) {
    let fg = gdk::RGBA::parse(&palette.text).ok();
    // Transparent VTE canvas so only .nixfile-terminal-panel paints the glass tint.
    let bg = gdk::RGBA::new(0.0, 0.0, 0.0, 0.0);
    let ansi = build_ansi_palette(palette);
    let ansi_refs: Vec<&gdk::RGBA> = ansi.iter().collect();
    terminal.set_colors(fg.as_ref(), Some(&bg), &ansi_refs);
    if let Ok(cursor) = gdk::RGBA::parse(&palette.primary) {
        terminal.set_color_cursor(Some(&cursor));
    }
}

fn build_clean_shell_env(shell: &str) -> Vec<String> {
    let mut env = Vec::new();
    for (key, value) in std::env::vars() {
        if matches!(
            key.as_str(),
            "PS1"
                | "PS2"
                | "PROMPT_COMMAND"
                | "IN_NIX_SHELL"
                | "NIX_BUILD_TOP"
                | "STARSHIP_SHELL"
                | "STARSHIP_SESSION_KEY"
                | "TERM"
                | "COLORTERM"
                | "SHELL"
        ) {
            continue;
        }
        env.push(format!("{key}={value}"));
    }
    env.push(format!("SHELL={shell}"));
    env.push("TERM=xterm-256color".to_string());
    env.push("COLORTERM=truecolor".to_string());
    env
}

fn build_ansi_palette(palette: &ThemePalette) -> Vec<gdk::RGBA> {
    let is_dark = palette.mode.trim().eq_ignore_ascii_case("dark");
    let primary = palette.primary.as_str();
    let muted = palette.muted.as_str();
    let text = palette.text.as_str();
    let surface = palette.surface_alt.as_str();

    let hexes: [&str; 16] = if is_dark {
        [
            surface,
            "#f38ba8",
            "#a6e3a1",
            "#f9e2af",
            primary,
            "#cba6f7",
            "#94e2d5",
            text,
            muted,
            "#f38ba8",
            "#a6e3a1",
            "#f9e2af",
            primary,
            "#cba6f7",
            "#94e2d5",
            "#ffffff",
        ]
    } else {
        [
            "#4c4f69",
            "#d20f39",
            "#40a02b",
            "#df8e1d",
            primary,
            "#8839ef",
            "#179299",
            "#6c6f85",
            muted,
            "#d20f39",
            "#40a02b",
            "#df8e1d",
            primary,
            "#8839ef",
            "#179299",
            text,
        ]
    };

    hexes
        .iter()
        .map(|hex| gdk::RGBA::parse(*hex).unwrap_or(gdk::RGBA::BLACK))
        .collect()
}
