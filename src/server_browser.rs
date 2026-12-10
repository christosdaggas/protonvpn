//! Signed-in GTK view. Keep the catalog as data; only visible rows need widgets.
use crate::api::{FEATURE_P2P, FEATURE_SECURE_CORE, FEATURE_TOR, LogicalServer};
use crate::connection_map::ConnectionMap;
use crate::preferences::{KillSwitch, SplitMode, TunnelOptions};
use gtk::prelude::*;
use gtk::{Box as GtkBox, Button, Image, Label, Orientation, ToggleButton, gio, glib};
use gtk4 as gtk;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::LazyLock;

// English display names used by proton.vpn.session.servers.country_codes.
static COUNTRIES: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| {
    include_str!("../assets/countries.tsv")
        .lines()
        .filter_map(|s| s.split_once('\t'))
        .collect()
});

fn country(code: &str) -> &str {
    COUNTRIES.get(code).copied().unwrap_or(code)
}

fn flag(code: &str) -> String {
    let code = if code == "UK" { "GB" } else { code };
    if code.len() != 2 || !code.bytes().all(|c| c.is_ascii_uppercase()) {
        return code.to_owned();
    }
    code.bytes()
        .filter_map(|c| char::from_u32(0x1f1e6 + u32::from(c - b'A')))
        .collect()
}

fn server_location(server: &LogicalServer) -> String {
    let exit = country(&server.exit_country);
    match (server.city(), exit) {
        (None, "") => server.name.clone(),
        (None, exit) => exit.to_owned(),
        (Some(city), exit) if exit.is_empty() || city == exit => city.to_owned(),
        (Some(city), exit) => format!("{city}, {exit}"),
    }
}

#[derive(Clone, Default, PartialEq, Debug)]
enum Place {
    #[default]
    Countries,
    Country(String),
    City(String, String),
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Free,
    Feature(i64),
}

const FILTERS: [(&str, Filter); 5] = [
    ("All servers", Filter::All),
    ("Free", Filter::Free),
    ("Secure Core", Filter::Feature(FEATURE_SECURE_CORE)),
    ("P2P", Filter::Feature(FEATURE_P2P)),
    ("Tor", Filter::Feature(FEATURE_TOR)),
];

impl Filter {
    fn includes(self, server: &LogicalServer) -> bool {
        match self {
            Self::All => true,
            Self::Free => server.tier == 0,
            Self::Feature(bit) => server.has(bit),
        }
    }
}

#[derive(Clone)]
enum Destination {
    Heading,
    Browse(Place),
    Recent(String),
    Server(usize),
}

struct Row {
    target: Destination,
    flag: String,
    title: String,
    detail: String,
}

impl Row {
    fn heading(title: &str) -> Self {
        Self {
            target: Destination::Heading,
            title: title.into(),
            flag: String::new(),
            detail: String::new(),
        }
    }

    fn server(index: usize, server: &LogicalServer) -> Self {
        Self {
            target: Destination::Server(index),
            flag: flag(&server.exit_country),
            title: server.name.clone(),
            detail: format!("{} · {}", server.location(), server_detail(server)),
        }
    }
}

#[derive(Default)]
struct LocationGroup<'a> {
    servers: usize,
    cities: BTreeSet<&'a str>,
}

impl<'a> LocationGroup<'a> {
    fn add(&mut self, server: &'a LogicalServer) {
        self.servers += 1;
        if let Some(city) = server.city() {
            self.cities.insert(city);
        }
    }

