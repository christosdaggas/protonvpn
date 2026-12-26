//! Signed-in GTK view. Keep the catalog as data; only visible rows need widgets.
use crate::api::{FEATURE_P2P, FEATURE_SECURE_CORE, FEATURE_TOR, LogicalServer};
use crate::connection_map::{ConnectionMap, Views};
use crate::flags;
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
    ("All", Filter::All),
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
    /// The country whose flag to show, or nothing.
    flag: String,
    title: String,
    /// Everything known about the row, for its tooltip and description.
    detail: String,
    /// The part of the detail that is written on the row.
    caption: String,
    load: Option<u8>,
}

impl Row {
    fn new(target: Destination, flag: &str, title: &str, detail: String) -> Self {
        Self {
            target,
            flag: flag.to_owned(),
            title: title.to_owned(),
            caption: detail.clone(),
            detail,
            load: None,
        }
    }

    fn heading(title: &str) -> Self {
        Self::new(Destination::Heading, "", title, String::new())
    }

    fn server(index: usize, server: &LogicalServer) -> Self {
        let features = server_features(server);
        Self {
            caption: format!("{} · {features}", server.location()),
            load: server.load,
            ..Self::new(
                Destination::Server(index),
                &server.exit_country,
                &server.name,
                format!("{} · {}", server.location(), server_detail(server)),
            )
        }
    }

    /// Under a city's own heading, its name and flag need not repeat.
    fn within_city(mut self, server: &LogicalServer) -> Self {
        self.flag.clear();
        self.caption = server_features(server);
        self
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

fn server_features(s: &LogicalServer) -> String {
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
    parts.join(" · ")
}

fn server_detail(s: &LogicalServer) -> String {
    let features = server_features(s);
    s.load.map_or(features.clone(), |load| {
        format!("{features} · {load}% load")
    })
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
        Row::new(
            Destination::Recent(code.clone()),
            code,
            country(code),
            detail,
        )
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
            let row = Row::server(index, s);
            rows.push(if query.is_empty() {
                row.within_city(s)
            } else {
                row
            });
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
            Row::new(Destination::Browse(place), code, name, group.detail())
        }));
        rows
    }
}

pub struct ServerBrowser {
    pub page: adw::OverlaySplitView,
    /// Scrolls the dashboard, and the map with it.
    pub scroll: gtk::ScrolledWindow,
    pub search: gtk::SearchEntry,
    pub refresh: Button,
    pub connect: Button,
    /// Ends the session while `connect` offers to switch to another server.
    pub disconnect: Button,
    pub quick: Button,
    pub info: Label,
    pub country_connect: Button,
    pub survey: Button,
    dashboard: GtkBox,
    cards: GtkBox,
    intro: GtkBox,
    map: ConnectionMap,
    state_icon: Image,
    state_title: Label,
    state_note: Label,
    session: ServerSummary,
    session_details: GtkBox,
    server_ip: Label,
    protocol: Label,
    duration: Label,
    transferred: Label,
    next: ServerSummary,
    next_panel: GtkBox,
    connection_message: Label,
    connection_busy: Cell<bool>,
    active_server: RefCell<Option<LogicalServer>>,
    back: Button,
    catalog_navigation: GtkBox,
    heading: Label,
    filter: Cell<Filter>,
    all_filter: ToggleButton,
    spinner: gtk::Spinner,
    loading: Cell<bool>,
    skeleton: GtkBox,
    failure: RefCell<Option<String>>,
    notice: Label,
    placeholder: Placeholder,
    model: gio::ListStore,
    server_rows: RefCell<Vec<ServerRow>>,
    netshield: ProtectionRow,
    split_tunneling: ProtectionRow,
    data: RefCell<Catalog>,
}

fn label(text: &str, class: &str) -> Label {
    let label = Label::new(Some(text));
    label.set_xalign(0.0);
    label.add_css_class(class);
    label
}

fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

