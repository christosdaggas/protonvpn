use crate::api::LogicalServer;
use gtk::gdk::prelude::GdkCairoContextExt;
use gtk::prelude::*;
use gtk::{cairo, gdk_pixbuf::Pixbuf, glib};
use gtk4 as gtk;
use std::cell::Cell;
use std::collections::HashMap;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::LazyLock;

static COUNTRY_COORDINATES: LazyLock<HashMap<&str, (f64, f64)>> = LazyLock::new(|| {
    include_str!("../assets/map-country-coordinates.tsv")
        .lines()
        .filter_map(|line| {
            let (country, coordinates) = line.split_once('\t')?;
            let (latitude, longitude) = coordinates.split_once('\t')?;
            Some((country, (latitude.parse().ok()?, longitude.parse().ok()?)))
        })
        .collect()
});

pub struct ConnectionMap {
    pub widget: gtk::Overlay,
    canvas: gtk::DrawingArea,
    caption_title: gtk::Label,
    caption: gtk::Label,
    coordinates: gtk::Label,
    point: Rc<Cell<Option<(f64, f64)>>>,
    exit: gtk::ToggleButton,
    world: gtk::ToggleButton,
}

impl ConnectionMap {
    pub fn new() -> Self {
        let widget = gtk::Overlay::builder()
            .hexpand(true)
            .height_request(320)
            .overflow(gtk::Overflow::Hidden)
            .build();
        widget.add_css_class("map-background");

        let canvas = gtk::DrawingArea::builder()
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let point = Rc::new(Cell::new(None));
        let focus = point.clone();
        let world = gtk::ToggleButton::with_label("World");
        world.set_active(true);
        world.set_tooltip_text(Some("Show the whole world"));
        let exit = gtk::ToggleButton::with_label("VPN exit");
        exit.set_group(Some(&world));
        exit.set_sensitive(false);
        exit.set_tooltip_text(Some("Zoom to the active VPN exit"));
        let zoom = exit.downgrade();
        exit.connect_toggled({
            let canvas = canvas.downgrade();
            move |_| {
                if let Some(canvas) = canvas.upgrade() {
                    canvas.queue_draw();
                }
            }
        });
        let appearance = adw::StyleManager::default();
        appearance.connect_closure(
            "notify::dark",
            false,
            glib::closure_local!(
                #[watch]
                canvas,
                move |_: adw::StyleManager, _: glib::ParamSpec| canvas.queue_draw()
            ),
        );
        let mut map_theme = None;
        let mut map = None;
        canvas.set_draw_func(move |_, cr, width, height| {
            let dark = appearance.is_dark();
            if map_theme != Some(dark) {
                map = map_surface(dark)
                    .inspect_err(|error| log::warn!("Could not load VPN map: {error:#}"))
                    .ok();
                map_theme = Some(dark);
            }
            if width > 0
                && height > 0
                && let Some(map) = &map
                && let Some(pin) = draw_map(
                    cr,
                    map,
                    (f64::from(width), f64::from(height)),
                    focus.get(),
                    zoom.upgrade().is_some_and(|button| button.is_active()),
                )
            {
                draw_pin(cr, pin);
            }
        });
        widget.set_child(Some(&canvas));
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.set_halign(gtk::Align::Fill);
        header.set_valign(gtk::Align::Start);
        header.set_margin_start(16);
        header.set_margin_end(16);
        header.set_margin_top(16);
        let title = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(5)
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build();
        title.add_css_class("map-title");
        let globe = br##"<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 24 24"
            fill="none" stroke="#927db9" stroke-width="1.7" stroke-linejoin="round">
            <circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c5 4.8 5 12.2 0 17-5-4.8-5-12.2 0-17Z"/>
        </svg>"##;
        if let Ok(pixbuf) = Pixbuf::from_read(Cursor::new(globe)) {
            title.append(&gtk::Image::from_pixbuf(Some(&pixbuf)));
        }
        title.append(&gtk::Label::new(Some("NETWORK MAP")));
        header.append(&title);

        let tools = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        tools.add_css_class("map-controls");
        tools.append(&world);
        tools.append(&exit);
        header.append(&tools);
        widget.add_overlay(&header);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::Fill);
        footer.set_valign(gtk::Align::End);
        footer.set_margin_start(16);
        footer.set_margin_end(16);
        footer.set_margin_bottom(16);
        let plaque = gtk::Box::new(gtk::Orientation::Vertical, 2);
        plaque.set_halign(gtk::Align::Start);
        plaque.set_hexpand(true);
        plaque.add_css_class("map-caption");
        let caption_title = gtk::Label::new(Some("NETWORK OVERVIEW"));
        caption_title.set_xalign(0.0);
        caption_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        caption_title.add_css_class("map-eyebrow");
        plaque.append(&caption_title);
        let caption = gtk::Label::builder()
            .label("No active connection")
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        caption.add_css_class("map-location");
        plaque.append(&caption);
        footer.append(&plaque);
        let coordinates = gtk::Label::builder()
            .valign(gtk::Align::End)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .visible(false)
            .build();
        coordinates.add_css_class("map-coordinates");
        footer.append(&coordinates);
        widget.add_overlay(&footer);
        Self {
            widget,
            canvas,
            caption_title,
            caption,
            coordinates,
            point,
            exit,
            world,
        }
    }

    pub fn show_exit(&self, server: &LogicalServer, caption: &str) {
        let point = exit_point(server);
        self.point.set(point);
        self.exit.set_sensitive(point.is_some());
        if point.is_some() {
            self.exit.set_active(true);
        } else {
            self.world.set_active(true);
        }
        self.caption_title.set_text("VPN EXIT");
        self.caption.set_text(caption);
        if let Some((lat, lon)) = server.exit_coordinates() {
            let north_south = if lat < 0.0 { 'S' } else { 'N' };
            let east_west = if lon < 0.0 { 'W' } else { 'E' };
            self.coordinates.set_text(&format!(
                "{:.2}° {north_south} / {:.2}° {east_west}",
                lat.abs(),
                lon.abs()
            ));
            self.coordinates.set_visible(true);
        } else {
            self.coordinates.set_visible(false);
        }
        self.canvas.queue_draw();
    }

    pub fn reset(&self) {
        self.point.set(None);
        self.exit.set_sensitive(false);
        self.world.set_active(true);
        self.caption_title.set_text("NETWORK OVERVIEW");
        self.caption.set_text("No active connection");
        self.coordinates.set_visible(false);
        self.canvas.queue_draw();
    }
}