    fn detail(&self) -> String {
        match self.cities.len() {
            0 => count(self.servers, "server"),
            1 | 2 => self.cities.iter().copied().collect::<Vec<_>>().join(" · "),
            cities => format!("{cities} cities"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecentLocation {
    pub country: String,
    #[serde(default)]
    pub city: Option<String>,
}

#[derive(Default)]
struct Catalog {
    servers: Vec<LogicalServer>,
    pins: Vec<String>,
    recent_locations: Vec<RecentLocation>,
    place: Place,
    selected_id: Option<String>,
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn server_plan(s: &LogicalServer) -> &str {
    if s.tier == 0 { "Free" } else { "Plus" }
}

fn server_detail(s: &LogicalServer) -> String {
    let mut parts = vec![server_plan(s).to_owned()];
    if s.has(FEATURE_SECURE_CORE) {
        parts.push(format!("Secure Core via {}", country(&s.entry_country)));
    }
    if s.has(FEATURE_P2P) {
        parts.push("P2P".into());
    }
    if s.has(FEATURE_TOR) {
        parts.push("Tor".into());
    }
    if let Some(load) = s.load {
        parts.push(format!("{load}% load"));
    }
    parts.join(" · ")
}

impl Catalog {
    fn is_favorite(&self, name: &str) -> bool {
        self.pins.iter().any(|pin| pin.eq_ignore_ascii_case(name))
    }

    fn favorites(&self, filter: Filter) -> Vec<Row> {
        let mut seen = BTreeSet::new();
        self.pins
            .iter()
            .filter_map(|pin| {
                self.servers.iter().enumerate().find(|(_, server)| {
                    server.name.eq_ignore_ascii_case(pin) && filter.includes(server)
                })
            })
            .filter(|(index, _)| seen.insert(*index))
            .map(|(index, server)| Row::server(index, server))
            .collect()
    }

    fn recent_row(&self, location: &RecentLocation) -> Row {
        let code = &location.country;
        let detail = location.city.clone().unwrap_or_else(|| {
            let mut group = LocationGroup::default();
            for server in self.servers.iter().filter(|s| s.exit_country == *code) {
                group.add(server);
            }
            if group.cities.is_empty() {
                "City unavailable".to_owned()
            } else {
                group.detail()
            }
        });
        Row {
            target: Destination::Recent(code.clone()),
            flag: flag(code),
            title: country(code).to_owned(),
            detail,
        }
    }

    fn destination(
        &self,
        target: &str,
        tier: i64,
        p2p: bool,
        omit: Option<&str>,
    ) -> Option<&LogicalServer> {
        let eligible = self.servers.iter().filter(|s| {
            s.status != Some(0)
                && s.tier <= tier
                && (!p2p || s.has(FEATURE_P2P))
                && Some(s.id.as_str()) != omit
        });
        if target.contains('#') {
            return eligible
                .into_iter()
                .find(|s| s.name.eq_ignore_ascii_case(target));
        }
        let scope = target.strip_prefix("RANDOM:").unwrap_or(target);
        let candidates = eligible.filter(|s| {
            !s.has(FEATURE_SECURE_CORE | FEATURE_TOR)
                && (scope == "FASTEST"
                    || scope == "RANDOM"
                    || s.exit_country.eq_ignore_ascii_case(scope))
        });
        if target == "RANDOM" || target.starts_with("RANDOM:") {
            use rand::seq::IteratorRandom;
            candidates
                .choose(&mut rand::rng())
                .or_else(|| omit.and_then(|_| self.destination(target, tier, p2p, None)))
        } else {
            candidates.min_by(|a, b| {
                a.score
                    .unwrap_or(f64::MAX)
                    .total_cmp(&b.score.unwrap_or(f64::MAX))
                    .then_with(|| a.load.unwrap_or(101).cmp(&b.load.unwrap_or(101)))
            })
        }
    }

    fn rows(&self, query: &str, filter: Filter) -> Vec<Row> {
        let query = query.trim().to_lowercase();
        let mut groups = BTreeMap::<_, LocationGroup<'_>>::new();
        let mut rows = Vec::new();
        if query.is_empty() && self.place == Place::Countries {
            let favorites = self.favorites(filter);
            if !favorites.is_empty() {
                rows.push(Row::heading("Favorites"));
                rows.extend(favorites);
            }
            if !self.recent_locations.is_empty() {
                rows.push(Row::heading("Recent"));
                rows.extend(
                    self.recent_locations
                        .iter()
                        .map(|location| self.recent_row(location)),
                );
            }
        }
        for (index, s) in self.servers.iter().enumerate() {
            if !filter.includes(s) {
                continue;
            }
            if query.is_empty() {
                match &self.place {
                    Place::Countries => {
                        groups
                            .entry((country(&s.exit_country), s.exit_country.as_str()))
                            .or_default()
                            .add(s);
                        continue;
                    }
                    Place::Country(code) => {
                        if code == &s.exit_country {
                            groups
                                .entry((s.location(), code.as_str()))
                                .or_default()
                                .servers += 1;
                        }
                        continue;
                    }
                    Place::City(code, city) if code != &s.exit_country || city != s.location() => {
                        continue;
                    }
                    Place::City(_, _) => {}
                }
            } else if ![
                s.name.as_str(),
                s.location(),
                s.exit_country.as_str(),
                country(&s.exit_country),
                s.state.as_deref().unwrap_or(""),
            ]
            .iter()
            .any(|text| text.to_lowercase().contains(&query))
            {
                continue;
            }
            rows.push(Row::server(index, s));
        }
        if !rows.is_empty()
            && query.is_empty()
            && self.place == Place::Countries
            && !groups.is_empty()
        {
            rows.push(Row::heading("Countries"));
        }
        rows.extend(groups.into_iter().map(|((name, code), group)| {
            let place = if self.place == Place::Countries {
                Place::Country(code.to_owned())
            } else {
                Place::City(code.to_owned(), name.to_owned())
            };
            Row {
                target: Destination::Browse(place),
                title: name.to_owned(),
                flag: flag(code),
                detail: group.detail(),
            }
        }));
        rows
    }
}

pub struct ServerBrowser {
    pub page: adw::OverlaySplitView,
    pub search: gtk::SearchEntry,
    pub refresh: Button,
    pub connect: Button,
    pub quick: Button,
    pub info: Label,
    pub country_connect: Button,
    pub survey: Button,
    cards: GtkBox,
    intro: GtkBox,
    map: ConnectionMap,
    connection_status: Label,
    session_state: Label,
    session_note: Label,
    session_flag: Label,
    session_location: Label,
    session_server: Label,
    server_ip: Label,
    protocol: Label,
    duration: Label,
    transferred: Label,
    status_icon: Image,
    connection_message: Label,
    connection_busy: Cell<bool>,
    active_server: RefCell<Option<LogicalServer>>,
    back: Button,
    catalog_navigation: GtkBox,
    heading: Label,
    filter: Cell<Filter>,
    all_filter: ToggleButton,
    spinner: gtk::Spinner,
    notice: Label,
    empty: Label,
    model: gio::ListStore,
    selected_position: Cell<Option<u32>>,
    selected_name: Label,
    selected_location: Label,
    selected_detail: Label,
    destination_card: GtkBox,
    netshield: Label,
    split_tunneling: Label,
    data: RefCell<Catalog>,
}

fn label(text: &str, class: &str) -> Label {
    let label = Label::new(Some(text));
    label.set_xalign(0.0);
    label.add_css_class(class);
    label
}

fn row_widget(row: &Row, connected: bool) -> GtkBox {
    let line = GtkBox::new(Orientation::Horizontal, 10);
    line.append(&label(&row.flag, "flag"));
    let name = label(&row.title, "server-name");
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let detail = label(&row.detail, "server-detail");
    detail.set_ellipsize(gtk::pango::EllipsizeMode::End);
    if matches!(
        row.target,
        Destination::Browse(Place::Country(_)) | Destination::Recent(_)
    ) {
        detail.set_wrap(true);
        detail.set_lines(2);
    }
    let text = GtkBox::new(Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(&name);
    if !row.detail.is_empty() {
        text.append(&detail);
    }
    line.append(&text);
    if connected {
        line.append(&label("● Connected", "active-location"));
    }
    if matches!(row.target, Destination::Browse(_) | Destination::Recent(_)) {
        let indicator = Image::from_icon_name("go-next-symbolic");
        indicator.set_pixel_size(16);
        indicator.add_css_class("row-indicator");
        line.append(&indicator);
    }
    line
}

fn session_metric(grid: &gtk::Grid, heading: &str, column: i32, row: i32) -> Label {
    let cell = GtkBox::new(Orientation::Vertical, 3);
    cell.append(&label(heading, "metric-label"));
    let value = label("—", "metric-value");
    value.set_wrap(true);
    value.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    value.set_max_width_chars(15);
    cell.append(&value);
    grid.attach(&cell, column, row, 1, 1);
    value
}

fn protection_row(panel: &GtkBox, icon: &str, title: &str, text: &str) -> Label {
    let row = GtkBox::new(Orientation::Horizontal, 10);
    row.add_css_class("protection-row");
    let icon = Image::from_icon_name(icon);
    icon.set_valign(gtk::Align::Center);
    icon.add_css_class("protection-icon");
    row.append(&icon);
    let detail = GtkBox::new(Orientation::Vertical, 2);
    detail.append(&label(title, "setting-name"));
    let value = label(text, "connection-detail");
    value.set_wrap(true);
    detail.append(&value);
    row.append(&detail);
    panel.append(&row);
    value
}

impl ServerBrowser {
    pub fn new() -> Rc<Self> {
        let page = adw::OverlaySplitView::builder()
            // Wide enough for the five filter chips and their spacing on one line.
            .min_sidebar_width(336.0)
            .max_sidebar_width(360.0)
            .sidebar_width_fraction(0.28)
            .build();
        let sidebar = GtkBox::new(Orientation::Vertical, 8);
        sidebar.add_css_class("catalog-card");
        let sidebar_toolbar = adw::ToolbarView::new();
        sidebar_toolbar.add_css_class("catalog-pane");
        sidebar_toolbar.set_content(Some(&sidebar));
        page.set_sidebar(Some(&sidebar_toolbar));

        let catalog_navigation = GtkBox::new(Orientation::Horizontal, 8);
        let back = Button::from_icon_name("go-previous-symbolic");
        back.add_css_class("flat");
        back.set_tooltip_text(Some("Back to locations"));
        catalog_navigation.append(&back);
        let heading = label("", "section-title");
        heading.set_hexpand(true);
        heading.set_ellipsize(gtk::pango::EllipsizeMode::End);
        catalog_navigation.append(&heading);
        let spinner = gtk::Spinner::new();
        let refresh_content = gtk::Stack::new();
        refresh_content.add_named(
            &Image::from_icon_name("view-refresh-symbolic"),
            Some("refresh"),
        );
        refresh_content.add_named(&spinner, Some("loading"));
        let refresh = Button::builder()
            .child(&refresh_content)
            .css_classes(["flat", "image-button"])
            .tooltip_text("Refresh servers")
            .build();
        refresh.update_property(&[gtk::accessible::Property::Label("Refresh servers")]);
        spinner.connect_spinning_notify({
            let refresh_content = refresh_content.downgrade();
            move |spinner| {
                if let Some(content) = refresh_content.upgrade() {
                    content.set_visible_child_name(if spinner.is_spinning() {
                        "loading"
                    } else {
                        "refresh"
                    });
                }
            }
        });

        let search_row = GtkBox::new(Orientation::Horizontal, 6);
        search_row.set_hexpand(true);
        search_row.set_valign(gtk::Align::Center);
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Country, city, or server")
            .hexpand(true)
            .build();
        search.update_property(&[gtk::accessible::Property::Label("Search locations")]);
        search_row.append(&search);
        search_row.append(&refresh);
        let sidebar_header = gtk::WindowHandle::builder()
            .child(&search_row)
            .css_classes(["locations-header"])
            .build();
        sidebar_toolbar.add_top_bar(&sidebar_header);

        let filter_bar = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .row_spacing(6)
            .column_spacing(8)
            .max_children_per_line(FILTERS.len() as u32)
            .halign(gtk::Align::Start)
            .build();
        filter_bar.update_property(&[gtk::accessible::Property::Label("Filter servers")]);
        let all_filter = ToggleButton::with_label(FILTERS[0].0);
        all_filter.set_active(true);
        let filters = FILTERS.map(|(name, filter)| {
            let button = if filter == Filter::All {
                all_filter.clone()
            } else {
                let button = ToggleButton::with_label(name);
                button.set_group(Some(&all_filter));
                button
            };
            button.add_css_class("chip");
            button.set_halign(gtk::Align::Start);
            filter_bar.insert(&button, -1);
            (button, filter)
        });
        sidebar.append(&filter_bar);
        sidebar.append(&catalog_navigation);
        let country_connect = Button::new();
        sidebar.append(&country_connect);
        let notice = label("", "catalog-notice");
        notice.set_wrap(true);
        sidebar.append(&notice);
        let empty = label("", "subtitle");
        empty.set_wrap(true);
        sidebar.append(&empty);

        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        let factory = gtk::SignalListItemFactory::new();
        let list = gtk::ListView::new(
            Some(gtk::NoSelection::new(Some(model.clone()))),
            Some(factory.clone()),
        );
        list.add_css_class("catalog-list");
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .min_content_height(80)
            .child(&list)
            .build();
        // Styled to reach the pane's edge, with the gutter inside the list.
        scroll.add_css_class("catalog-scroll");
        sidebar.append(&scroll);

        let dashboard = GtkBox::new(Orientation::Vertical, 12);
        dashboard.add_css_class("dashboard");
        let intro = GtkBox::new(Orientation::Horizontal, 10);
        intro.add_css_class("dashboard-intro");
        let overview_heading = GtkBox::new(Orientation::Vertical, 3);
        overview_heading.set_hexpand(true);
        let title = label("Connection overview", "dashboard-title");
        title.set_wrap(true);
        overview_heading.append(&title);
        let subtitle = label(
            "See where you’re connected and what’s protecting your traffic.",
            "subtitle",
        );
        subtitle.set_wrap(true);
        overview_heading.append(&subtitle);
        intro.append(&overview_heading);
        let quick = Button::with_label("Quick connect");
        quick.add_css_class("dashboard-action");
        quick.set_halign(gtk::Align::Start);
        quick.set_valign(gtk::Align::Center);
        intro.append(&quick);
        dashboard.append(&intro);

        let map = ConnectionMap::new();
        dashboard.append(&map.widget);
        let cards = GtkBox::new(Orientation::Horizontal, 12);
        cards.set_homogeneous(true);

        let status_card = GtkBox::new(Orientation::Vertical, 8);
        status_card.add_css_class("dashboard-card");
        status_card.add_css_class("session-card");
        let session_header = GtkBox::new(Orientation::Horizontal, 8);
        let session_heading = label("VPN SESSION", "eyebrow");
        session_heading.set_hexpand(true);
        session_header.append(&session_heading);
        let session_state = label("● Offline", "session-state");
        session_header.append(&session_state);
        status_card.append(&session_header);

        let status = GtkBox::new(Orientation::Horizontal, 10);
        let status_icon = Image::from_icon_name("changes-allow-symbolic");
        status_icon.set_pixel_size(16);
        status_icon.add_css_class("status-icon");
        status.append(&status_icon);
        let connection_status = label("Disconnected", "status-title");
        connection_status.set_hexpand(true);
        connection_status.set_wrap(true);
        status.append(&connection_status);
        status_card.append(&status);

        let session_note = label("Choose a location or use Quick connect.", "subtitle");
        session_note.set_wrap(true);
        status_card.append(&session_note);

        let session_tile = GtkBox::new(Orientation::Horizontal, 10);
        session_tile.add_css_class("destination-card");
        let session_flag = label("", "flag");
        session_tile.append(&session_flag);
        let session_text = GtkBox::new(Orientation::Vertical, 2);
        let session_location = label("", "setting-name");
        session_location.set_wrap(true);
        session_location.set_max_width_chars(23);
        session_text.append(&session_location);
        let session_server = label("", "session-server");
        session_server.set_wrap(true);
        session_server.set_max_width_chars(23);
        session_text.append(&session_server);
        session_tile.append(&session_text);
        status_card.append(&session_tile);

        let stats = gtk::Grid::builder()
            .column_spacing(12)
            .row_spacing(6)
            .column_homogeneous(true)
            .build();
        stats.add_css_class("session-metrics");
        let server_ip = session_metric(&stats, "Server IP", 0, 0);
        server_ip.set_selectable(true);
        let protocol = session_metric(&stats, "Protocol", 1, 0);
        let duration = session_metric(&stats, "Session time", 0, 1);
        let transferred = session_metric(&stats, "Data transferred", 1, 1);
        status_card.append(&stats);

        let info = label("", "connection-detail");
        info.set_wrap(true);
        info.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        info.set_max_width_chars(32);
        info.set_selectable(true);
        info.set_visible(false);
        info.connect_label_notify(|label| label.set_visible(!label.text().is_empty()));
        status_card.append(&info);
        let destination_card = GtkBox::new(Orientation::Vertical, 4);
        destination_card.add_css_class("destination-card");
        let selected_name = label("", "setting-name");
        let selected_location = label("", "connection-detail");
        let selected_detail = label("", "connection-detail");
        for field in [&selected_name, &selected_location, &selected_detail] {
            field.set_wrap(true);
            field.set_max_width_chars(32);
            destination_card.append(field);
        }
        status_card.append(&destination_card);
        let connection_message = label("", "error-text");
        connection_message.set_wrap(true);
        connection_message.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        connection_message.set_max_width_chars(32);
        status_card.append(&connection_message);
        let connect = Button::with_label("Connect");
        connect.add_css_class("primary");
        status_card.append(&connect);
        cards.append(&status_card);

        let protection = GtkBox::new(Orientation::Vertical, 3);
        protection.add_css_class("dashboard-card");
        let protection_header = GtkBox::new(Orientation::Horizontal, 6);
        let protection_intro = GtkBox::new(Orientation::Vertical, 3);
        protection_intro.set_hexpand(true);
        protection_intro.append(&label("Protection", "section-title"));
        let protection_note = label("Your privacy settings at a glance.", "subtitle");
        protection_note.set_wrap(true);
        protection_intro.append(&protection_note);
        protection_header.append(&protection_intro);
        let manage = Button::with_label("Manage →");
        manage.add_css_class("dashboard-action");
        manage.set_valign(gtk::Align::Center);
        manage.set_action_name(Some("app.preferences"));
        protection_header.append(&manage);
        protection.append(&protection_header);
        let netshield = protection_row(&protection, "security-high-symbolic", "NetShield", "Off");
        let guard = protection_row(
            &protection,
            "changes-prevent-symbolic",
            "Kill switch",
            "Checking status…",
        );
        let split_tunneling = protection_row(
            &protection,
            "network-wired-symbolic",
            "Split tunneling",
            "Off",
        );
        cards.append(&protection);
        dashboard.append(&cards);
        let weak = guard.downgrade();
        glib::spawn_future_local(async move {
            while weak.upgrade().is_some() {
                if weak.upgrade().is_some_and(|label| label.is_mapped()) {
                    let result = crate::runtime().spawn(crate::guard::active_mode()).await;
                    let Some(label) = weak.upgrade() else { break };
                    label.set_text(match result {
                        Ok(Ok(KillSwitch::Off)) => "Off",
                        Ok(Ok(KillSwitch::Standard)) => "Standard · active",
                        Ok(Ok(KillSwitch::Advanced)) => "Advanced · active",
                        _ => "Status unavailable",
                    });
                }
                glib::timeout_future_seconds(5).await;
            }
        });
        let survey = Button::builder()
            .label("Proton VPN feedback…")
            .halign(gtk::Align::Start)
            .visible(false)
            .build();
        dashboard.append(&survey);
        let clamp = adw::Clamp::builder()
            .maximum_size(928)
            .tightening_threshold(860)
            .child(&dashboard)
            .build();
        let content = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();
        page.set_content(Some(&content));

        let browser = Rc::new(Self {
            page,
            search,
            refresh,
            connect,
            quick,
            info,
            country_connect,
            survey,
            cards,
            intro,
            map,
            connection_status,
            session_state,
            session_note,
            session_flag,
            session_location,
            session_server,
            server_ip,
            protocol,
            duration,
            transferred,
            status_icon,
            connection_message,
            connection_busy: Cell::new(false),
            active_server: Default::default(),
            back,
            catalog_navigation,
            heading,
            filter: Cell::new(Filter::All),
            all_filter,
            spinner,
            notice,
            empty,
            model,
            selected_position: Cell::new(None),
            selected_name,
            selected_location,
            selected_detail,
            destination_card,
            netshield,
            split_tunneling,
            data: RefCell::default(),
        });
        factory.connect_bind({
            let browser = Rc::downgrade(&browser);
            move |_, item| {
                let Some(browser) = browser.upgrade() else {
                    return;
                };
                let item = item.downcast_ref::<gtk::ListItem>().unwrap();
                let object = item
                    .item()
                    .unwrap()
                    .downcast::<glib::BoxedAnyObject>()
                    .unwrap();
                let row = object.borrow::<Row>();
                let heading = matches!(row.target, Destination::Heading);
                item.set_activatable(!heading);
                if heading {
                    let heading = Label::builder()
                        .label(&row.title)
                        .xalign(0.0)
                        .accessible_role(gtk::AccessibleRole::Heading)
                        .build();
                    heading.add_css_class("catalog-section-title");
                    item.set_child(Some(&heading));
                    return;
                }
                let data = browser.data.borrow();
                let selected = match row.target {
                    Destination::Server(i) => {
                        data.selected_id.as_ref() == Some(&data.servers[i].id)
                    }
                    _ => false,
                };
                let connected = browser
                    .active_server
                    .borrow()
                    .as_ref()
                    .is_some_and(|active| match &row.target {
                        Destination::Browse(Place::Country(code)) | Destination::Recent(code) => {
                            code == &active.exit_country
                        }
                        Destination::Browse(Place::City(code, city)) => {
                            code == &active.exit_country && city == active.location()
                        }
                        Destination::Server(i) => data.servers[*i].id == active.id,
                        _ => false,
                    });
                let button = Button::new();
                button.add_css_class("catalog-row-button");
                button.set_hexpand(true);
                button.set_child(Some(&row_widget(&row, connected)));
                let is_server = matches!(row.target, Destination::Server(_));
                let action = match &row.target {
                    Destination::Server(_) => "Select",
                    Destination::Recent(code) if browser.can_connect_recent(code) => "Connect to",
                    _ => "Browse",
                };
                let name = format!("{action} {}", row.title);
                let description = if connected {
                    format!("Connected · {}", row.detail)
                } else if selected {
                    format!("Selected · {}", row.detail)
                } else {
                    row.detail.clone()
                };
                let tooltip = if matches!(row.target, Destination::Recent(_)) {
                    format!("{name} · {}", row.detail)
                } else {
                    format!("{} · {}", row.title, row.detail)
                };
                button.set_tooltip_text(Some(&tooltip));
                button.update_property(&[
                    gtk::accessible::Property::Label(&name),
                    gtk::accessible::Property::Description(&description),
                ]);
                let browser = Rc::downgrade(&browser);
                let bound_item = item.downgrade();
                button.connect_clicked(move |_| {
                    if let (Some(browser), Some(item)) = (browser.upgrade(), bound_item.upgrade()) {
                        browser.activate(item.position());
                    }
                });
                let line = GtkBox::new(Orientation::Horizontal, 2);
                line.add_css_class("location-row");
                if selected {
                    line.add_css_class("chosen");
                }
                line.append(&button);
                if is_server {
                    let starred = data.is_favorite(&row.title);
                    let (icon, action) = if starred {
                        ("starred-symbolic", "Remove from favorites")
                    } else {
                        ("non-starred-symbolic", "Add to favorites")
                    };
                    let star = Button::from_icon_name(icon);
                    star.add_css_class("favorite-star");
                    if starred {
                        star.add_css_class("starred");
                    }
                    star.set_valign(gtk::Align::Center);
                    star.set_margin_end(4);
                    star.set_tooltip_text(Some(action));
                    star.update_property(&[gtk::accessible::Property::Label(&format!(
                        "{action}: {}",
                        row.title
                    ))]);
                    star.set_action_name(Some("win.toggle-server-favorite"));
                    star.set_action_target_value(Some(&row.title.to_variant()));
                    line.append(&star);
                }
                item.set_child(Some(&line));
            }
        });
        list.connect_activate({
            let browser = Rc::downgrade(&browser);
            move |_, pos| {
                if let Some(browser) = browser.upgrade() {
                    browser.activate(pos);
                }
            }
        });
        browser.search.connect_search_changed({
            let browser = Rc::downgrade(&browser);
            move |_| {
                if let Some(browser) = browser.upgrade() {
                    browser.render();
                }
            }
        });
        for (button, filter) in filters {
            let browser = Rc::downgrade(&browser);
            button.connect_toggled(move |button| {
                if button.is_active()
                    && let Some(browser) = browser.upgrade()
                {
                    browser.filter.set(filter);
                    browser.render();
                }
            });
        }
        browser.back.connect_clicked({
            let browser = Rc::downgrade(&browser);
            move |_| {
                if let Some(browser) = browser.upgrade() {
                    if !browser.search.text().trim().is_empty() {
                        browser.search.set_text("");
                    } else {
                        let mut data = browser.data.borrow_mut();
                        data.place = match &data.place {
                            Place::City(code, _) => Place::Country(code.clone()),
                            _ => Place::Countries,
                        };
                    }
                    browser.render();
                }
            }
        });
        browser.reset();
        browser
    }

    pub fn add_breakpoints(&self, window: &adw::ApplicationWindow) {
        use adw::prelude::AdwApplicationWindowExt;
        // The last matching breakpoint wins.
        for (limit, stacked) in [("max-width: 940sp", false), ("max-width: 680sp", true)] {
            let condition =
                adw::BreakpointCondition::parse(limit).expect("valid viewport condition");
            let breakpoint = adw::Breakpoint::new(condition);
            breakpoint.add_setter(&self.page, "collapsed", Some(&true.to_value()));
            if stacked {
                for row in [&self.cards, &self.intro] {
                    breakpoint.add_setter(
                        row,
                        "orientation",
                        Some(&Orientation::Vertical.to_value()),
                    );
                }
                breakpoint.add_setter(&self.map.widget, "height-request", Some(&250.to_value()));
                breakpoint.add_setter(&self.cards, "homogeneous", Some(&false.to_value()));
            }
            breakpoint.add_setter(&self.page, "show-sidebar", Some(&false.to_value()));
            window.add_breakpoint(breakpoint);
        }
    }

    pub fn focus_search(&self) {
        self.page.set_show_sidebar(true);
        self.search.grab_focus();
    }

    pub fn set_protection(&self, options: &TunnelOptions) {
        self.netshield.set_text(match options.netshield {
            1 => "Configured to block malware",
            2 => "Configured to block ads, trackers and malware",
            _ => "Off",
        });
        self.split_tunneling.set_text(match options.split.mode {
            SplitMode::Off => "Off",
            SplitMode::Include => "Only selected apps and IP ranges use the VPN",
            SplitMode::Exclude => "Selected apps and IP ranges bypass the VPN",
        });
    }

    pub fn set_pins(&self, pins: &[String]) {
        self.data.borrow_mut().pins = pins.to_vec();
        self.render();
    }

    fn can_connect_recent(&self, code: &str) -> bool {
        self.country_connect.is_sensitive()
            && self
                .active_server
                .borrow()
                .as_ref()
                .is_none_or(|server| server.exit_country != code)
    }

    fn activate(&self, position: u32) {
        let Some(object) = self
            .model
            .item(position)
            .and_downcast::<glib::BoxedAnyObject>()
        else {
            return;
        };
        let target = object.borrow::<Row>().target.clone();
        match target {
            Destination::Heading => {}
            Destination::Recent(code) if self.can_connect_recent(&code) => {
                let _ = self
                    .page
                    .activate_action("app.connect-country", Some(&code.to_variant()));
            }
            Destination::Recent(code) => {
                self.data.borrow_mut().place = Place::Country(code);
                self.render();
            }
            Destination::Browse(place) => {
                self.data.borrow_mut().place = place;
                self.render();
            }
            Destination::Server(i) => {
                self.connection_message.set_visible(false);
                {
                    let mut data = self.data.borrow_mut();
                    data.selected_id = Some(data.servers[i].id.clone());
                    self.show_selection(Some(&data.servers[i]));
                }
                if let Some(previous) = self.selected_position.replace(Some(position))
                    && previous != position
                {
                    self.model.items_changed(previous, 1, 1);
                }
                self.model.items_changed(position, 1, 1);
                if self.page.is_collapsed() {
                    self.page.set_show_sidebar(false);
                    self.connect.grab_focus();
                }
            }
        }
    }

    fn render(&self) {
        let query = self.search.text();
        let data = self.data.borrow();
        let filter = self.filter.get();
        let rows = data.rows(&query, filter);
        self.selected_position.set(
            rows.iter()
                .position(|row| match row.target {
                    Destination::Server(i) => {
                        Some(&data.servers[i].id) == data.selected_id.as_ref()
                    }
                    _ => false,
                })
                .map(|i| i as u32),
        );
        let searching = !query.trim().is_empty();
        let title = match &data.place {
            _ if searching => "Search results",
            Place::Countries => "",
            Place::Country(code) => country(code),
            Place::City(_, city) => city,
        };
        self.heading.set_text(title);
        self.catalog_navigation.set_visible(!title.is_empty());
        self.country_connect
            .set_visible(!searching && matches!(data.place, Place::Country(_)));
        if let Place::Country(code) = &data.place {
            self.country_connect.set_label("Connect to fastest here");
            self.country_connect.set_tooltip_text(Some(&format!(
                "Connect to the fastest server in {}",
                country(code)
            )));
        }
        self.empty.set_text(if searching || filter != Filter::All {
            "No matching servers. Try another search or filter."
        } else {
            "No servers here. Refresh the list or choose another location."
        });
        self.empty.set_visible(
            rows.is_empty() && (!data.servers.is_empty() || !self.notice.is_visible()),
        );
        let selected = data
            .selected_id
            .as_ref()
            .and_then(|id| data.servers.iter().find(|s| s.id == *id));
        self.show_selection(selected);
        drop(data);
        let rows: Vec<_> = rows.into_iter().map(glib::BoxedAnyObject::new).collect();
        self.model.splice(0, self.model.n_items(), &rows);
    }

    fn show_selection(&self, selected: Option<&LogicalServer>) {
        let active = self.active_server.borrow();
        if !self.connection_busy.get() {
            self.set_session_destination(selected);
            self.connect.set_sensitive(selected.is_some());
            if selected.is_some() {
                self.quick.remove_css_class("primary");
            } else {
                self.quick.add_css_class("primary");
            }
        } else if let Some(active) = active.as_ref() {
            self.connect
                .set_label(if selected.is_some_and(|s| s.id != active.id) {
                    "Switch server"
                } else {
                    "Disconnect"
                });
        }
        let switching = selected
            .zip(active.as_ref())
            .filter(|(next, current)| next.id != current.id);
        if let Some((s, _)) = switching {
            self.selected_name
                .set_text(&format!("{}  {}", flag(&s.exit_country), s.name));
            self.selected_location.set_text(&server_location(s));
            self.selected_detail.set_text(&server_detail(s));
        }
        self.destination_card.set_visible(switching.is_some());
    }

    fn set_session_destination(&self, server: Option<&LogicalServer>) {
        if let Some(server) = server {
            self.session_flag.set_text(&flag(&server.exit_country));
            self.session_location.set_text(&server_location(server));
            self.session_server
                .set_text(&format!("{} · {}", server.name, server_plan(server)));
            self.session_server
                .set_tooltip_text(Some(&server_detail(server)));
        } else {
            self.session_flag.set_text("");
            self.session_location.set_text("No server selected");
            self.session_server.set_text("Ready to connect");
            self.session_server.set_tooltip_text(None);
        }
        self.session_flag.set_visible(server.is_some());
    }

    pub fn selected_server(&self) -> Option<LogicalServer> {
        let data = self.data.borrow();
        let id = data.selected_id.as_ref()?;
        data.servers.iter().find(|s| s.id == *id).cloned()
    }

    pub fn id_for(&self, name: &str) -> Option<String> {
        self.data
            .borrow()
            .servers
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.id.clone())
    }

    pub fn current_country(&self) -> Option<String> {
        match &self.data.borrow().place {
            Place::Country(code) => Some(code.clone()),
            _ => None,
        }
    }

    pub fn set_recents(&self, locations: &[RecentLocation]) {
        let recents = &locations[..locations.len().min(2)];
        let mut data = self.data.borrow_mut();
        if data.recent_locations != recents {
            data.recent_locations = recents.to_vec();
            drop(data);
            self.render();
        }
    }

    pub fn select_destination(
        &self,
        target: &str,
        tier: i64,
        p2p: bool,
        omit: Option<&str>,
    ) -> bool {
        let id = self
            .data
            .borrow()
            .destination(target, tier, p2p, omit)
            .map(|s| s.id.clone());
        if let Some(id) = id {
            self.data.borrow_mut().selected_id = Some(id);
            self.render();
            return true;
        }
        self.message(&format!(
            "No available server for {target} with the current plan and filters."
        ));
        false
    }

    pub fn message(&self, text: &str) {
        self.connection_message.set_text(text);
        self.connection_message.set_visible(!text.is_empty());
    }

    pub fn set_connection_details(&self, details: &str) {
        let mut extra = Vec::new();
        let mut ip = "—";
        for field in details.split("  ·  ").filter(|field| !field.is_empty()) {
            if let Some(address) = field.strip_prefix(crate::vpn::SERVER_IP_DETAIL) {
                ip = address;
            } else {
                extra.push(field);
            }
        }
        self.server_ip.set_text(ip);
        self.info.set_text(&extra.join(" · "));
    }

    pub fn set_session_traffic(&self, elapsed: u64, bytes: Option<(u64, u64)>) {
        self.duration.set_text(&format!(
            "{:02}:{:02}:{:02}",
            elapsed / 3600,
            elapsed / 60 % 60,
            elapsed % 60
        ));
        if let Some((received, sent)) = bytes {
            self.transferred
                .set_text(&glib::format_size(received.saturating_add(sent)));
            self.transferred.set_tooltip_text(Some(&format!(
                "{} received · {} sent",
                glib::format_size(received),
                glib::format_size(sent)
            )));
        } else {
            self.transferred.set_text("—");
            self.transferred.set_tooltip_text(None);
        }
    }

    pub fn connecting(&self, server: &LogicalServer) {
        self.quick.remove_css_class("primary");
        self.set_connection_details("");
        self.quick.set_sensitive(false);
        self.connection_busy.set(true);
        self.connection_message.set_visible(false);
        self.connection_status.set_text("Connecting…");
        self.session_state.set_text("● In progress");
        self.session_state.remove_css_class("connected");
        self.session_note.set_text("Establishing a VPN tunnel.");
        self.set_session_destination(Some(server));
        self.connect.set_label("Cancel");
        self.connect.set_sensitive(true);
    }

    pub fn connected(&self, server: &LogicalServer, protocol: crate::preferences::Protocol) {
        self.active_server.replace(Some(server.clone()));
        self.quick.set_label("Change server");
        self.quick.set_sensitive(true);
        self.connection_status.set_text("Connected");
        self.session_state.set_text("● Protected");
        self.session_state.add_css_class("connected");
        self.session_note.set_text("Your VPN tunnel is active.");
        self.map.show_exit(server, &server_location(server));
        self.set_session_destination(Some(server));
        let protocol_name = crate::preferences::Protocol::ALL
            .iter()
            .find(|(value, _)| *value == protocol)
            .map_or("VPN", |(_, name)| *name);
        self.protocol.set_text(protocol_name);
        self.set_session_traffic(0, None);
        self.status_icon
            .set_icon_name(Some("security-high-symbolic"));
        self.render();
    }

    pub fn stopping(&self) {
        self.quick.set_sensitive(false);
        self.connection_status.set_text("Disconnecting…");
        self.session_state.set_text("● Ending session");
        self.session_state.remove_css_class("connected");
        self.connect.set_sensitive(false);
    }

    pub fn disconnected(&self, error: Option<&str>) {
        self.map.reset();
        let was_active = self.active_server.replace(None).is_some();
        self.quick.set_label("Quick connect");
        self.set_connection_details("");
        self.protocol.set_text("—");
        self.duration.set_text("—");
        self.transferred.set_text("—");
        self.transferred.set_tooltip_text(None);
        self.quick
            .set_sensitive(!self.data.borrow().servers.is_empty());
        self.connection_busy.set(false);
        self.session_state.set_text("● Offline");
        self.session_state.remove_css_class("connected");
        self.session_note
            .set_text("Choose a location or use Quick connect.");
        self.status_icon
            .set_icon_name(Some("changes-allow-symbolic"));
        self.connection_status.set_text("Disconnected");
        self.connect.set_label("Connect");
        if was_active {
            self.render();
        } else {
            self.show_selection(self.selected_server().as_ref());
        }
        self.connection_message.set_text(error.unwrap_or(""));
        self.connection_message.set_visible(error.is_some());
    }

    pub fn reset(&self) {
        self.model.remove_all();
        self.data.replace(Catalog::default());
        self.all_filter.set_active(true);
        self.search.set_text("");
        self.spinner.stop();
        self.refresh.set_sensitive(true);
        self.notice.set_visible(false);
        self.disconnected(None);
        self.render();
    }

    pub fn loading(&self) {
        self.refresh.set_sensitive(false);
        self.spinner.start();
        self.notice.set_text("Loading Proton servers…");
        self.notice.set_visible(true);
        self.empty.set_visible(false);
    }

    pub fn loaded(&self, result: anyhow::Result<Vec<LogicalServer>>) {
        self.refresh.set_sensitive(true);
        self.spinner.stop();
        match result {
            Ok(servers) => {
                let mut data = self.data.borrow_mut();
                data.servers = servers;
                if !data
                    .servers
                    .iter()
                    .any(|s| Some(&s.id) == data.selected_id.as_ref())
                {
                    data.selected_id = None;
                }
                self.notice.set_visible(false);
            }
            Err(error) => {
                log::warn!("Server catalog: {error:#}");
                let message = if error.downcast_ref::<reqwest::Error>().is_some() {
                    "Could not load servers. Check your connection and press Refresh.".to_owned()
                } else {
                    error.to_string()
                };
                self.notice.set_text(&message);
                self.notice.set_visible(true);
            }
        }
        self.render();
        if !self.connection_busy.get() {
            self.quick
                .set_sensitive(!self.data.borrow().servers.is_empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        let servers = serde_json::from_value(serde_json::json!([
            {"ID":"1","Name":"CH#1","City":"Zurich","ExitCountry":"CH","Features":4,"Tier":2,"Load":0},
            {"ID":"2","Name":"CH#2","City":"Geneva","ExitCountry":"CH","Features":2,"Tier":2},
            {"ID":"3","Name":"US-FREE#1","State":"Illinois","ExitCountry":"US","Tier":0}
        ])).unwrap();
        Catalog {
            servers,
            ..Catalog::default()
        }
    }

    #[test]
    fn saved_server_pins_appear_before_countries_without_duplicates() {
        let mut catalog = catalog();
        catalog.pins = ["ch#2", "US", "CH#2", "MISSING#1", "US-FREE#1"]
            .map(str::to_owned)
            .to_vec();
        let titles = |filter| {
            catalog
                .rows("", filter)
                .into_iter()
                .map(|row| row.title)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            titles(Filter::All),
            [
                "Favorites",
                "CH#2",
                "US-FREE#1",
                "Countries",
                "Switzerland",
                "United States"
            ]
        );
        assert_eq!(
            titles(Filter::Free),
            ["Favorites", "US-FREE#1", "Countries", "United States"]
        );
        let search = catalog.rows("geneva", Filter::All);
        assert_eq!(search.len(), 1);
        assert!(matches!(search[0].target, Destination::Server(1)));
    }

    #[test]
    fn recent_countries_appear_after_favorites_and_before_countries() {
        let mut catalog = catalog();
        catalog.pins = vec!["CH#2".into()];
        catalog.recent_locations = vec![
            RecentLocation {
                country: "US".into(),
                city: Some("Chicago".into()),
            },
            RecentLocation {
                country: "CH".into(),
                city: None,
            },
        ];
        let rows = catalog.rows("", Filter::All);
        assert_eq!(rows[0].title, "Favorites");
        assert_eq!(rows[2].title, "Recent");
        assert!(matches!(&rows[3].target, Destination::Recent(code) if code == "US"));
        assert!(matches!(&rows[4].target, Destination::Recent(code) if code == "CH"));
        assert_eq!(rows[3].detail, "Chicago");
        assert_eq!(rows[4].detail, "Geneva · Zurich");
        assert_eq!(rows[5].title, "Countries");
        assert_eq!(catalog.rows("geneva", Filter::All).len(), 1);
    }

    #[test]
    fn browse_country_and_city_to_the_actual_catalog_entry() {
        let mut catalog = catalog();
        let countries = catalog.rows("", Filter::All);
        assert_eq!(countries.len(), 2);
        assert_eq!(countries[0].title, "Switzerland");
        assert_eq!(countries[0].detail, "Geneva · Zurich");
        let Destination::Browse(country) = countries[0].target.clone() else {
            panic!("expected country")
        };
        catalog.place = country;
        let cities = catalog.rows("", Filter::All);
        assert_eq!(cities[0].title, "Geneva");
        let Destination::Browse(city) = cities[0].target.clone() else {
            panic!("expected city")
        };
        catalog.place = city;
        let rows = catalog.rows("", Filter::All);
        let Destination::Server(i) = rows[0].target else {
            panic!("expected server")
        };
        assert_eq!(catalog.servers[i].id, "2");
    }

    #[test]
    fn search_and_features_show_only_matching_servers() {
        let mut catalog = catalog();
        catalog.place = Place::City("US".into(), "Illinois".into());
        let rows = catalog.rows(" SWITZ ", Filter::Feature(4));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "CH#1");
        assert!(rows[0].detail.contains("0% load"));
        assert!(catalog.rows("Geneva", Filter::Free).is_empty());
        let rows = catalog.rows("illinois", Filter::Free);
        assert_eq!(rows[0].title, "US-FREE#1");
        assert!(!rows[0].detail.contains("load"));
    }
}