fn row_widget(row: &Row, connected: bool) -> GtkBox {
    let line = GtkBox::new(Orientation::Horizontal, 12);
    if !row.flag.is_empty() {
        line.append(&flags::image(&row.flag));
    }
    let name = label(&row.title, "server-name");
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let detail = label(&row.caption, "server-detail");
    detail.set_ellipsize(gtk::pango::EllipsizeMode::End);
    if matches!(
        row.target,
        Destination::Browse(Place::Country(_)) | Destination::Recent(_)
    ) {
        detail.set_wrap(true);
        detail.set_lines(2);
    }
    let text = GtkBox::new(Orientation::Vertical, 1);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    text.append(&name);
    if !row.caption.is_empty() {
        text.append(&detail);
    }
    line.append(&text);
    if connected {
        let tag = GtkBox::new(Orientation::Horizontal, 6);
        let dot = GtkBox::new(Orientation::Horizontal, 0);
        dot.set_valign(gtk::Align::Center);
        dot.add_css_class("active-dot");
        tag.append(&dot);
        tag.append(&label("Connected", "active-location"));
        line.append(&tag);
    } else if let Some(load) = row.load {
        line.append(&load_meter(i32::from(load.min(100))));
    }
    if matches!(row.target, Destination::Browse(_) | Destination::Recent(_)) {
        let indicator = Image::from_icon_name("go-next-symbolic");
        indicator.set_pixel_size(16);
        indicator.add_css_class("row-indicator");
        line.append(&indicator);
    }
    line
}

fn load_meter(load: i32) -> GtkBox {
    let meter = GtkBox::new(Orientation::Horizontal, 0);
    meter.set_valign(gtk::Align::Center);
    meter.add_css_class("load-meter");
    let value = GtkBox::new(Orientation::Horizontal, 0);
    value.set_width_request((32 * load / 100).max(2));
    meter.append(&value);
    let line = GtkBox::new(Orientation::Horizontal, 8);
    line.append(&meter);
    let text = label(&format!("{load}%"), "load-text");
    text.set_width_chars(4);
    text.set_xalign(1.0);
    line.append(&text);
    line
}

fn session_metric(row: &GtkBox, heading: &str) -> Label {
    let cell = GtkBox::new(Orientation::Vertical, 2);
    cell.append(&label(heading, "metric-label"));
    let value = label("—", "metric-value");
    value.set_wrap(true);
    value.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    cell.append(&value);
    row.append(&cell);
    value
}

fn set_metric(metric: &Label, value: Option<&str>) {
    metric.set_text(value.unwrap_or("—"));
    set_class(metric, "empty", value.is_none());
}

/// A server as the session card names it: flag, title and one line of detail.
struct ServerSummary {
    widget: GtkBox,
    flag: Image,
    title: Label,
    detail: Label,
}

impl ServerSummary {
    fn new() -> Self {
        let widget = GtkBox::new(Orientation::Horizontal, 14);
        let flag = flags::image("");
        widget.append(&flag);
        let text = GtkBox::new(Orientation::Vertical, 2);
        text.set_hexpand(true);
        let title = label("", "section-title");
        let detail = label("", "subtitle");
        for line in [&title, &detail] {
            line.set_wrap(true);
            line.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            text.append(line);
        }
        widget.append(&text);
        Self {
            widget,
            flag,
            title,
            detail,
        }
    }

    fn show(&self, country: &str, title: &str, detail: &str, tooltip: Option<&str>) {
        flags::set(&self.flag, country);
        self.flag.set_visible(!country.is_empty());
        self.title.set_text(title);
        self.detail.set_text(detail);
        self.detail.set_tooltip_text(tooltip);
    }
}

#[derive(Clone)]
struct ProtectionRow {
    icon: Image,
    value: Label,
}

impl ProtectionRow {
    fn new(panel: &GtkBox, icon: &str, title: &str, text: &str) -> Self {
        let row = GtkBox::new(Orientation::Horizontal, 14);
        row.set_vexpand(true);
        row.set_height_request(54);
        let icon = Image::from_icon_name(icon);
        icon.set_pixel_size(20);
        icon.set_valign(gtk::Align::Center);
        icon.add_css_class("protection-icon");
        row.append(&icon);
        let detail = GtkBox::new(Orientation::Vertical, 2);
        detail.set_valign(gtk::Align::Center);
        detail.append(&label(title, "setting-name"));
        let value = label(text, "subtitle");
        value.set_wrap(true);
        detail.append(&value);
        row.append(&detail);
        panel.append(&row);
        Self { icon, value }
    }

    fn set(&self, text: &str, on: bool) {
        self.value.set_text(text);
        set_class(&self.icon, "on", on);
    }
}

/// A server row on screen, so that choosing a server can mark it in place.
struct ServerRow {
    id: String,
    detail: String,
    line: glib::WeakRef<GtkBox>,
    button: glib::WeakRef<Button>,
}