fn exit_point(server: &LogicalServer) -> Option<(f64, f64)> {
    server.exit_coordinates().or_else(|| {
        COUNTRY_COORDINATES
            .get(server.exit_country.as_str())
            .copied()
    })
}

fn map_surface(dark: bool) -> anyhow::Result<cairo::ImageSurface> {
    let svg = include_str!("../assets/world-map.svg");
    let pixbuf = if dark {
        Pixbuf::from_read(Cursor::new(svg.as_bytes()))
    } else {
        // Recolor the shared geometry once per palette change, before rasterizing it.
        let svg = svg.replacen(
            "<defs>",
            r##"<defs><style>
                #land-tone stop:first-child { stop-color: #dbd0f4; }
                #land-tone stop:last-child { stop-color: #c3b2e8; }
                #map-land { stroke: #8d78ba; }
                #map-grid { stroke: #a28bbf; }
            </style>"##,
            1,
        );
        Pixbuf::from_read(Cursor::new(svg.into_bytes()))
    }?;
    let surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, pixbuf.width(), pixbuf.height())?;
    let cr = cairo::Context::new(&surface)?;
    cr.set_source_pixbuf(&pixbuf, 0.0, 0.0);
    cr.paint()?;
    Ok(surface)
}

fn draw_map(
    cr: &cairo::Context,
    map: &cairo::ImageSurface,
    (width, height): (f64, f64),
    point: Option<(f64, f64)>,
    focused: bool,
) -> Option<(f64, f64)> {
    let map_width = f64::from(map.width());
    let map_height = f64::from(map.height());
    let fit_width = width / map_width;
    let fit_height = height / map_height;
    // The SVG uses an equirectangular view of the full 360° × 180° globe.
    let projected =
        point.map(|(latitude, longitude)| ((longitude + 180.0) / 360.0, (90.0 - latitude) / 180.0));
    let region = projected.filter(|_| focused);
    let (scale, target) = if let Some(target) = region {
        (fit_width.max(fit_height) * 5.35, target)
    } else {
        (fit_width.min(fit_height) * 0.96, (0.5, 0.5))
    };
    let _ = cr.save();
    cr.translate(width / 2.0, height / 2.0);
    cr.scale(scale, scale);
    cr.translate(-target.0 * map_width, -target.1 * map_height);
    if cr.set_source_surface(map, 0.0, 0.0).is_ok() {
        if region.is_some() {
            // Repeat across the antimeridian so islands near ±180° stay in view.
            cr.source().set_extend(cairo::Extend::Repeat);
            cr.rectangle(
                target.0 * map_width - width / (2.0 * scale),
                0.0,
                width / scale,
                map_height,
            );
            let _ = cr.fill();
        } else {
            let _ = cr.paint();
        }
    }
    let _ = cr.restore();
    projected.map(|(x, y)| {
        (
            width / 2.0 + (x - target.0) * map_width * scale,
            height / 2.0 + (y - target.1) * map_height * scale,
        )
    })
}

