//! GTK4 user interface.
//!
use crate::api::{self, LoginOutcome, ProtonApi};
use crate::preferences::{Appearance, KillSwitch, Preferences};
use crate::server_browser::{RecentLocation, ServerBrowser};
use crate::session::Session;
use crate::tray::{self, TrayCommand};
use adw::prelude::AdwApplicationWindowExt;
use async_channel::unbounded;
use gtk::glib;
use gtk::prelude::*;
use gtk::{
    Application, Box as GtkBox, Button, CssProvider, Entry, Image, Label, MenuButton, Orientation,
    Popover, STYLE_PROVIDER_PRIORITY_APPLICATION, Spinner, Stack, gdk,
};
use gtk4 as gtk;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct UiState {
    api: ProtonApi,
    session: Option<Session>,
    catalog_request: u64,
    connection_request: u64,
    stop: Option<tokio::sync::oneshot::Sender<bool>>,
    prefs: Preferences,
    tray: tokio::sync::watch::Sender<tray::TrayState>,
    tier: i64,
    startup: bool,
    stopping: bool,
    current: Option<String>,
    next: Option<String>,
    retry: u32,
    settings: glib::WeakRef<gtk::Window>,
    quitting: bool,
    key_options: Option<serde_json::Value>,
    flags: std::collections::HashSet<String>,
    allowed_pick: bool,
    last_country: Option<String>,
    recent_locations: Vec<RecentLocation>,
    cooldown: ChangeCooldown,
    count_change: bool,
    established: bool,
    ended: Option<tokio::sync::oneshot::Receiver<()>>,
    survey: Option<String>,
    /// Shown once, when the main window first appears.
    notice: Option<String>,
}

fn on_main(stack: &Stack) -> bool {
    stack.visible_child_name().as_deref() == Some("main")
}

/// Free accounts cannot choose a destination while Proton's `FreeRescope`
/// restriction applies.
fn may_pick(tier: i64, flags: &std::collections::HashSet<String>) -> bool {
    tier > 0 || !flags.contains("FreeRescope")
}

/// The app mark, rasterized above its display size to stay sharp on HiDPI.
fn logo(size: i32) -> Option<Image> {
    // The icon's mark alone: without its white tile, cropped to the triangle.
    let svg = include_str!("../assets/proton-vpn-logo.svg")
        .replacen("viewBox=\"0 0 36 36\"", "viewBox=\"6 6 24 24\"", 1)
        .replacen("fill=\"white\"", "fill=\"none\"", 1);
    let stream =
        gtk::gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(svg.into_bytes()));
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
        &stream,
        size * 2,
        size * 2,
        true,
        gtk::gio::Cancellable::NONE,
    )
    .ok()?;
    let image = Image::from_paintable(Some(&gdk::Texture::for_pixbuf(&pixbuf)));
    image.set_pixel_size(size);
    Some(image)
}

struct ChangeCooldown {
    attempts: u64,
    limit: u64,
    short: u64,
    long: u64,
    until: std::time::Instant,
}

impl Default for ChangeCooldown {
    fn default() -> Self {
        Self {
            attempts: 0,
            limit: 4,
            short: 90,
            long: 1200,
            until: std::time::Instant::now(),
        }
    }
}

impl ChangeCooldown {
    fn configure(&mut self, config: &serde_json::Value) {
        if let (Some(limit), Some(short), Some(long)) = (
            config["ChangeServerAttemptLimit"].as_u64(),
            config["ChangeServerShortDelayInSeconds"].as_u64(),
            config["ChangeServerLongDelayInSeconds"].as_u64(),
        ) {
            self.limit = limit;
            self.short = short;
            self.long = long;
        }
    }
    fn arm(&mut self) {
        self.attempts += 1;
        let delay = if self.attempts >= self.limit {
            self.attempts = 0;
            self.long
        } else {
            self.short
        };
        self.until = std::time::Instant::now()
            .checked_add(std::time::Duration::from_secs(delay))
            .unwrap_or_else(std::time::Instant::now);
    }
    fn remaining(&self) -> u64 {
        self.until
            .saturating_duration_since(std::time::Instant::now())
            .as_secs_f64()
            .ceil() as u64
    }
}

#[derive(Clone)]
struct LoginWidgets {
    username: Entry,
    password: Entry,
}