impl ServerRow {
    fn mark(&self, selected: Option<&str>, connected: Option<&str>) {
        let (Some(line), Some(button)) = (self.line.upgrade(), self.button.upgrade()) else {
            return;
        };
        let chosen = selected == Some(self.id.as_str());
        set_class(&line, "chosen", chosen);
        button.update_property(&[gtk::accessible::Property::Description(&row_description(
            &self.detail,
            connected == Some(self.id.as_str()),
            chosen,
        ))]);
    }
}

fn row_description(detail: &str, connected: bool, selected: bool) -> String {
    match (connected, selected) {
        (true, _) => format!("Connected · {detail}"),
        (_, true) => format!("Selected · {detail}"),
        _ => detail.to_owned(),
    }
}

/// What the list says when it has nothing to show.
struct Placeholder {
    widget: GtkBox,
    title: Label,
    text: Label,
    retry: Button,
}

impl Placeholder {
    fn new() -> Self {
        let widget = GtkBox::new(Orientation::Vertical, 6);
        widget.add_css_class("catalog-message");
        let title = label("", "setting-name");
        let text = label("", "subtitle");
        for line in [&title, &text] {
            line.set_xalign(0.5);
            line.set_wrap(true);
            line.set_justify(gtk::Justification::Center);
            widget.append(line);
        }
        let retry = Button::with_label("Refresh");
        retry.set_halign(gtk::Align::Center);
        retry.set_margin_top(10);
        widget.append(&retry);
        Self {
            widget,
            title,
            text,
            retry,
        }
    }
}

/// Stands in for the list until the first servers arrive.
fn skeleton() -> GtkBox {
    let rows = GtkBox::new(Orientation::Vertical, 0);
    let heading = label("Loading Proton servers…", "catalog-section-title");
    heading.set_margin_start(8);
    rows.append(&heading);
    let block = |width, height| {
        let block = GtkBox::builder()
            .width_request(width)
            .height_request(height)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Center)
            .build();
        block.add_css_class("skeleton");
        block
    };
    for (index, (title, detail)) in [
        (118, 76),
        (92, 120),
        (134, 64),
        (104, 98),
        (126, 84),
        (88, 110),
        (112, 70),
        (96, 90),
    ]
    .into_iter()
    .enumerate()
    {
        let row = GtkBox::new(Orientation::Horizontal, 12);
        row.set_height_request(52);
        row.set_margin_start(20);
        row.set_opacity(1.0 - index as f64 * 0.085);
        row.append(&block(28, 21));
        let text = GtkBox::new(Orientation::Vertical, 8);
        text.set_valign(gtk::Align::Center);
        text.append(&block(title, 11));
        text.append(&block(detail, 9));
        row.append(&text);
        rows.append(&row);
    }
    rows
}