fn draw_pin(cr: &cairo::Context, (x, y): (f64, f64)) {
    let _ = cr.save();
    cr.translate(x, y);
    let glow = cairo::RadialGradient::new(0.0, 0.0, 0.0, 0.0, 0.0, 36.0);
    glow.add_color_stop_rgba(0.0, 0.557, 1.0, 0.933, 0.37);
    glow.add_color_stop_rgba(1.0, 0.557, 1.0, 0.933, 0.0);
    if cr.set_source(&glow).is_ok() {
        cr.arc(0.0, 0.0, 36.0, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    }
    cr.set_source_rgba(0.557, 1.0, 0.933, 0.46);
    cr.set_line_width(1.0);
    cr.arc(0.0, 0.0, 28.0, 0.0, std::f64::consts::TAU);
    let _ = cr.stroke();
    cr.arc(0.0, 0.0, 4.0, 0.0, std::f64::consts::TAU);
    cr.set_source_rgb(0.557, 1.0, 0.933);
    let _ = cr.fill();
    cr.scale(1.17, 1.17);
    cr.move_to(0.0, 0.0);
    cr.curve_to(-3.0, -6.0, -13.0, -14.0, -13.0, -22.0);
    cr.arc(
        0.0,
        -22.0,
        13.0,
        std::f64::consts::PI,
        std::f64::consts::TAU,
    );
    cr.curve_to(13.0, -14.0, 3.0, -6.0, 0.0, 0.0);
    cr.close_path();
    let _ = cr.fill_preserve();
    cr.set_source_rgb(0.125, 0.094, 0.239);
    cr.set_line_width(1.4);
    let _ = cr.stroke();
    cr.move_to(-5.0, -22.0);
    cr.line_to(-1.5, -18.5);
    cr.line_to(5.5, -25.5);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_width(2.0);
    let _ = cr.stroke();
    let _ = cr.restore();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_the_exit_and_falls_back_when_server_coordinates_are_unavailable() {
        let mut logical = json!({
            "ID": "secure-core",
            "Name": "CH-GR#1",
            "EntryCountry": "CH",
            "ExitCountry": "GR",
            "EntryLocation": {"Latitude": 47.37, "Longitude": 8.54},
            "ExitLocation": {"Latitude": 37.98, "Longitude": 23.73},
        });
        let point = |logical| exit_point(&serde_json::from_value(logical).unwrap());
        assert_eq!(point(logical.clone()), Some((37.98, 23.73)));

        logical["ExitLocation"] = serde_json::Value::Null;
        logical["Location"] = json!({"Lat": "40.64", "Long": "22.94"});
        assert_eq!(point(logical.clone()), Some((40.64, 22.94)));

        logical["Location"] = json!({"Lat": 360.0, "Long": "unknown"});
        let (latitude, longitude) = point(logical.clone()).unwrap();
        assert!((34.0..42.0).contains(&latitude));
        assert!((19.0..30.0).contains(&longitude));

        logical["ExitCountry"] = json!("ZZ");
        assert_eq!(point(logical), None);
    }
}