pub fn run(api: ProtonApi, session: Option<Session>) -> glib::ExitCode {
    glib::set_application_name("Proton VPN");
    let app = adw::Application::builder()
        .application_id(crate::APP_ID)
        .build()
        .upcast::<Application>();

    let (mut prefs, notice) = match Preferences::load_or_reset() {
        Ok(loaded) => loaded,
        Err(error) => {
            log::error!("{error:#}");
            return glib::ExitCode::FAILURE;
        }
    };
    if let Some(text) = &notice {
        log::warn!("Settings were reset: {text}");
        // The defaults say Off. Keep a kill switch that is still active
        // visible in Settings, so it can be turned off there.
        if let Ok(mode) = crate::runtime().block_on(crate::guard::active_mode()) {
            prefs.tunnel.kill_switch = mode;
        }
        // Write them now, so the next start finds the same settings.
        if let Err(error) = prefs.save() {
            log::warn!("The reset settings could not be saved: {error:#}");
        }
    }
    let state = initial_state(api, session, prefs);
    state.borrow_mut().notice = notice;

    app.connect_startup({
        let appearance = state.borrow().prefs.appearance;
        move |_| {
            gtk::Window::set_default_icon_name(crate::APP_ID);
            load_css();
            apply_appearance(appearance);
        }
    });
    app.add_main_option(
        "start-minimized",
        glib::Char::from(b'm'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Start minimized",
        None,
    );
    app.connect_activate(move |app| {
        if let Some(window) = app.active_window() {
            window.present();
            return;
        }
        build_window(app, state.clone());
    });

    app.run()
}

fn initial_state(
    api: ProtonApi,
    session: Option<Session>,
    prefs: Preferences,
) -> Rc<RefCell<UiState>> {
    let (tray, _) = tokio::sync::watch::channel(tray::TrayState::default());
    Rc::new(RefCell::new(UiState {
        prefs,
        tray,
        tier: 0,
        startup: true,
        stopping: false,
        api,
        session,
        catalog_request: 0,
        connection_request: 0,
        stop: None,
        current: None,
        next: None,
        retry: 0,
        settings: Default::default(),
        quitting: false,
        key_options: None,
        flags: Default::default(),
        allowed_pick: false,
        last_country: None,
        recent_locations: Vec::new(),
        ended: None,
        survey: None,
        notice: None,
        cooldown: Default::default(),
        count_change: false,
        established: false,
    }))
}

fn load_css() {
    adw::init().expect("cannot initialize libadwaita");
    let provider = CssProvider::new();
    provider.connect_parsing_error(|_, _, error| log::warn!("Interface stylesheet: {error}"));
    let display = gdk::Display::default().expect("no GTK display");
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let manager = adw::StyleManager::default();
    let load_palette = move |manager: &adw::StyleManager| {
        let palette = if manager.is_dark() {
            include_str!("../assets/style-dark.css")
        } else {
            include_str!("../assets/style-light.css")
        };
        provider.load_from_data(&format!(
            "{palette}\n{}",
            include_str!("../assets/style.css")
        ));
    };
    load_palette(&manager);
    manager.connect_dark_notify(load_palette);
}

fn apply_appearance(appearance: Appearance) {
    adw::StyleManager::default().set_color_scheme(match appearance {
        Appearance::System => adw::ColorScheme::Default,
        Appearance::Light => adw::ColorScheme::ForceLight,
        Appearance::Dark => adw::ColorScheme::ForceDark,
    });
}

fn build_window(app: &Application, state: Rc<RefCell<UiState>>) -> Rc<ServerBrowser> {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .default_width(440)
        .default_height(540)
        .width_request(370)
        .height_request(400)
        .title("Proton VPN")
        .build();

    let header = adw::HeaderBar::builder()
        .css_classes(["workspace-header"])
        .build();
    let bar_title = GtkBox::new(Orientation::Horizontal, 8);
    if let Some(logo) = logo(20) {
        bar_title.append(&logo);
    }
    let title = Label::new(Some("Proton VPN"));
    title.add_css_class("window-title");
    bar_title.append(&title);
    header.set_title_widget(Some(&bar_title));

    let stack = Stack::builder()
        .hhomogeneous(false)
        .vhomogeneous(false)
        .hexpand(true)
        .vexpand(true)
        .build();
    stack.connect_visible_child_name_notify({
        let window = window.downgrade();
        move |stack| {
            if let Some(w) = window.upgrade() {
                let size = if on_main(stack) {
                    (1250, 820)
                } else {
                    (440, 540)
                };
                w.set_default_size(size.0, size.1);
            }
        }
    });

    let main_widgets = ServerBrowser::new();
    main_widgets.add_breakpoints(&window);
    main_widgets.set_protection(&state.borrow().prefs.tunnel);
    let side_toggle = gtk::ToggleButton::builder()
        .icon_name("sidebar-show-symbolic")
        .tooltip_text("Show locations (F9)")
        .visible(false)
        .build();
    side_toggle.set_valign(gtk::Align::Center);
    side_toggle.set_action_name(Some("win.toggle-locations"));
    header.pack_start(&side_toggle);
    let workspace_toolbar = adw::ToolbarView::new();
    // The map continues under the header bar.
    workspace_toolbar.set_extend_content_to_top_edge(true);
    main_widgets.scroll.vadjustment().connect_value_changed({
        let header = header.downgrade();
        move |position| {
            if let Some(header) = header.upgrade() {
                if position.value() > 0.0 {
                    header.add_css_class("scrolled");
                } else {
                    header.remove_css_class("scrolled");
                }
            }
        }
    });
    let dashboard = main_widgets.page.content();
    main_widgets.page.set_content(None::<&gtk::Widget>);
    workspace_toolbar.set_content(dashboard.as_ref());
    main_widgets.page.set_content(Some(&workspace_toolbar));
    let toggle_action = gtk::gio::SimpleAction::new_stateful(
        "toggle-locations",
        None,
        &main_widgets.page.shows_sidebar().to_variant(),
    );
    toggle_action.set_enabled(false);
    toggle_action.connect_activate({
        let page = main_widgets.page.downgrade();
        move |_, _| {
            if let Some(page) = page.upgrade() {
                page.set_show_sidebar(!page.shows_sidebar());
            }
        }
    });
    main_widgets.page.connect_show_sidebar_notify({
        let action = toggle_action.downgrade();
        let button = side_toggle.downgrade();
        move |page| {
            let shown = page.shows_sidebar();
            if let Some(action) = action.upgrade() {
                action.set_state(&shown.to_variant());
            }
            if let Some(button) = button.upgrade() {
                button.set_tooltip_text(Some(if shown {
                    "Hide locations (F9)"
                } else {
                    "Show locations (F9)"
                }));
            }
        }
    });
    window.add_action(&toggle_action);
    app.set_accels_for_action("win.toggle-locations", &["F9"]);
    let search_action = gtk::gio::SimpleAction::new("search-locations", None);
    search_action.set_enabled(false);
    search_action.connect_activate({
        let browser = Rc::downgrade(&main_widgets);
        move |_, _| {
            if let Some(browser) = browser.upgrade() {
                browser.focus_search();
            }
        }
    });
    window.add_action(&search_action);
    app.set_accels_for_action("win.search-locations", &["<Primary>f"]);
    let favorite_action =
        gtk::gio::SimpleAction::new("toggle-server-favorite", Some(glib::VariantTy::STRING));
    favorite_action.set_enabled(false);
    favorite_action.connect_activate({
        let state = state.clone();
        let browser = Rc::downgrade(&main_widgets);
        move |_, target| {
            let (Some(browser), Some(name)) =
                (browser.upgrade(), target.and_then(glib::Variant::str))
            else {
                return;
            };
            let mut ui = state.borrow_mut();
            if ui.settings.upgrade().is_some() {
                return;
            }
            let mut prefs = ui.prefs.clone();
            let previous_count = prefs.pins.len();
            prefs.pins.retain(|pin| !pin.eq_ignore_ascii_case(name));
            if prefs.pins.len() == previous_count {
                prefs.pins.push(name.to_owned());
            }
            if let Err(error) = prefs.save() {
                browser.message(&format!("Could not save favorites: {error:#}"));
                return;
            }
            if ui.allowed_pick {
                ui.tray
                    .send_modify(|tray| tray.pins.clone_from(&prefs.pins));
            }
            browser.set_pins(&prefs.pins);
            ui.prefs = prefs;
        }
    });
    window.add_action(&favorite_action);
    main_widgets.survey.connect_clicked({
        let state = state.clone();
        move |button| {
            let ui = state.borrow();
            if let (Some(id), Some(session), Some(parent)) = (
                ui.survey.clone(),
                ui.session.clone(),
                button.root().and_downcast::<gtk::Window>(),
            ) {
                let b = button.clone();
                crate::support::survey(&parent, ui.api.clone(), session, move || {
                    if let Ok(path) = crate::storage::data_dir() {
                        let _ = crate::preferences::save_json(&path.join("survey-seen.json"), &id);
                    }
                    b.set_visible(false);
                });
            }
        }
    });
    let recent = gtk::gio::SimpleAction::new("connect-country", Some(glib::VariantTy::STRING));
    recent.connect_activate({
        let state = state.clone();
        let browser = main_widgets.clone();
        move |_, v| {
            if let Some(country) = v.and_then(glib::Variant::str) {
                connect_to(&state, &browser, country);
            }
        }
    });
    app.add_action(&recent);
    main_widgets.country_connect.connect_clicked({
        let state = state.clone();
        let browser = Rc::downgrade(&main_widgets);
        move |_| {
            if let Some(browser) = browser.upgrade()
                && let Some(code) = browser.current_country()
            {
                connect_to(&state, &browser, &code);
            }
        }
    });
    main_widgets.quick.connect_clicked({
        let state = state.clone();
        let browser = Rc::downgrade(&main_widgets);
        move |_| {
            if let Some(browser) = browser.upgrade() {
                let active = state.borrow().stop.is_some();
                connect_to(&state, &browser, if active { "CHANGE" } else { "FASTEST" });
            }
        }
    });
    main_widgets.connect.connect_clicked({
        let state = state.clone();
        let browser = Rc::downgrade(&main_widgets);
        move |_| {
            if let Some(browser) = browser.upgrade() {
                if state.borrow().stop.is_none() && !state.borrow().allowed_pick {
                    browser.message(
                        "Use Quick connect. Your plan does not include choosing a specific server.",
                    );
                    return;
                }
                if let (Some(current), Some(selected)) =
                    (&state.borrow().current, browser.selected_server())
                    && state.borrow().established
                    && current != &selected.name
                {
                    let name = selected.name.clone();
                    glib::idle_add_local_once({
                        let state = state.clone();
                        move || connect_to(&state, &browser, &name)
                    });
                    return;
                }
                toggle_connection(&state, &browser);
            }
        }
    });
    main_widgets.disconnect.connect_clicked({
        let state = state.clone();
        let browser = Rc::downgrade(&main_widgets);
        move |_| {
            // Without a tunnel to end, toggling would start one.
            let active = state.borrow().stop.is_some();
            if let Some(browser) = browser.upgrade().filter(|_| active) {
                toggle_connection(&state, &browser);
            }
        }
    });
    main_widgets.refresh.connect_clicked({
        let state = state.clone();
        let browser = Rc::downgrade(&main_widgets);
        move |_| {
            if let Some(browser) = browser.upgrade() {
                load_servers(&state, &browser);
            }
        }
    });
    let (two_factor_page, two_factor_hint) = build_two_factor_page(&state, &stack, &main_widgets);
    let (login_page, login_widgets) =
        build_login_page(&state, &stack, &main_widgets, &two_factor_hint);

    stack.add_named(&login_page, Some("login"));
    stack.add_named(&two_factor_page, Some("2fa"));
    stack.add_named(&main_widgets.page, Some("main"));

    let menu_button = build_menu(app, &state, &stack, &main_widgets, &login_widgets);
    workspace_toolbar.add_top_bar(&header);

    let auth_header = adw::HeaderBar::builder()
        .css_classes(["auth-header"])
        .show_title(false)
        .build();
    auth_header.pack_end(&menu_button);
    let tray_available = Rc::new(Cell::new(false));
    let minimize = gtk::gio::SimpleAction::new("minimize", None);
    minimize.connect_activate({
        let window = window.downgrade();
        let tray_available = tray_available.clone();
        move |_, _| {
            if let Some(window) = window.upgrade() {
                minimize_window(&window, tray_available.get());
            }
        }
    });
    // GTK's native header buttons use this action. Leave maximize and close to GTK.
    let window_actions = gtk::gio::SimpleActionGroup::new();
    window_actions.add_action(&minimize);
    for bar in [&header, &auth_header] {
        bar.insert_action_group("window", Some(&window_actions));
    }

    let toolbar = adw::ToolbarView::new();
    toolbar.set_extend_content_to_top_edge(true);
    toolbar.add_top_bar(&auth_header);
    toolbar.set_content(Some(&stack));
    window.set_content(Some(&toolbar));
    stack.connect_visible_child_name_notify({
        let auth_header = auth_header.downgrade();
        let main_header = header.downgrade();
        let menu_on_main = Cell::new(false);
        move |stack| {
            let signed_in = on_main(stack);
            if let (Some(auth_header), Some(main_header)) =
                (auth_header.upgrade(), main_header.upgrade())
            {
                auth_header.set_visible(!signed_in);
                // One menu serves both header bars.
                if menu_on_main.replace(signed_in) != signed_in {
                    let (from, to) = if signed_in {
                        (&auth_header, &main_header)
                    } else {
                        (&main_header, &auth_header)
                    };
                    from.remove(&menu_button);
                    to.pack_end(&menu_button);
                }
            }
            side_toggle.set_visible(signed_in);
            toggle_action.set_enabled(signed_in);
            search_action.set_enabled(signed_in);
            favorite_action.set_enabled(signed_in);
        }
    });
    window.connect_close_request({
        let state = state.clone();
        let app = app.clone();
        let browser = main_widgets.clone();
        let stack = stack.downgrade();
        move |_| {
            if stack.upgrade().is_some_and(|stack| {
                matches!(stack.visible_child_name().as_deref(), Some("login" | "2fa"))
            }) {
                let ui = state.borrow();
                if ui.session.is_none()
                    && ui.stop.is_none()
                    && !ui.stopping
                    && ui.prefs.tunnel.kill_switch != KillSwitch::Standard
                {
                    return glib::Propagation::Proceed;
                }
            }
            request_quit(&app, &state, &browser);
            glib::Propagation::Stop
        }
    });

    let (tray_tx, tray_rx) = unbounded::<TrayCommand>();
    let signed_in = state.borrow().tray.clone();
    tray::spawn(tray_tx, signed_in.subscribe());
    stack.connect_visible_child_name_notify(move |stack| {
        signed_in.send_modify(|s| s.signed_in = on_main(stack));
    });
    let start_minimized = state.borrow().prefs.minimized
        || std::env::args().any(|a| a == "--start-minimized" || a == "-m");
    glib::spawn_future_local({
        let window = window.clone();
        let state = state.clone();
        let stack = stack.clone();
        let browser = main_widgets.clone();
        let app = app.clone();
        async move {
            let mut start_minimized = start_minimized;
            while let Ok(command) = tray_rx.recv().await {
                if let TrayCommand::Availability(available) = command {
                    let was_available = tray_available.replace(available);
                    if std::mem::take(&mut start_minimized) {
                        minimize_window(&window, available);
                    } else if was_available && !available && !window.is_visible() {
                        window.present();
                    }
                    continue;
                }
                if state.borrow().settings.upgrade().is_some()
                    && !matches!(command, TrayCommand::Open | TrayCommand::Settings)
                {
                    continue;
                }
                match command {
                    TrayCommand::Open => {
                        start_minimized = false;
                        window.present();
                    }
                    TrayCommand::Hide => minimize_window(&window, tray_available.get()),
                    TrayCommand::Settings if on_main(&stack) => {
                        window.present();
                        open_settings(&state, &browser, window.upcast_ref());
                    }
                    TrayCommand::Connect(target) if on_main(&stack) => {
                        connect_to(&state, &browser, &target)
                    }
                    TrayCommand::Stop if state.borrow().stop.is_some() => {
                        toggle_connection(&state, &browser)
                    }
                    TrayCommand::Browse if on_main(&stack) => {
                        window.present();
                        browser.focus_search();
                    }
                    TrayCommand::Refresh if on_main(&stack) => load_servers(&state, &browser),
                    TrayCommand::SignOut if on_main(&stack) => {
                        sign_out(&state, &stack, &browser, &login_widgets);
                        window.present();
                    }
                    TrayCommand::Quit => request_quit(&app, &state, &browser),
                    _ => {}
                }
            }
        }
    });

    if state.borrow().session.is_some() {
        show_main(&state, &stack, &main_widgets);
    } else {
        stack.set_visible_child_name("login");
    }

    window.present();
    if let Some(text) = state.borrow_mut().notice.take() {
        gtk::AlertDialog::builder()
            .message("Your settings were reset")
            .detail(text)
            .build()
            .show(Some(&window));
    }
    main_widgets
}

fn minimize_window(window: &adw::ApplicationWindow, tray_available: bool) {
    if tray_available {
        window.set_visible(false);
    } else {
        window.minimize();
    }
}

fn open_settings(state: &Rc<RefCell<UiState>>, browser: &Rc<ServerBrowser>, parent: &gtk::Window) {
    let ui = state.borrow();
    let Some(session) = ui.session.clone() else {
        return;
    };
    if let Some(window) = ui.settings.upgrade() {
        window.present();
        return;
    }
    if ui.stopping {
        return;
    }
    let (api, prefs, active, flags) = (
        ui.api.clone(),
        ui.prefs.clone(),
        ui.stop.is_some(),
        ui.flags.clone(),
    );
    drop(ui);
    let tier = state.clone();
    let state = state.clone();
    let owner = state.clone();
    let browser = browser.clone();
    let window = crate::settings_ui::open(
        parent,
        crate::settings_ui::SettingsInput {
            prefs,
            session,
            api,
            flags,
            connected: active,
        },
        move |n| {
            let mut ui = tier.borrow_mut();
            ui.tier = n;
            ui.allowed_pick = may_pick(n, &ui.flags);
        },
        move |prefs| {
            let mut ui = state.borrow_mut();
            let reconnect = ui.prefs.tunnel != prefs.tunnel && ui.stop.is_some();
            if ui.allowed_pick {
                ui.tray.send_modify(|s| s.pins.clone_from(&prefs.pins));
            }
            browser.set_protection(&prefs.tunnel);
            browser.set_pins(&prefs.pins);
            ui.prefs = prefs;
            if reconnect {
                ui.next = ui.current.clone();
                drop(ui);
                toggle_connection(&state, &browser);
            }
        },
    );
    owner.borrow_mut().settings = window.downgrade();
}

/// The shared start of the sign-in pages: the mark, a title and one line of text.
fn auth_form(title: &str, text: &str) -> (GtkBox, Label) {
    let form = GtkBox::new(Orientation::Vertical, 0);
    form.set_halign(gtk::Align::Center);
    form.set_valign(gtk::Align::Center);
    form.set_width_request(336);
    form.set_margin_top(46);
    form.set_margin_bottom(24);
    form.set_margin_start(16);
    form.set_margin_end(16);
    if let Some(logo) = logo(56) {
        logo.set_halign(gtk::Align::Center);
        form.append(&logo);
    }
    let title = Label::new(Some(title));
    title.add_css_class("page-title");
    title.set_margin_top(14);
    form.append(&title);
    let hint = Label::builder()
        .label(text)
        .css_classes(["subtitle"])
        .wrap(true)
        .max_width_chars(36)
        .justify(gtk::Justification::Center)
        .margin_top(6)
        .margin_bottom(24)
        .build();
    form.append(&hint);
    (form, hint)
}

fn auth_page(form: &GtkBox) -> gtk::Overlay {
    let page = gtk::Overlay::builder()
        .child(&crate::connection_map::backdrop())
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(form)
        .build();
    page.add_overlay(&scroll);
    page
}

fn auth_field(form: &GtkBox, name: &str, entry: &Entry) {
    let label = Label::builder()
        .label(name)
        .css_classes(["field-name"])
        .xalign(0.0)
        .margin_bottom(6)
        .mnemonic_widget(entry)
        .build();
    entry.add_css_class("large");
    entry.update_property(&[gtk::accessible::Property::Label(name)]);
    form.append(&label);
    form.append(entry);
}

/// An error line with its icon. Showing or hiding the label does the same to the line.
fn auth_error(form: &GtkBox) -> Label {
    let line = GtkBox::new(Orientation::Horizontal, 10);
    line.set_margin_top(14);
    line.add_css_class("error-text");
    let icon = Image::from_icon_name("dialog-warning-symbolic");
    icon.set_valign(gtk::Align::Start);
    line.append(&icon);
    let error = Label::builder()
        .wrap(true)
        .xalign(0.0)
        .max_width_chars(36)
        .visible(false)
        .build();
    line.append(&error);
    error
        .bind_property("visible", &line, "visible")
        .sync_create()
        .build();
    form.append(&line);
    error
}

fn build_login_page(
    state: &Rc<RefCell<UiState>>,
    stack: &Stack,
    main_widgets: &Rc<ServerBrowser>,
    two_factor_hint: &Label,
) -> (gtk::Overlay, LoginWidgets) {
    let (form, _) = auth_form("Proton VPN", "Sign in with your Proton account");

    let username = Entry::new();
    auth_field(&form, "Username", &username);

    let password = Entry::builder()
        .visibility(false)
        .input_purpose(gtk::InputPurpose::Password)
        .build();
    username.set_margin_bottom(14);
    auth_field(&form, "Password", &password);

    let error = auth_error(&form);

    let sign_in = Button::with_label("Sign in");
    sign_in.add_css_class("primary");
    sign_in.add_css_class("large");
    sign_in.set_margin_top(20);
    sign_in.set_sensitive(false);
    form.append(&sign_in);

    let spinner = Spinner::new();
    spinner.set_visible(false);
    spinner.set_margin_top(14);
    form.append(&spinner);

    sign_in.connect_clicked({
        let state = state.clone();
        let stack = stack.clone();
        let main_widgets = main_widgets.clone();
        let sign_in = sign_in.clone();
        let spinner = spinner.clone();
        let error = error.clone();
        let two_factor_hint = two_factor_hint.clone();
        let username = username.clone();
        let password = password.clone();
        move |_| {
            let username_text = username.text().to_string();
            let password_text = password.text().to_string();
            if username_text.trim().is_empty() || password_text.is_empty() {
                error.set_text("Enter your username and password.");
                error.set_visible(true);
                return;
            }

            spinner.start();
            spinner.set_visible(true);
            sign_in.set_sensitive(false);
            username.set_sensitive(false);
            password.set_sensitive(false);
            error.set_visible(false);

            let api = state.borrow().api.clone();
            let (tx, rx) = unbounded();
            crate::runtime().spawn(async move {
                let result = api.login(&username_text, &password_text).await;
                let _ = tx.send(result).await;
            });

            let state = state.clone();
            let stack = stack.clone();
            let main_widgets = main_widgets.clone();
            let sign_in = sign_in.clone();
            let spinner = spinner.clone();
            let error = error.clone();
            let two_factor_hint = two_factor_hint.clone();
            let username = username.clone();
            let password = password.clone();
            glib::spawn_future_local(async move {
                if let Ok(result) = rx.recv().await {
                    spinner.stop();
                    spinner.set_visible(false);
                    sign_in.set_sensitive(true);
                    username.set_sensitive(true);
                    password.set_sensitive(true);
                    password.set_text("");
                    match result {
                        Ok(LoginOutcome::Authenticated(session)) => {
                            finish_login(&state, &stack, &main_widgets, session).await;
                        }
                        Ok(LoginOutcome::TwoFactorRequired { session, info }) => {
                            state.borrow_mut().session = Some(session);
                            if info.totp {
                                two_factor_hint.set_text(
                                    "Enter the 6-digit code from your authenticator app.",
                                );
                            } else if info.fido2.is_some() {
                                two_factor_hint.set_text(
                                    "Use your registered security key or enter a recovery code.",
                                );
                            } else {
                                two_factor_hint.set_text(
                                    "Enter your two-factor authentication code \
                                     or recovery code.",
                                );
                            }
                            state.borrow_mut().key_options = info.fido2;
                            stack.set_visible_child_name("2fa");
                        }
                        Err(err) => {
                            log::warn!("login failed: {err:?}");
                            error.set_text(&api::status_hint(&err));
                            error.set_visible(true);
                        }
                    }
                }
            });
        }
    });

    password.connect_activate({
        let sign_in = sign_in.clone();
        move |_| {
            if sign_in.is_sensitive() {
                sign_in.emit_clicked();
            }
        }
    });

    username.connect_changed({
        let sign_in = sign_in.clone();
        let password = password.clone();
        move |entry| {
            sign_in.set_sensitive(!entry.text().trim().is_empty() && !password.text().is_empty());
        }
    });
    password.connect_changed({
        let sign_in = sign_in.clone();
        let username = username.clone();
        move |entry| {
            sign_in.set_sensitive(!entry.text().is_empty() && !username.text().trim().is_empty());
        }
    });

    (auth_page(&form), LoginWidgets { username, password })
}

fn build_two_factor_page(
    state: &Rc<RefCell<UiState>>,
    stack: &Stack,
    main_widgets: &Rc<ServerBrowser>,
) -> (gtk::Overlay, Label) {
    let (form, hint) = auth_form(
        "Two-factor authentication",
        "Enter the 6-digit code from your authenticator app.",
    );

    let code = Entry::builder().max_length(8).build();
    auth_field(&form, "Code or recovery code", &code);

    let error = auth_error(&form);

    let verify = Button::with_label("Verify");
    verify.add_css_class("primary");
    verify.set_margin_top(20);
    form.append(&verify);
    let key = Button::with_label("Use security key…");
    key.set_margin_top(10);
    form.append(&key);
    stack.connect_visible_child_name_notify({
        let state = state.clone();
        let key = key.clone();
        let code = code.clone();
        move |s| {
            if s.visible_child_name().as_deref() == Some("2fa") {
                key.set_visible(state.borrow().key_options.is_some());
                code.set_text("");
            }
        }
    });

    let back = Button::with_label("Back");
    back.add_css_class("text");
    back.set_margin_top(10);
    form.append(&back);
    for button in [&verify, &key, &back] {
        button.add_css_class("large");
    }

    back.connect_clicked({
        let state = state.clone();
        let stack = stack.clone();
        let error = error.clone();
        move |_| {
            let mut ui = state.borrow_mut();
            ui.session = None;
            ui.key_options = None;
            drop(ui);
            error.set_visible(false);
            stack.set_visible_child_name("login");
        }
    });

    for (button, use_key) in [(&verify, false), (&key, true)] {
        button.connect_clicked({
            let state = state.clone();
            let stack = stack.clone();
            let main_widgets = main_widgets.clone();
            let code = code.clone();
            let error = error.clone();
            let form = form.clone();
            move |button| {
                let code_text = code.text().to_string();
                if !use_key && code_text.len() != 6 && code_text.len() != 8 {
                    error.set_text("Enter a 6-digit code or an 8-character recovery code.");
                    error.set_visible(true);
                    return;
                }
                let Some(session) = state.borrow().session.clone() else {
                    error.set_text("Session expired. Sign in again.");
                    error.set_visible(true);
                    return;
                };
                let api = state.borrow().api.clone();
                let options = state.borrow().key_options.clone();
                let parent = button.root().and_downcast::<gtk::Window>().unwrap();
                form.set_sensitive(false);
                let form = form.clone();
                error.set_visible(false);

                let state = state.clone();
                let stack = stack.clone();
                let main_widgets = main_widgets.clone();
                let error = error.clone();
                glib::spawn_future_local(async move {
                    let result = async {
                        let answer = if use_key {
                            crate::security_key::assertion(
                                &parent,
                                options.ok_or_else(|| {
                                    anyhow::anyhow!("No security key is registered")
                                })?,
                            )
                            .await?
                        } else {
                            serde_json::json!({"TwoFactorCode":code_text})
                        };
                        crate::runtime()
                            .spawn(async move { api.submit_2fa(&session, answer).await })
                            .await?
                    }
                    .await;
                    form.set_sensitive(true);
                    match result {
                        Ok(session) => {
                            finish_login(&state, &stack, &main_widgets, session).await;
                        }
                        Err(err) => {
                            log::warn!("2FA failed: {err:?}");
                            error.set_text(&err.to_string());
                            error.set_visible(true);
                        }
                    }
                });
            }
        });
    }
    code.connect_activate({
        let verify = verify.clone();
        move |_| verify.emit_clicked()
    });

    (auth_page(&form), hint)
}

async fn finish_login(
    state: &Rc<RefCell<UiState>>,
    stack: &Stack,
    browser: &Rc<ServerBrowser>,
    session: Session,
) {
    let api = state.borrow().api.clone();
    let saved = session.clone();
    let result = crate::runtime()
        .spawn(async move {
            api.use_session(Some(saved.clone())).await;
            saved.save().await
        })
        .await;
    {
        let mut ui = state.borrow_mut();
        ui.session = Some(session);
        ui.key_options = None;
        ui.startup = true;
    }
    show_main(state, stack, browser);
    if !matches!(result, Ok(Ok(()))) {
        browser
            .message("Signed in for this session. Could not save the login to the system keyring.");
    }
}

fn build_menu(
    app: &Application,
    state: &Rc<RefCell<UiState>>,
    stack: &Stack,
    main_widgets: &Rc<ServerBrowser>,
    login_widgets: &LoginWidgets,
) -> MenuButton {
    let menu_button = MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("Main menu (F10)")
        .primary(true)
        .build();
    menu_button.set_margin_end(8);
    menu_button.set_valign(gtk::Align::Center);

    let popover = Popover::new();
    popover.add_css_class("primary-menu");
    popover.set_has_arrow(false);
    popover.set_halign(gtk::Align::End);
    popover.set_offset(0, 6);
    let content = GtkBox::new(Orientation::Vertical, 0);
    content.set_width_request(264);
    content.append(&theme_switcher(app, state));
    content.append(&gtk::Separator::new(Orientation::Horizontal));

    let menu = GtkBox::new(Orientation::Vertical, 0);

    for (name, icon, target) in [
        ("Quick connect", "network-vpn-symbolic", "FASTEST"),
        (
            "Connect to a random server",
            "media-playlist-shuffle-symbolic",
            "RANDOM",
        ),
    ] {
        let button = menu_item(name, icon, None);
        let state = state.clone();
        let browser = main_widgets.clone();
        let popover = popover.clone();
        button.connect_clicked(move |_| {
            popover.popdown();
            connect_to(&state, &browser, target);
        });
        menu.append(&button);
        let button_copy = button.clone();
        stack.connect_visible_child_name_notify(move |s| button_copy.set_visible(on_main(s)));
        button.set_visible(false);
    }

    let settings = menu_item("Settings…", "preferences-system-symbolic", Some("Ctrl+,"));
    let action = gtk::gio::SimpleAction::new("preferences", None);
    action.connect_activate({
        let app = app.clone();
        let state = state.clone();
        let popover = popover.clone();
        let browser = main_widgets.clone();
        move |_, _| {
            popover.popdown();
            if let Some(window) = app.active_window() {
                open_settings(&state, &browser, &window);
            }
        }
    });
    app.add_action(&action);
    app.set_accels_for_action("app.preferences", &["<Primary>comma"]);
    settings.set_action_name(Some("app.preferences"));
    menu.append(&settings);

    let refresh = menu_item("Refresh servers", "view-refresh-symbolic", None);
    refresh.connect_clicked({
        let state = state.clone();
        let main_widgets = main_widgets.clone();
        let popover = popover.clone();
        move |_| {
            popover.popdown();
            load_servers(&state, &main_widgets);
        }
    });
    menu.append(&refresh);

    let sign_out_button = menu_item("Sign out", "system-log-out-symbolic", None);
    sign_out_button.connect_clicked({
        let state = state.clone();
        let stack = stack.clone();
        let main_widgets = main_widgets.clone();
        let login_widgets = login_widgets.clone();
        let popover = popover.clone();
        move |_| {
            popover.popdown();
            sign_out(&state, &stack, &main_widgets, &login_widgets);
        }
    });
    menu.append(&sign_out_button);
    refresh.set_sensitive(false);
    action.set_enabled(false);
    sign_out_button.set_sensitive(false);
    stack.connect_visible_child_name_notify(move |stack| {
        let signed_in = on_main(stack);
        refresh.set_sensitive(signed_in);
        action.set_enabled(signed_in);
        sign_out_button.set_sensitive(signed_in);
    });

    menu.append(&gtk::Separator::new(Orientation::Horizontal));
    let report = menu_item("Report an issue…", "dialog-warning-symbolic", None);
    report.connect_clicked({
        let app = app.clone();
        let ui = state.clone();
        let popover = popover.clone();
        move |_| {
            popover.popdown();
            if let Some(window) = app.active_window() {
                let ui = ui.borrow();
                let diagnostic = format!(
                    "Rust GTK client {}\nProtocol: {:?}\nNetworkManager connection active: {}",
                    env!("CARGO_PKG_VERSION"),
                    ui.prefs.tunnel.protocol,
                    ui.stop.is_some()
                );
                crate::support::report(&window, ui.api.clone(), ui.session.clone(), diagnostic);
            }
        }
    });
    menu.append(&report);
    let notes = menu_item("Release notes", "starred-symbolic", None);
    notes.connect_clicked({
        let app = app.clone();
        let popover = popover.clone();
        move |_| {
            popover.popdown();
            if let Some(window) = app.active_window() {
                crate::support::notes(&window);
            }
        }
    });
    menu.append(&notes);
    let about = menu_item("About Proton VPN", "help-about-symbolic", None);
    about.connect_clicked({
        let app = app.clone();
        let popover = popover.clone();
        move |_| {
            popover.popdown();
            show_about(app.active_window().as_ref());
        }
    });
    menu.append(&about);

    let quit = menu_item("Quit", "application-exit-symbolic", None);
    quit.connect_clicked({
        let app = app.clone();
        let state = state.clone();
        let browser = main_widgets.clone();
        move |_| request_quit(&app, &state, &browser)
    });
    menu.append(&quit);

    content.append(&menu);
    popover.set_child(Some(&content));
    menu_button.set_popover(Some(&popover));
    menu_button
}

/// One page, without tabs: the mark, name, version, developer and license.
fn show_about(parent: Option<&gtk::Window>) {
    let window = gtk::Window::builder()
        .modal(true)
        .destroy_with_parent(true)
        .resizable(false)
        .default_width(380)
        .title("About Proton VPN")
        .build();
    window.set_transient_for(parent);
    let header = gtk::HeaderBar::new();
    let heading = Label::new(Some("About"));
    heading.add_css_class("window-title");
    header.set_title_widget(Some(&heading));
    window.set_titlebar(Some(&header));

    let content = GtkBox::new(Orientation::Vertical, 6);
    content.set_margin_top(12);
    content.set_margin_bottom(28);
    content.set_margin_start(28);
    content.set_margin_end(28);
    if let Some(logo) = logo(84) {
        logo.set_margin_bottom(8);
        content.append(&logo);
    }
    let name = Label::new(Some("Proton VPN"));
    name.add_css_class("page-title");
    content.append(&name);
    let version = Label::new(Some(concat!("Version ", env!("CARGO_PKG_VERSION"))));
    version.add_css_class("subtitle");
    content.append(&version);

    // Cargo stores the author as "Name <email>"; show the name.
    let developer = env!("CARGO_PKG_AUTHORS")
        .split(" <")
        .next()
        .unwrap_or_default();
    let author = Label::new(Some(&format!("Developed by {developer}")));
    author.set_margin_top(12);
    content.append(&author);
    let homepage = env!("CARGO_PKG_HOMEPAGE");
    let website = Label::builder()
        .use_markup(true)
        .label(format!(
            "<a href=\"{homepage}\">{}</a>",
            homepage.trim_start_matches("https://")
        ))
        .build();
    content.append(&website);
    let license = Label::builder()
        .use_markup(true)
        .wrap(true)
        .justify(gtk::Justification::Center)
        .max_width_chars(42)
        .margin_top(16)
        .label(
            "This program comes with absolutely no warranty.\nSee the \
             <a href=\"https://www.gnu.org/licenses/gpl-3.0.html\">GNU General Public \
             License, version 3 or later</a> for details.",
        )
        .build();
    license.add_css_class("setting-hint");
    content.append(&license);
    window.set_child(Some(&content));

    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed({
        let window = window.downgrade();
        move |_, key, _, _| {
            if key == gdk::Key::Escape
                && let Some(window) = window.upgrade()
            {
                window.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }
    });
    window.add_controller(keys);
    window.present();
}

fn menu_item(title: &str, icon: &str, shortcut: Option<&str>) -> Button {
    let row = GtkBox::new(Orientation::Horizontal, 12);
    row.append(&Image::from_icon_name(icon));
    let title_label = Label::new(Some(title));
    title_label.set_xalign(0.0);
    title_label.set_hexpand(true);
    row.append(&title_label);
    if let Some(shortcut) = shortcut {
        let keys = Label::new(Some(shortcut));
        keys.add_css_class("menu-shortcut");
        row.append(&keys);
    }
    let button = Button::builder()
        .child(&row)
        .css_classes(["menu-item"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label(title)]);
    button
}

fn theme_switcher(app: &Application, state: &Rc<RefCell<UiState>>) -> GtkBox {
    let choices = [
        (
            Appearance::System,
            "system",
            "System",
            "Follow system appearance",
        ),
        (Appearance::Light, "light", "Light", "Light appearance"),
        (Appearance::Dark, "dark", "Dark", "Dark appearance"),
    ];
    let initial = state.borrow().prefs.appearance;
    let key = choices
        .iter()
        .find(|(appearance, ..)| *appearance == initial)
        .map_or("system", |(_, key, ..)| *key);
    let action = gtk::gio::SimpleAction::new_stateful(
        "theme",
        Some(glib::VariantTy::STRING),
        &key.to_variant(),
    );
    let message = Label::builder().wrap(true).visible(false).build();
    message.add_css_class("error-text");
    action.connect_activate({
        let message = message.downgrade();
        let state = state.clone();
        move |action, target| {
            let Some(key) = target.and_then(glib::Variant::str) else {
                return;
            };
            let Some(&(appearance, ..)) = choices.iter().find(|(_, option, ..)| *option == key)
            else {
                return;
            };
            let mut ui = state.borrow_mut();
            ui.prefs.appearance = appearance;
            apply_appearance(appearance);
            action.set_state(&key.to_variant());
            let failure = ui.prefs.save().err();
            if let Some(error) = &failure {
                log::warn!("Could not save appearance: {error:#}");
            }
            if let Some(message) = message.upgrade() {
                message.set_text("Appearance could not be saved.");
                message.set_visible(failure.is_some());
            }
        }
    });
    app.add_action(&action);

    let swatches = GtkBox::new(Orientation::Horizontal, 24);
    swatches.set_halign(gtk::Align::Center);
    swatches.add_css_class("theme-switcher");
    swatches.update_property(&[gtk::accessible::Property::Label("Appearance")]);
    for (_, key, title, name) in choices {
        let swatch = GtkBox::builder()
            .width_request(38)
            .height_request(38)
            .css_classes(["theme-swatch", key])
            .build();
        let button = gtk::ToggleButton::builder()
            .child(&swatch)
            .tooltip_text(name)
            .css_classes(["theme-button"])
            .build();
        button.set_action_target_value(Some(&key.to_variant()));
        button.set_action_name(Some("app.theme"));
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        button.set_halign(gtk::Align::Center);
        let caption = Label::new(Some(title));
        caption.add_css_class("theme-name");
        let mark = {
            let caption = caption.downgrade();
            move |button: &gtk::ToggleButton| {
                if let Some(caption) = caption.upgrade() {
                    if button.is_active() {
                        caption.add_css_class("chosen");
                    } else {
                        caption.remove_css_class("chosen");
                    }
                }
            }
        };
        mark(&button);
        button.connect_active_notify(mark);
        let choice = GtkBox::new(Orientation::Vertical, 4);
        choice.append(&button);
        choice.append(&caption);
        swatches.append(&choice);
    }
    let row = GtkBox::new(Orientation::Vertical, 0);
    row.append(&swatches);
    row.append(&message);
    row
}

fn sign_out(
    state: &Rc<RefCell<UiState>>,
    stack: &Stack,
    main_widgets: &Rc<ServerBrowser>,
    login_widgets: &LoginWidgets,
) {
    let active = {
        let ui = state.borrow();
        ui.session.is_some()
            && (ui.stop.is_some() || ui.stopping || ui.prefs.tunnel.kill_switch != KillSwitch::Off)
    };
    if active {
        let state = state.clone();
        let stack = stack.clone();
        let browser = main_widgets.clone();
        let login = login_widgets.clone();
        let parent = stack.root().and_downcast::<gtk::Window>();
        gtk::AlertDialog::builder().message("Disconnect and sign out?").detail("Signing out closes the tunnel and disables the kill switch, including Advanced mode.")
            .buttons(["Cancel","Sign out"]).cancel_button(0).default_button(0).build().choose(parent.as_ref(),None::<&gtk::gio::Cancellable>,move |r|{
                if r==Ok(1) {finish_sign_out(&state,&stack,&browser,&login);}
            });
        return;
    }
    finish_sign_out(state, stack, main_widgets, login_widgets);
}

fn finish_sign_out(
    state: &Rc<RefCell<UiState>>,
    stack: &Stack,
    main_widgets: &Rc<ServerBrowser>,
    login_widgets: &LoginWidgets,
) {
    let (api, session) = {
        let ui = state.borrow();
        (ui.api.clone(), ui.session.clone())
    };
    let Some(session) = session else { return };
    let (ended, prefs) = {
        let mut ui = state.borrow_mut();
        if let Some(stop) = ui.stop.take() {
            let _ = stop.send(false);
        }
        (ui.ended.take(), ui.prefs.clone())
    };
    let task = crate::runtime().spawn(async move {
        if let Some(ended) = ended {
            let _ = ended.await;
        }
        let mut prefs = prefs;
        if prefs.tunnel.kill_switch != KillSwitch::Off {
            crate::guard::set(KillSwitch::Off, api.api_ip).await?;
            prefs.tunnel.kill_switch = KillSwitch::Off;
            prefs.save()?;
        }
        let path = recents_path(&session)?;
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        api.logout(&session).await?;
        Ok::<_, anyhow::Error>(prefs)
    });
    stack.set_sensitive(false);
    glib::spawn_future_local({
        let stack = stack.clone();
        let state = state.clone();
        async move {
            let result = task.await;
            if let Ok(Ok(prefs)) = result {
                state.borrow_mut().prefs = prefs;
            } else if let Some(parent) = stack.root().and_downcast::<gtk::Window>() {
                gtk::AlertDialog::builder().message("Sign-out did not finish").detail("The remote session or saved keyring entry could not be removed. Check your connection and the system keyring.").build().show(Some(&parent));
            }
            stack.set_sensitive(true);
        }
    });
    {
        let mut state = state.borrow_mut();
        state.session = None;
        state.catalog_request += 1;
        state.connection_request += 1;
        state.stop.take();
        state.current = None;
        state.next = None;
        state.retry = 0;
        state.cooldown = Default::default();
        state.established = false;
        state.count_change = false;
        state.last_country = None;
        state.recent_locations.clear();
        state.startup = false;
        state.stopping = false;
        state.tier = 0;
        state.tray.send_modify(|s| {
            *s = Default::default();
        });
    }
    main_widgets.reset();
    main_widgets.survey.set_visible(false);
    login_widgets.username.set_text("");
    login_widgets.password.set_text("");
    stack.set_visible_child_name("login");
}

fn show_main(state: &Rc<RefCell<UiState>>, stack: &Stack, browser: &Rc<ServerBrowser>) {
    stack.set_visible_child_name("main");
    let mut ui = state.borrow_mut();
    browser.set_pins(&ui.prefs.pins);
    ui.recent_locations = ui.session.as_ref().map(read_recents).unwrap_or_default();
    browser.set_recents(&ui.recent_locations);
    let api = ui.api.clone();
    let session = ui.session.clone();
    drop(ui);
    if let Some(session) = session {
        let uid = session.uid.clone();
        let state = state.clone();
        let browser = browser.clone();
        let task = crate::runtime().spawn(async move { api.active_survey(&session).await });
        glib::spawn_future_local(async move {
            if let Ok(Ok(Some(id))) = task.await
                && state
                    .borrow()
                    .session
                    .as_ref()
                    .is_some_and(|s| s.uid == uid)
            {
                let seen = crate::storage::data_dir()
                    .ok()
                    .and_then(|path| std::fs::read(path.join("survey-seen.json")).ok())
                    .and_then(|d| serde_json::from_slice::<String>(&d).ok());
                if seen.as_ref() != Some(&id) {
                    state.borrow_mut().survey = Some(id);
                    browser.survey.set_visible(true);
                }
            }
        });
    }
    load_servers(state, browser);
}

fn load_servers(state: &Rc<RefCell<UiState>>, browser: &Rc<ServerBrowser>) {
    if !browser.refresh.is_sensitive() {
        return;
    }
    let (session, api, request) = {
        let mut state = state.borrow_mut();
        let Some(session) = state.session.clone() else {
            return;
        };
        state.catalog_request += 1;
        (session, state.api.clone(), state.catalog_request)
    };
    browser.loading();
    let task = crate::runtime().spawn(async move {
        let (servers, account, flags, config) = tokio::join!(
            api.fetch_servers(&session),
            api.vpn_account(&session),
            api.feature_flags(&session),
            api.request(
                reqwest::Method::GET,
                "/vpn/v2/clientconfig",
                None,
                Some(&session)
            )
        );
        let mut servers = servers?;
        servers.retain(|s| s.status != Some(0));
        servers.sort_by_cached_key(|s| glib::FilenameCollationKey::from(s.name.as_str()));
        Ok::<_, anyhow::Error>((servers, account, flags, config))
    });
    let state = state.clone();
    let browser = browser.clone();
    glib::spawn_future_local(async move {
        let result = crate::joined(task).await;
        if state.borrow().catalog_request == request {
            match result {
                Ok((servers, account, flags, config)) => {
                    let mut ui = state.borrow_mut();
                    let has_account = account.is_ok();
                    if let Ok(account) = account {
                        ui.tier = account.max_tier;
                    }
                    ui.flags = flags.unwrap_or_else(|_| ["FreeRescope".to_owned()].into());
                    ui.allowed_pick = has_account && may_pick(ui.tier, &ui.flags);
                    ui.tray.send_modify(|s| {
                        s.pins = if ui.allowed_pick {
                            ui.prefs.pins.clone()
                        } else {
                            vec![]
                        }
                    });
                    if let Ok(config) = config {
                        ui.cooldown.configure(&config);
                    }
                    sync_tray_recents(&ui);
                    browser.country_connect.set_sensitive(ui.allowed_pick);
                    let target = (ui.allowed_pick && ui.startup).then(|| ui.prefs.startup.clone());
                    ui.startup = !has_account && ui.startup;
                    drop(ui);
                    browser.loaded(Ok(servers));
                    if let Some(target) = target.filter(|s| !s.is_empty()) {
                        connect_to(&state, &browser, &target);
                    }
                }
                Err(e) => browser.loaded(Err(e)),
            }
        }
    });
}

fn connect_to(state: &Rc<RefCell<UiState>>, browser: &Rc<ServerBrowser>, target: &str) {
    let mut ui = state.borrow_mut();
    if ui.stopping || ui.quitting {
        return;
    }
    if ui.stop.is_some() && !ui.allowed_pick && ui.established && ui.cooldown.remaining() > 0 {
        browser.message("Please wait for the change-server countdown.");
        return;
    }
    let omit = if target == "CHANGE" {
        browser.id_for(ui.current.as_deref().unwrap_or_default())
    } else {
        None
    };
    if !ui.allowed_pick
        && !matches!(target, "CHANGE" | "FASTEST" | "RANDOM")
        && ui.current.as_deref() != Some(target)
    {
        browser.message("Choosing a specific destination requires a paid plan.");
        return;
    }
    let destination = if target == "CHANGE" {
        ui.last_country
            .as_ref()
            .map_or_else(|| "RANDOM".into(), |c| format!("RANDOM:{c}"))
    } else {
        target.to_owned()
    };
    if !browser.select_destination(
        &destination,
        ui.tier,
        ui.prefs.tunnel.port_forwarding,
        omit.as_deref(),
    ) {
        return;
    }
    ui.count_change = ui.established && !ui.allowed_pick;
    if target != "CHANGE" {
        ui.last_country = valid_country_code(target).then(|| target.to_string());
    }
    if ui.stop.is_some() {
        ui.next = browser.selected_server().map(|s| s.name);
    }
    drop(ui);
    toggle_connection(state, browser);
}

fn toggle_connection(state: &Rc<RefCell<UiState>>, browser: &Rc<ServerBrowser>) {
    let mut ui = state.borrow_mut();
    if ui.stopping {
        return;
    }
    if let Some(stop) = ui.stop.take() {
        ui.stopping = true;
        browser.stopping();
        let _ = stop.send(ui.next.is_some() && !ui.quitting);
        return;
    }
    let (Some(session), Some(server)) = (ui.session.clone(), browser.selected_server()) else {
        return;
    };
    let (stop, cancelled) = tokio::sync::oneshot::channel();
    ui.stop = Some(stop);
    ui.connection_request += 1;
    let request = ui.connection_request;
    let name = server.name.clone();
    let country = server.exit_country.clone();
    let protocol = ui.prefs.tunnel.protocol;
    ui.current = Some(name.clone());
    ui.established = false;
    let started = std::time::Instant::now();
    browser.connecting(&server);
    ui.tray.send_modify(|s| {
        s.failed = false;
        s.connected = false;
        s.status = Some(format!("Cancel connection to {name}"));
    });
    let (connected, events) = async_channel::bounded(1);
    let destination = server.clone();
    let tunnel = crate::vpn::run(
        ui.api.clone(),
        session,
        server,
        ui.prefs.tunnel.clone(),
        cancelled,
        connected,
    );
    let (done, ended) = tokio::sync::oneshot::channel();
    ui.ended = Some(ended);
    let task = crate::runtime().spawn(async move {
        let result = tunnel.await;
        let _ = done.send(());
        result
    });
    drop(ui);
    if !state.borrow().allowed_pick {
        let state = state.clone();
        let browser = browser.clone();
        glib::timeout_add_seconds_local_once(8, move || {
            let ui = state.borrow();
            if ui.connection_request == request && ui.stop.is_some() && !ui.established {
                browser.quick.set_label("Try another server");
                browser.quick.set_sensitive(true);
            }
        });
    }

    let state = state.clone();
    let browser = browser.clone();
    glib::spawn_future_local(async move {
        let mut established = false;
        while let Ok(details) = events.recv().await {
            let mut ui = state.borrow_mut();
            if ui.connection_request == request && ui.stop.is_some() {
                if !established {
                    if ui.count_change {
                        ui.cooldown.arm();
                        ui.count_change = false;
                    }
                    ui.established = true;
                    browser.connected(&destination, protocol);
                    record_attempt(&ui, "success", started);
                    established = true;
                    if valid_country_code(&country) {
                        let recents = &mut ui.recent_locations;
                        recents.retain(|entry| !entry.country.eq_ignore_ascii_case(&country));
                        recents.insert(
                            0,
                            RecentLocation {
                                country: country.to_ascii_uppercase(),
                                city: destination.city().map(str::to_owned),
                            },
                        );
                        recents.truncate(6);
                        let recents = &ui.recent_locations;
                        if let Some(session) = ui.session.as_ref()
                            && let Err(e) = recents_path(session)
                                .and_then(|path| crate::preferences::save_json(&path, recents))
                        {
                            log::warn!("Could not store recents: {e}");
                        }
                        sync_tray_recents(&ui);
                        browser.set_recents(recents);
                    }
                    traffic_updates(&state, &browser, request);
                    notify_background(&browser, "VPN connected", &name);
                }
                browser.set_connection_details(&details);
                ui.tray.send_modify(|s| {
                    s.status = Some(format!("Disconnect from {name}"));
                    s.connected = true;
                });
            }
        }
        let result = crate::joined(task).await;
        let mut ui = state.borrow_mut();
        if ui.connection_request == request {
            if !established {
                record_attempt(
                    &ui,
                    if ui.stopping { "aborted" } else { "failure" },
                    started,
                );
            }
            ui.stop.take();
            ui.stopping = false;
            ui.established = false;
            ui.tray.send_modify(|s| {
                s.status = None;
                s.connected = false;
                s.failed = result.is_err();
            });
            let message = result.err().map(|error| format!("{error:#}"));
            browser.disconnected(message.as_deref());
            if let Some(text) = message.as_ref() {
                notify_background(&browser, "VPN disconnected", text);
            }
            if ui.quitting {
                if let Some(app) = gtk::gio::Application::default() {
                    app.quit();
                }
                return;
            }
            if let Some(target) = ui.next.take() {
                ui.retry = 0;
                let state = state.clone();
                let browser = browser.clone();
                glib::idle_add_local_once(move || {
                    resume_connection(&state, &browser, &target, request)
                });
            } else if message.is_some() && (established || ui.retry > 0) && ui.retry < 5 {
                ui.retry = if established { 1 } else { ui.retry + 1 };
                let delay = 1 << ui.retry;
                browser.message(&format!(
                    "Connection lost. Retrying {name} in {delay} seconds."
                ));
                let state = state.clone();
                let browser = browser.clone();
                glib::timeout_add_seconds_local_once(delay, move || {
                    if state.borrow().connection_request == request && state.borrow().retry != 0 {
                        resume_connection(&state, &browser, &name, request);
                    }
                });
            } else {
                ui.retry = 0;
                ui.count_change = false;
            }
        }
    });
}

fn resume_connection(
    state: &Rc<RefCell<UiState>>,
    browser: &Rc<ServerBrowser>,
    target: &str,
    request: u64,
) {
    let ui = state.borrow();
    if ui.connection_request != request
        || ui.quitting
        || ui.session.is_none()
        || ui.stopping
        || ui.stop.is_some()
    {
        return;
    }
    if !browser.select_destination(target, ui.tier, ui.prefs.tunnel.port_forwarding, None) {
        return;
    }
    drop(ui);
    toggle_connection(state, browser);
}

fn recents_path(session: &Session) -> anyhow::Result<std::path::PathBuf> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let account = URL_SAFE_NO_PAD.encode(openssl::sha::sha256(
        session.username.to_lowercase().as_bytes(),
    ));
    Ok(crate::storage::data_dir()?.join(format!("recents-{account}.json")))
}

fn sync_tray_recents(ui: &UiState) {
    // The same rule as the sidebar: a recent is a destination of the user's choice.
    let codes = if ui.allowed_pick {
        ui.recent_locations
            .iter()
            .map(|entry| entry.country.clone())
            .collect()
    } else {
        Vec::new()
    };
    ui.tray.send_modify(|tray| tray.recents = codes);
}

fn read_recents(session: &Session) -> Vec<RecentLocation> {
    recents_path(session)
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .map(|data| decode_recents(&data))
        .unwrap_or_default()
}

fn decode_recents(data: &[u8]) -> Vec<RecentLocation> {
    let mut seen = std::collections::HashSet::new();
    serde_json::from_slice::<Vec<RecentLocation>>(data)
        .or_else(|_| {
            serde_json::from_slice::<Vec<String>>(data).map(|countries| {
                countries
                    .into_iter()
                    .map(|country| RecentLocation {
                        country,
                        city: None,
                    })
                    .collect()
            })
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| valid_country_code(&entry.country))
        .map(|mut entry| {
            entry.country.make_ascii_uppercase();
            entry
        })
        .filter(|entry| seen.insert(entry.country.clone()))
        .take(6)
        .collect()
}

pub(crate) fn valid_country_code(code: &str) -> bool {
    code.len() == 2 && code.bytes().all(|byte| byte.is_ascii_alphabetic())
}

fn notify_background(browser: &ServerBrowser, title: &str, body: &str) {
    if let Some(window) = browser.page.root().and_downcast::<gtk::Window>()
        && !window.is_active()
        && let Some(app) = window.application()
    {
        let notification = gtk::gio::Notification::new(title);
        notification.set_body(Some(body));
        app.send_notification(Some("vpn-connection"), &notification);
    }
}

fn traffic_updates(state: &Rc<RefCell<UiState>>, browser: &Rc<ServerBrowser>, request: u64) {
    let state = state.clone();
    let browser = browser.clone();
    let since = std::time::Instant::now();
    glib::timeout_add_seconds_local(1, move || {
        let ui = state.borrow();
        if ui.connection_request != request || ui.stop.is_none() {
            return glib::ControlFlow::Break;
        }
        let elapsed = since.elapsed().as_secs();
        if !ui.allowed_pick {
            let remaining = ui.cooldown.remaining();
            browser.quick.set_sensitive(remaining == 0);
            if remaining > 0 {
                browser.quick.set_label(&format!(
                    "Change server ({:02}:{:02})",
                    remaining / 60,
                    remaining % 60
                ));
            } else {
                browser.quick.set_label("Change server");
            }
        }
        let counter = |file| {
            std::fs::read_to_string(format!(
                "/sys/class/net/{}/statistics/{file}",
                crate::vpn::TUNNEL_IFACE
            ))
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()
        };
        browser.set_session_traffic(elapsed, counter("rx_bytes").zip(counter("tx_bytes")));
        glib::ControlFlow::Continue
    });
}

fn request_quit(app: &Application, state: &Rc<RefCell<UiState>>, browser: &Rc<ServerBrowser>) {
    let mut ui = state.borrow_mut();
    if ui.quitting {
        return;
    }
    if ui.stopping {
        ui.quitting = true;
        return;
    }
    if ui.stop.is_some() {
        let app = app.clone();
        let state = state.clone();
        let browser = browser.clone();
        let detail = if ui.prefs.tunnel.kill_switch == KillSwitch::Advanced {
            "The tunnel will close. Advanced kill switch will keep blocking internet traffic."
        } else {
            "The tunnel will close and your usual internet connection will resume."
        };
        gtk::AlertDialog::builder()
            .message("Disconnect and quit?")
            .detail(detail)
            .buttons(["Cancel", "Disconnect and quit"])
            .cancel_button(0)
            .default_button(0)
            .build()
            .choose(
                app.active_window().as_ref(),
                None::<&gtk::gio::Cancellable>,
                move |r| {
                    if r == Ok(1) {
                        let mut ui = state.borrow_mut();
                        ui.quitting = true;
                        if ui.stop.is_some() {
                            drop(ui);
                            toggle_connection(&state, &browser);
                        } else {
                            app.quit();
                        }
                    }
                },
            );
    } else if ui.prefs.tunnel.kill_switch == KillSwitch::Standard {
        ui.quitting = true;
        let ip = ui.api.api_ip;
        let state = state.clone();
        let app = app.clone();
        let task = crate::runtime().spawn(crate::guard::set(KillSwitch::Off, ip));
        glib::spawn_future_local(async move {
            if matches!(task.await, Ok(Ok(()))) {
                app.quit();
            } else {
                state.borrow_mut().quitting = false;
                gtk::AlertDialog::builder()
                    .message("Could not disable the standard kill switch.")
                    .build()
                    .show(app.active_window().as_ref());
            }
        });
    } else {
        app.quit();
    }
}

fn record_attempt(ui: &UiState, outcome: &str, started: std::time::Instant) {
    // The flag comes with every server refresh; no request is needed to check it.
    if !ui.prefs.telemetry || !ui.flags.contains("LinuxTelemetry") {
        return;
    }
    let Some(session) = ui.session.clone() else {
        return;
    };
    let api = ui.api.clone();
    let protocol = ui.prefs.tunnel.protocol;
    let dimensions = serde_json::json!({"outcome":outcome,"protocol":protocol,"user_tier":if ui.tier>0{"paid"}else{"free"},
        "is_smart_protocol":if protocol==crate::preferences::Protocol::ProtunSmart {"true"}else{"false"}});
    let event = serde_json::json!({"MeasurementGroup":"vpn.any.connection","Event":"vpn_connection",
        "Values":{"time_to_connection":started.elapsed().as_millis() as u64},"Dimensions":dimensions});
    crate::runtime().spawn(async move {
        let _ = api.telemetry(&session, event).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result, ensure};
    use std::time::Duration;

    #[test]
    fn change_server_cooldown_uses_account_config_and_resets_after_long_delay() {
        let mut cooldown = ChangeCooldown::default();
        cooldown.configure(&serde_json::json!({"ChangeServerAttemptLimit":2,
            "ChangeServerShortDelayInSeconds":9,"ChangeServerLongDelayInSeconds":90}));
        assert_eq!(cooldown.remaining(), 0);
        for expected in [9, 90, 9] {
            cooldown.arm();
            assert!((expected - 1..=expected).contains(&cooldown.remaining()));
        }
    }

    #[test]
    fn recent_history_loads_legacy_countries_and_saved_cities() {
        let legacy = decode_recents(br#"["gr", "GR", "DE"]"#);
        assert_eq!(
            legacy,
            [
                RecentLocation {
                    country: "GR".into(),
                    city: None
                },
                RecentLocation {
                    country: "DE".into(),
                    city: None
                },
            ]
        );
        let updated = decode_recents(br#"[{"country":"GR","city":"Athens"},{"country":"DE"}]"#);
        assert_eq!(updated[0].city.as_deref(), Some("Athens"));
        assert_eq!(updated[1], legacy[1]);
    }

    fn descendant(
        root: &gtk::Widget,
        matches: &impl Fn(&gtk::Widget) -> bool,
    ) -> Option<gtk::Widget> {
        if matches(root) {
            return Some(root.clone());
        }
        let mut next = root.first_child();
        while let Some(child) = next {
            if let Some(found) = descendant(&child, matches) {
                return Some(found);
            }
            next = child.next_sibling();
        }
        None
    }

    fn setting<T: IsA<gtk::Widget> + glib::types::StaticType>(
        window: &gtk::Window,
        title: &str,
    ) -> Result<T> {
        let label = descendant(window.upcast_ref(), &|w| {
            w.downcast_ref::<Label>()
                .is_some_and(|l| l.text() == title && l.mnemonic_widget().is_some())
        })
        .and_downcast::<Label>()
        .context("Missing settings row")?;
        label
            .mnemonic_widget()
            .and_downcast::<T>()
            .context("Unexpected settings control")
    }

    async fn wait(mut ready: impl FnMut() -> bool) -> Result<()> {
        glib::future_with_timeout(Duration::from_secs(60), async {
            while !ready() {
                glib::timeout_future(Duration::from_millis(100)).await;
            }
        })
        .await?;
        Ok(())
    }

    #[test]
    #[ignore = "requires the private GUI and NetworkManager in tests/network-namespace.sh"]
    fn private_namespace_connect_button() -> Result<()> {
        crate::vpn::require_test_namespace()?;
        gtk::init()?;
        load_css();
        let api = crate::runtime().block_on(ProtonApi::new())?;
        let session = crate::runtime()
            .block_on(Session::load())?
            .context("Sign in first")?;
        let prefs = Preferences::load()?;
        let reopened = std::env::var_os("PVR_TEST_REOPEN").is_some();
        let state = initial_state(api, Some(session), prefs);
        let app = Application::builder()
            .application_id("com.chrisdaggas.protonvpn.test")
            .build();
        app.register(None::<&gtk::gio::Cancellable>)?;
        let browser = build_window(&app, state.clone());
        let target = std::env::var("PROTON_TEST_SERVER")?;
        let manual = std::env::var_os("PVR_TEST_MANUAL").is_some();
        let expected = if manual {
            crate::preferences::Protocol::OpenVpnTcp
        } else {
            crate::preferences::Protocol::WireGuard
        };
        glib::MainContext::default().block_on(async {
            wait(|| browser.refresh.is_sensitive() && state.borrow().tier > 0).await?;
            app.activate_action("preferences", None);
            let settings = state
                .borrow()
                .settings
                .upgrade()
                .context("Settings did not open")?;
            let protocol = setting::<gtk::DropDown>(&settings, "VPN protocol")?;
            let netshield = setting::<gtk::DropDown>(&settings, "NetShield")?;
            let pins = setting::<gtk::Entry>(&settings, "Pinned tray connections")?;
            if reopened {
                ensure!(
                    protocol
                        .selected_item()
                        .and_downcast::<gtk::StringObject>()
                        .is_some_and(
                            |s| s.string() == if manual { "OpenVPN TCP" } else { "WireGuard" }
                        )
                        && netshield.selected() == u32::from(!manual)
                        && pins.text() == "GR",
                    "Saved settings were not restored after restart"
                );
                return Ok(());
            }
            protocol.set_selected(if manual { 0 } else { 2 });
            netshield.set_selected(u32::from(!manual));
            pins.set_text("GR");
            let save = descendant(settings.upcast_ref(), &|w| {
                w.downcast_ref::<Button>()
                    .is_some_and(|b| b.label().as_deref() == Some("Save settings"))
            })
            .and_downcast::<Button>()
            .context("Missing Save settings")?;
            save.emit_clicked();
            wait(|| !settings.is_visible()).await?;
            ensure!(
                state.borrow().prefs.tunnel.protocol == expected,
                "Selected protocol not applied"
            );
            ensure!(
                browser.select_destination(&target, state.borrow().tier, false, None),
                "Server unavailable"
            );
            browser.refresh.emit_clicked();
            wait(|| browser.refresh.is_sensitive()).await?;
            ensure!(
                browser.selected_server().is_some_and(|s| s.name == target),
                "Refresh lost selection"
            );
            ensure!(
                browser.connect.label().as_deref() == Some("Connect")
                    && browser.connect.is_sensitive()
                    && browser.connect.is_mapped(),
                "Connect not available"
            );
            let main = app.active_window().context("Missing main window")?;
            let bounds = browser
                .connect
                .compute_bounds(&main)
                .context("No Connect button bounds")?;
            ensure!(
                bounds.x() >= 0.
                    && bounds.y() >= 0.
                    && bounds.x() + bounds.width() <= main.width() as f32
                    && bounds.y() + bounds.height() <= main.height() as f32,
                "Connect button outside the compact window"
            );
            browser.connect.emit_clicked();
            browser.connect.emit_clicked();
            wait(|| !state.borrow().stopping && state.borrow().stop.is_none()).await?;
            ensure!(
                !std::path::Path::new("/sys/class/net/proton0").exists(),
                "Cancel left an active tunnel"
            );
            browser.connect.emit_clicked();
            wait(|| {
                browser.connect.label().as_deref() == Some("Disconnect")
                    || state.borrow().stop.is_none()
            })
            .await?;
            ensure!(
                state.borrow().established
                    && (manual || browser.info.text().contains("NetShield: malware")),
                "Click did not establish the requested tunnel"
            );
            let first = state.borrow().connection_request;
            let lost = std::process::Command::new("nmcli")
                .args(["connection", "down", &format!("Proton VPN · {target}")])
                .output()?;
            ensure!(lost.status.success(), "Could not simulate tunnel loss");
            wait(|| state.borrow().connection_request > first && state.borrow().established)
                .await?;
            ensure!(
                state.borrow().current.as_ref() == Some(&target),
                "Reconnection changed destination"
            );
            let omit = browser.id_for(&target);
            ensure!(
                browser.select_destination("FASTEST", state.borrow().tier, false, omit.as_deref()),
                "No alternative server"
            );
            let other = browser
                .selected_server()
                .context("No server selected")?
                .name;
            ensure!(other != target && browser.connect.label().as_deref() == Some("Switch server"));
            browser.connect.emit_clicked();
            wait(|| state.borrow().established && state.borrow().current.as_ref() == Some(&other))
                .await?;
            browser.connect.emit_clicked();
            wait(|| browser.connect.label().as_deref() == Some("Connect")).await?;
            ensure!(
                state.borrow().stop.is_none() && !state.borrow().stopping,
                "Disconnect did not finish"
            );
            Ok(())
        })
    }
}