impl ServerBrowser {
    pub fn new() -> Rc<Self> {
        let page = adw::OverlaySplitView::builder()
            // Wide enough for the five filter chips and their spacing on one line.
            .min_sidebar_width(350.0)
            .max_sidebar_width(370.0)
            .sidebar_width_fraction(0.28)
            .build();
        let sidebar = GtkBox::new(Orientation::Vertical, 0);
        let sidebar_toolbar = adw::ToolbarView::new();
        sidebar_toolbar.add_css_class("catalog-pane");
        sidebar_toolbar.set_content(Some(&sidebar));
        page.set_sidebar(Some(&sidebar_toolbar));

        let catalog_navigation = GtkBox::new(Orientation::Horizontal, 6);
        catalog_navigation.add_css_class("catalog-place");
        let back = Button::from_icon_name("go-previous-symbolic");
        back.add_css_class("icon");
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
            .css_classes(["icon"])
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
            .column_spacing(6)
            .css_classes(["catalog-filters"])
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
        let country_connect = Button::builder()
            .margin_start(12)
            .margin_end(12)
            .margin_top(2)
            .margin_bottom(10)
            .build();
        sidebar.append(&country_connect);
        let notice = label("", "catalog-notice");
        notice.set_wrap(true);
        notice.set_visible(false);
        sidebar.append(&notice);
        let skeleton = skeleton();
        skeleton.set_visible(false);
        sidebar.append(&skeleton);
        let placeholder = Placeholder::new();
        placeholder.retry.connect_clicked({
            let refresh = refresh.downgrade();
            move |_| {
                if let Some(refresh) = refresh.upgrade() {
                    refresh.emit_clicked();
                }
            }
        });
        sidebar.append(&placeholder.widget);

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
        sidebar.append(&scroll);

        let dashboard = GtkBox::new(Orientation::Vertical, 0);
        dashboard.add_css_class("dashboard");
        dashboard.set_margin_start(28);
        dashboard.set_margin_end(28);
        let intro = GtkBox::new(Orientation::Horizontal, 16);
        let state = GtkBox::new(Orientation::Vertical, 4);
        state.set_hexpand(true);
        let state_line = GtkBox::new(Orientation::Horizontal, 12);
        let state_icon = Image::new();
        state_icon.set_pixel_size(28);
        state_icon.set_valign(gtk::Align::Center);
        state_icon.add_css_class("state-icon");
        state_line.append(&state_icon);
        let state_title = Label::builder()
            .xalign(0.0)
            .wrap(true)
            .accessible_role(gtk::AccessibleRole::Heading)
            .css_classes(["state-title"])
            .build();
        state_line.append(&state_title);
        state.append(&state_line);
        let state_note = label("", "state-note");
        state_note.set_wrap(true);
        state.append(&state_note);
        intro.append(&state);
        let quick = Button::with_label("Quick connect");
        quick.set_halign(gtk::Align::Start);
        quick.set_valign(gtk::Align::Center);
        intro.append(&quick);
        dashboard.append(&intro);
        // The map shows through here.
        dashboard.append(
            &GtkBox::builder()
                .vexpand(true)
                .height_request(210)
                .can_target(false)
                .build(),
        );
        let views = Views::default();
        dashboard.append(&views.widget);

        let cards = GtkBox::new(Orientation::Horizontal, 16);
        cards.set_homogeneous(true);
        cards.set_margin_top(16);
        // Spare height goes to the map, not to the cards.
        cards.set_vexpand(false);
        let session_card = GtkBox::new(Orientation::Vertical, 20);
        session_card.add_css_class("dashboard-card");
        let session = ServerSummary::new();
        session_card.append(&session.widget);

        let session_details = GtkBox::new(Orientation::Vertical, 12);
        session_details.set_vexpand(true);
        let stats = GtkBox::new(Orientation::Vertical, 14);
        let [first, second] = [(); 2].map(|()| {
            let row = GtkBox::new(Orientation::Horizontal, 12);
            row.set_homogeneous(true);
            stats.append(&row);
            row
        });
        let server_ip = session_metric(&first, "Server IP");
        server_ip.set_selectable(true);
        let protocol = session_metric(&first, "Protocol");
        let duration = session_metric(&second, "Session time");
        let transferred = session_metric(&second, "Data transferred");
        session_details.append(&stats);
        let info = label("", "subtitle");
        info.set_wrap(true);
        info.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        info.set_selectable(true);
        info.set_visible(false);
        info.connect_label_notify(|label| label.set_visible(!label.text().is_empty()));
        session_details.append(&info);
        session_card.append(&session_details);

        let next_panel = GtkBox::new(Orientation::Vertical, 10);
        next_panel.set_vexpand(true);
        next_panel.append(&label("Switch to", "subtitle"));
        let next = ServerSummary::new();
        next_panel.append(&next.widget);
        session_card.append(&next_panel);

        let connection_message = label("", "error-text");
        connection_message.set_wrap(true);
        connection_message.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        session_card.append(&connection_message);
        let actions = GtkBox::new(Orientation::Horizontal, 10);
        actions.set_homogeneous(true);
        let disconnect = Button::with_label("Disconnect");
        actions.append(&disconnect);
        let connect = Button::with_label("Connect");
        actions.append(&connect);
        session_card.append(&actions);
        cards.append(&session_card);

        let protection = GtkBox::new(Orientation::Vertical, 6);
        protection.add_css_class("dashboard-card");
        protection.add_css_class("protection");
        let protection_header = GtkBox::new(Orientation::Horizontal, 6);
        let protection_title = label("Protection", "section-title");
        protection_title.set_hexpand(true);
        protection_header.append(&protection_title);
        let manage = Button::with_label("Manage");
        manage.add_css_class("text");
        manage.set_tooltip_text(Some("Open settings"));
        manage.set_action_name(Some("app.preferences"));
        protection_header.append(&manage);
        protection.append(&protection_header);
        let netshield =
            ProtectionRow::new(&protection, "security-high-symbolic", "NetShield", "Off");
        let guard = ProtectionRow::new(
            &protection,
            "changes-prevent-symbolic",
            "Kill switch",
            "Checking status…",
        );
        let split_tunneling = ProtectionRow::new(
            &protection,
            "network-wired-symbolic",
            "Split tunneling",
            "Off",
        );
        cards.append(&protection);
        dashboard.append(&cards);
        let weak = guard.value.downgrade();
        let icon = guard.icon.downgrade();
        glib::spawn_future_local(async move {
            while weak.upgrade().is_some() {
                if weak.upgrade().is_some_and(|label| label.is_mapped()) {
                    let result = crate::runtime().spawn(crate::guard::active_mode()).await;
                    let (Some(value), Some(icon)) = (weak.upgrade(), icon.upgrade()) else {
                        break;
                    };
                    let (text, on) = match result {
                        Ok(Ok(KillSwitch::Off)) => ("Off", false),
                        Ok(Ok(KillSwitch::Standard)) => ("Standard · active", true),
                        Ok(Ok(KillSwitch::Advanced)) => ("Advanced · active", true),
                        _ => ("Status unavailable", false),
                    };
                    ProtectionRow { icon, value }.set(text, on);
                }
                glib::timeout_future_seconds(5).await;
            }
        });
        let survey = Button::builder()
            .label("Proton VPN feedback…")
            .halign(gtk::Align::Start)
            .margin_top(16)
            .visible(false)
            .build();
        dashboard.append(&survey);
        let clamp = adw::Clamp::builder()
            .maximum_size(1180)
            .tightening_threshold(1100)
            .child(&dashboard)
            .build();
        let map = ConnectionMap::new(&clamp, &intro, views);
        let dashboard_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&map.widget)
            .build();
        page.set_content(Some(&dashboard_scroll));

        let browser = Rc::new(Self {
            page,
            scroll: dashboard_scroll,
            search,
            refresh,
            connect,
            disconnect,
            quick,
            info,
            country_connect,
            survey,
            dashboard,
            cards,
            intro,
            map,
            state_icon,
            state_title,
            state_note,
            session,
            session_details,
            server_ip,
            protocol,
            duration,
            transferred,
            next,
            next_panel,
            connection_message,
            connection_busy: Cell::new(false),
            active_server: Default::default(),
            back,
            catalog_navigation,
            heading,
            filter: Cell::new(Filter::All),
            all_filter,
            spinner,
            loading: Cell::new(false),
            skeleton,
            failure: Default::default(),
            notice,
            placeholder,
            model,
            server_rows: Default::default(),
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
                let action = match &row.target {
                    Destination::Server(_) => "Select",
                    Destination::Recent(code) if browser.can_connect_recent(code) => "Connect to",
                    _ => "Browse",
                };
                let name = format!("{action} {}", row.title);
                let description = row_description(&row.detail, connected, false);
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
                let weak = Rc::downgrade(&browser);
                let bound_item = item.downgrade();
                button.connect_clicked(move |_| {
                    if let (Some(browser), Some(item)) = (weak.upgrade(), bound_item.upgrade()) {
                        browser.activate(item.position());
                    }
                });
                let line = GtkBox::new(Orientation::Horizontal, 0);
                line.add_css_class("location-row");
                line.append(&button);
                if let Destination::Server(i) = row.target {
                    let shown = ServerRow {
                        id: data.servers[i].id.clone(),
                        detail: row.detail.clone(),
                        line: line.downgrade(),
                        button: button.downgrade(),
                    };
                    let active = browser.active_server.borrow();
                    shown.mark(
                        data.selected_id.as_deref(),
                        active.as_ref().map(|s| s.id.as_str()),
                    );
                    let mut rows = browser.server_rows.borrow_mut();
                    rows.retain(|row| row.line.upgrade().is_some());
                    rows.push(shown);
                    drop(rows);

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
        // Only the last matching breakpoint applies.
        for (limit, stacked, compact) in [
            ("max-width: 940sp", false, false),
            ("max-width: 680sp", true, false),
            ("max-width: 520sp", true, true),
        ] {
            let condition =
                adw::BreakpointCondition::parse(limit).expect("valid viewport condition");
            let breakpoint = adw::Breakpoint::new(condition);
            breakpoint.add_setter(&self.page, "collapsed", Some(&true.to_value()));
            let vertical = Orientation::Vertical.to_value();
            if stacked {
                breakpoint.add_setter(&self.cards, "orientation", Some(&vertical));
                breakpoint.add_setter(&self.cards, "homogeneous", Some(&false.to_value()));
            }
            if compact {
                breakpoint.add_setter(&self.intro, "orientation", Some(&vertical));
                for side in ["margin-start", "margin-end"] {
                    breakpoint.add_setter(&self.dashboard, side, Some(&16.to_value()));
                }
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
        self.netshield.set(
            match options.netshield {
                1 => "Configured to block malware",
                2 => "Configured to block ads, trackers and malware",
                _ => "Off",
            },
            options.netshield != 0,
        );
        self.split_tunneling.set(
            match options.split.mode {
                SplitMode::Off => "Off",
                SplitMode::Include => "Only selected apps and IP ranges use the VPN",
                SplitMode::Exclude => "Selected apps and IP ranges bypass the VPN",
            },
            options.split.mode != SplitMode::Off,
        );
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
                {
                    let data = self.data.borrow();
                    let active = self.active_server.borrow();
                    for row in self.server_rows.borrow().iter() {
                        row.mark(
                            data.selected_id.as_deref(),
                            active.as_ref().map(|s| s.id.as_str()),
                        );
                    }
                }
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
        self.show_placeholder(
            rows.is_empty(),
            searching || filter != Filter::All,
            !data.servers.is_empty(),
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

    fn show_placeholder(&self, no_rows: bool, narrowed: bool, has_servers: bool) {
        let waiting = self.loading.get() && !has_servers;
        self.skeleton.set_visible(waiting);
        let failure = self.failure.borrow();
        // A failed refresh keeps the servers already listed.
        if let Some(failure) = failure.as_deref() {
            self.notice
                .set_text(&format!("Could not load servers. {failure}"));
        }
        self.notice.set_visible(failure.is_some() && has_servers);
        let (title, text) = match failure.as_deref() {
            Some(failure) if !has_servers => ("Could not load servers.", failure),
            _ if narrowed => ("No matching servers.", "Try another search or filter."),
            _ => (
                "No servers here.",
                "Refresh the list or choose another location.",
            ),
        };
        self.placeholder.title.set_text(title);
        self.placeholder.text.set_text(text);
        self.placeholder.retry.set_visible(!has_servers);
        self.placeholder.widget.set_visible(no_rows && !waiting);
    }

    fn show_selection(&self, selected: Option<&LogicalServer>) {
        let active = self.active_server.borrow();
        let busy = self.connection_busy.get();
        let next = selected
            .zip(active.as_ref())
            .filter(|(next, current)| next.id != current.id)
            .map(|(next, _)| next);
        if !busy {
            self.set_session_destination(selected);
            self.connect.set_sensitive(selected.is_some());
            set_class(&self.quick, "primary", selected.is_none());
        } else if active.is_some() {
            self.connect.set_label(if next.is_some() {
                "Switch server"
            } else {
                "Disconnect"
            });
        }
        set_class(&self.connect, "primary", !busy || next.is_some());
        if let Some(server) = next {
            self.next.show(
                &server.exit_country,
                &server.name,
                &format!("{} · {}", server_location(server), server_detail(server)),
                None,
            );
        }
        self.next_panel.set_visible(next.is_some());
        self.disconnect.set_visible(next.is_some());
        self.session_details.set_visible(next.is_none());
    }

    fn set_session_destination(&self, server: Option<&LogicalServer>) {
        if let Some(server) = server {
            self.session.show(
                &server.exit_country,
                &server_location(server),
                &format!("{} · {}", server.name, server_plan(server)),
                Some(&server_detail(server)),
            );
        } else {
            self.session
                .show("", "No server selected", "Ready to connect", None);
        }
    }

    fn show_state(&self, icon: &str, tone: &str, title: &str, note: &str) {
        self.state_icon.set_icon_name(Some(icon));
        for class in ["progress", "protected"] {
            set_class(&self.state_icon, class, class == tone);
        }
        self.state_title.set_text(title);
        self.state_note.set_text(note);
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
        let mut ip = None;
        for field in details.split("  ·  ").filter(|field| !field.is_empty()) {
            if let Some(address) = field.strip_prefix(crate::vpn::SERVER_IP_DETAIL) {
                ip = Some(address);
            } else {
                extra.push(field);
            }
        }
        set_metric(&self.server_ip, ip);
        self.info.set_text(&extra.join(" · "));
    }

    pub fn set_session_traffic(&self, elapsed: u64, bytes: Option<(u64, u64)>) {
        let time = format!(
            "{:02}:{:02}:{:02}",
            elapsed / 3600,
            elapsed / 60 % 60,
            elapsed % 60
        );
        set_metric(&self.duration, Some(&time));
        self.set_traffic(bytes);
    }

    fn set_traffic(&self, bytes: Option<(u64, u64)>) {
        set_metric(&self.transferred, None);
        let Some((received, sent)) = bytes else {
            self.transferred.set_tooltip_text(None);
            self.transferred
                .reset_property(gtk::AccessibleProperty::Label);
            return;
        };
        let (received, sent) = (glib::format_size(received), glib::format_size(sent));
        // Each arrow stays with its amount when the line has to wrap.
        self.transferred.set_markup(&format!(
            "<span alpha=\"65%\">↓</span>\u{a0}{received}  <span alpha=\"65%\">↑</span>\u{a0}{sent}"
        ));
        set_class(&self.transferred, "empty", false);
        let words = format!("{received} received · {sent} sent");
        self.transferred.set_tooltip_text(Some(&words));
        self.transferred
            .update_property(&[gtk::accessible::Property::Label(&words)]);
    }

    pub fn connecting(&self, server: &LogicalServer) {
        self.quick.remove_css_class("primary");
        self.set_connection_details("");
        self.quick.set_sensitive(false);
        self.connection_busy.set(true);
        self.connection_message.set_visible(false);
        self.show_state(
            "security-low-symbolic",
            "progress",
            "Connecting…",
            "Establishing a VPN tunnel.",
        );
        self.map.show_target(server, &server_location(server));
        self.set_session_destination(Some(server));
        self.connect.set_label("Cancel");
        self.connect.remove_css_class("primary");
        self.connect.set_sensitive(true);
    }

    pub fn connected(&self, server: &LogicalServer, protocol: crate::preferences::Protocol) {
        self.active_server.replace(Some(server.clone()));
        self.quick.set_label("Change server");
        self.quick.set_sensitive(true);
        self.show_state(
            "security-high-symbolic",
            "protected",
            "Connected",
            "Your VPN tunnel is active.",
        );
        self.map.show_exit(server, &server_location(server));
        self.set_session_destination(Some(server));
        let protocol_name = crate::preferences::Protocol::ALL
            .iter()
            .find(|(value, _)| *value == protocol)
            .map_or("VPN", |(_, name)| *name);
        set_metric(&self.protocol, Some(protocol_name));
        self.set_session_traffic(0, None);
        self.render();
    }

    pub fn stopping(&self) {
        self.quick.set_sensitive(false);
        self.show_state(
            "security-low-symbolic",
            "",
            "Disconnecting…",
            "Closing the VPN tunnel.",
        );
        self.connect.set_sensitive(false);
        self.disconnect.set_sensitive(false);
    }

    pub fn disconnected(&self, error: Option<&str>) {
        self.map.reset();
        let was_active = self.active_server.replace(None).is_some();
        self.quick.set_label("Quick connect");
        self.set_connection_details("");
        set_metric(&self.protocol, None);
        set_metric(&self.duration, None);
        self.set_traffic(None);
        self.quick
            .set_sensitive(!self.data.borrow().servers.is_empty());
        self.connection_busy.set(false);
        self.show_state(
            "security-low-symbolic",
            "",
            "Disconnected",
            "Choose a location or use Quick connect.",
        );
        self.disconnect.set_sensitive(true);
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
        self.loading.set(false);
        self.failure.take();
        self.disconnected(None);
        self.render();
    }

    pub fn loading(&self) {
        self.refresh.set_sensitive(false);
        self.spinner.start();
        self.loading.set(true);
        self.failure.take();
        self.render();
    }

    pub fn loaded(&self, result: anyhow::Result<Vec<LogicalServer>>) {
        self.refresh.set_sensitive(true);
        self.spinner.stop();
        self.loading.set(false);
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
            }
            Err(error) => {
                log::warn!("Server catalog: {error:#}");
                let message = if error.downcast_ref::<reqwest::Error>().is_some() {
                    "Check your connection and press Refresh.".to_owned()
                } else {
                    error.to_string()
                };
                self.failure.replace(Some(message));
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
