//! The world map behind the dashboard, drawn from Natural Earth country outlines.
use crate::api::LogicalServer;
use gtk::prelude::*;
use gtk::{cairo, gdk, glib, graphene};
use gtk4 as gtk;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_4, TAU};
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

/// A country's outline, projected once. One unit is a radian of longitude.
struct Shape {
    country: &'static str,
    rings: Vec<Vec<(f64, f64)>>,
    /// Left, top, right, bottom.
    bounds: (f64, f64, f64, f64),
}

static SHAPES: LazyLock<Vec<Shape>> = LazyLock::new(|| {
    include_str!("../assets/world-map.svg")
        .split("<path ")
        .skip(1)
        .filter(|path| !path.starts_with("id="))
        .filter_map(|path| {
            let value = |name: &str| Some(path.split_once(name)?.1.split_once('"')?.0);
            let rings: Vec<Vec<_>> = value("d=\"")?
                .split('M')
                .map(|ring| {
                    let mut numbers = ring
                        .trim_end_matches([' ', 'Z'])
                        .split_ascii_whitespace()
                        .filter_map(|number| number.parse::<f64>().ok());
                    // The file holds longitude + 180 and 90 - latitude.
                    std::iter::from_fn(|| Some((numbers.next()?, numbers.next()?)))
                        .map(|(x, y)| (90.0 - y, x - 180.0))
                        .collect::<Vec<_>>()
                })
                // Antarctica would only be a smear along the lower edge.
                .filter(|ring| ring.len() > 2 && ring.iter().any(|point| point.0 > -58.0))
                .map(|ring| ring.into_iter().map(project).collect())
                .collect();
            let points = || rings.iter().flatten();
            let edge = |pick: fn(&(f64, f64)) -> f64, best: fn(f64, f64) -> f64| {
                points().map(pick).reduce(best)
            };
            Some(Shape {
                country: value("data-country=\"").unwrap_or_default(),
                bounds: (
                    edge(|p| p.0, f64::min)?,
                    edge(|p| p.1, f64::min)?,
                    edge(|p| p.0, f64::max)?,
                    edge(|p| p.1, f64::max)?,
                ),
                rings,
            })
        })
        .collect()
});

/// Miller cylindrical: familiar shapes, without Mercator's vast polar regions.
fn project((latitude, longitude): (f64, f64)) -> (f64, f64) {
    let latitude = latitude.clamp(-84.0, 84.0).to_radians();
    (
        longitude.to_radians(),
        -1.25 * (FRAC_PI_4 + 0.4 * latitude).tan().ln(),
    )
}

/// Where the projected map lands on the canvas.
#[derive(Clone, Copy)]
struct View {
    scale: f64,
    left: f64,
    top: f64,
}

impl View {
    /// Puts `place` at `at`, with a degree of longitude `degree` pixels wide.
    fn new(place: (f64, f64), at: (f64, f64), degree: f64) -> Self {
        let scale = degree.to_degrees();
        let (x, y) = project(place);
        Self {
            scale,
            left: at.0 - x * scale,
            top: at.1 - y * scale,
        }
    }

    fn point(&self, place: (f64, f64)) -> (f64, f64) {
        let (x, y) = project(place);
        (self.left + x * self.scale, self.top + y * self.scale)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Progress,
    Protected,
}

struct Marker {
    place: (f64, f64),
    country: String,
    tone: Tone,
}

/// The part of the canvas between the heading and the view switch.
#[derive(Clone, Copy, Default, PartialEq)]
struct Stage {
    width: f64,
    top: f64,
    bottom: f64,
}

impl Stage {
    fn view(self, zoom: Option<(f64, f64)>) -> View {
        let middle = (self.width / 2.0, (self.top + self.bottom) / 2.0);
        if let Some(place) = zoom {
            let degree = 13.5 * (self.width / 900.0).max(0.1).sqrt();
            return View::new(place, middle, degree.clamp(11.0, 20.0));
        }
        let degree = (self.width / 360.0).min((self.bottom - self.top) / 110.0);
        View::new((18.0, 10.0), (middle.0, middle.1 + 16.0), degree.max(0.9))
    }
}

struct Inner {
    canvas: gtk::DrawingArea,
    label: gtk::Box,
    marker: RefCell<Option<Marker>>,
    exit: gtk::ToggleButton,
    stage: Cell<Stage>,
    above: gtk::Widget,
    below: gtk::Widget,
}

impl Inner {
    fn measure(&self) -> Stage {
        let edge = |widget: &gtk::Widget, pick: fn(&graphene::Rect) -> f32| {
            widget
                .compute_bounds(&self.canvas)
                .map_or(0.0, |bounds| f64::from(pick(&bounds)))
        };
        let top = edge(&self.above, |r| r.y() + r.height());
        let bottom = edge(&self.below, graphene::Rect::y);
        Stage {
            width: f64::from(self.canvas.width()),
            top,
            bottom: bottom.max(top),
        }
    }

    fn view(&self, stage: Stage) -> View {
        let marker = self.marker.borrow();
        stage.view(
            marker
                .as_ref()
                .filter(|_| self.exit.is_active())
                .map(|marker| marker.place),
        )
    }

    /// Beside the pin when there is room, otherwise under it.
    fn label_position(&self) -> Option<gdk::Rectangle> {
        let stage = self.measure();
        if self.stage.replace(stage) != stage {
            self.canvas.queue_draw();
        }
        let (x, y) = self.view(stage).point(self.marker.borrow().as_ref()?.place);
        let (_, size) = self.label.preferred_size();
        let (width, height) = (f64::from(size.width()), f64::from(size.height()));
        let limit = stage.width - 16.0;
        let (left, top) = if x + 40.0 + width <= limit {
            (x + 40.0, y - height / 2.0)
        } else if x - 40.0 - width >= 16.0 {
            (x - 40.0 - width, y - height / 2.0)
        } else {
            (x - width / 2.0, y + 36.0)
        };
        Some(gdk::Rectangle::new(
            left.min(limit - width).max(0.0) as i32,
            top.max(0.0) as i32,
            size.width(),
            size.height(),
        ))
    }

    fn draw(&self, cr: &cairo::Context) -> Result<(), cairo::Error> {
        let stage = self.measure();
        self.stage.set(stage);
        let view = self.view(stage);
        let marker = self.marker.borrow();
        let zoomed = marker.is_some() && self.exit.is_active();
        let colors = Colors::of(&self.canvas);
        let end = stage.bottom + 126.0;
        cr.rectangle(0.0, 0.0, stage.width, end);
        cr.clip();
        draw_land(
            cr,
            view,
            (stage.width, end),
            zoomed,
            &colors,
            marker.as_ref(),
        )?;
        if let Some(marker) = marker.as_ref() {
            draw_glow(cr, view.point(marker.place), &colors, marker.tone)?;
        }
        let top = stage.top;
        fade(
            cr,
            &colors.content,
            [(0.0, 1.0), (top * 0.55, 1.0), (top + 74.0, 0.0)],
        )?;
        fade(
            cr,
            &colors.content,
            [
                (stage.bottom - 102.0, 0.0),
                (stage.bottom + 80.0, 1.0),
                (end, 1.0),
            ],
        )?;
        if let Some(marker) = marker.as_ref() {
            draw_pin(cr, view.point(marker.place), &colors, marker.tone)?;
        }
        Ok(())
    }
}

pub struct ConnectionMap {
    /// The map with the dashboard laid over it.
    pub widget: gtk::Overlay,
    title: gtk::Label,
    coordinates: gtk::Label,
    world: gtk::ToggleButton,
    inner: Rc<Inner>,
}

/// The switch between the whole world and the VPN exit.
pub struct Views {
    pub widget: gtk::Box,
    world: gtk::ToggleButton,
    exit: gtk::ToggleButton,
}

impl Default for Views {
    fn default() -> Self {
        let world = gtk::ToggleButton::with_label("World");
        world.set_active(true);
        world.set_tooltip_text(Some("Show the whole world"));
        let exit = gtk::ToggleButton::with_label("VPN exit");
        exit.set_group(Some(&world));
        exit.set_sensitive(false);
        exit.set_tooltip_text(Some("Zoom to the VPN exit"));
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        widget.set_halign(gtk::Align::End);
        widget.add_css_class("map-views");
        widget.append(&world);
        widget.append(&exit);
        Self {
            widget,
            world,
            exit,
        }
    }
}

impl ConnectionMap {
    /// Lays `content` over the map, which shows between `above` and `views`.
    pub fn new(
        content: &impl IsA<gtk::Widget>,
        above: &impl IsA<gtk::Widget>,
        views: Views,
    ) -> Self {
        let canvas = gtk::DrawingArea::builder()
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let widget = gtk::Overlay::builder().child(&canvas).build();
        widget.add_overlay(content);
        widget.set_measure_overlay(content, true);

        let label = gtk::Box::new(gtk::Orientation::Vertical, 2);
        label.add_css_class("map-label");
        label.set_can_target(false);
        label.set_visible(false);
        let title = gtk::Label::builder().xalign(0.0).build();
        title.add_css_class("setting-name");
        label.append(&title);
        let coordinates = gtk::Label::builder().xalign(0.0).build();
        coordinates.add_css_class("subtitle");
        label.append(&coordinates);
        widget.add_overlay(&label);

        let inner = Rc::new(Inner {
            canvas,
            label,
            marker: RefCell::default(),
            exit: views.exit,
            stage: Cell::default(),
            above: above.clone().upcast(),
            below: views.widget.upcast(),
        });
        inner.canvas.set_draw_func({
            let inner = Rc::downgrade(&inner);
            move |_, cr, _, _| {
                if let Some(inner) = inner.upgrade()
                    && let Err(error) = inner.draw(cr)
                {
                    log::warn!("Could not draw the map: {error}");
                }
            }
        });
        // The label comes after the dashboard, so it is placed on a finished layout.
        widget.connect_get_child_position({
            let inner = Rc::downgrade(&inner);
            move |_, child| {
                let inner = inner.upgrade()?;
                if child == inner.label.upcast_ref::<gtk::Widget>() {
                    return inner.label_position();
                }
                if !inner.label.is_visible() {
                    inner.canvas.queue_draw();
                }
                None
            }
        });
        inner.exit.connect_toggled({
            let inner = Rc::downgrade(&inner);
            let widget = widget.downgrade();
            move |_| {
                if let (Some(inner), Some(widget)) = (inner.upgrade(), widget.upgrade()) {
                    inner.canvas.queue_draw();
                    widget.queue_allocate();
                }
            }
        });
        redraw_with_theme(&inner.canvas);
        Self {
            widget,
            title,
            coordinates,
            world: views.world,
            inner,
        }
    }

    /// The place a new tunnel is heading to.
    pub fn show_target(&self, server: &LogicalServer, caption: &str) {
        self.mark(server, caption, Tone::Progress);
    }

    /// The exit of the active tunnel.
    pub fn show_exit(&self, server: &LogicalServer, caption: &str) {
        self.mark(server, caption, Tone::Protected);
    }

    fn mark(&self, server: &LogicalServer, caption: &str, tone: Tone) {
        let Some(place) = exit_point(server) else {
            self.reset();
            return;
        };
        self.title.set_text(caption);
        self.coordinates.set_visible(false);
        if let Some((latitude, longitude)) = server.exit_coordinates() {
            let north_south = if latitude < 0.0 { 'S' } else { 'N' };
            let east_west = if longitude < 0.0 { 'W' } else { 'E' };
            self.coordinates.set_text(&format!(
                "{:.2}° {north_south} / {:.2}° {east_west}",
                latitude.abs(),
                longitude.abs()
            ));
            self.coordinates.set_visible(true);
        }
        let previous = self.inner.marker.replace(Some(Marker {
            place,
            country: server.exit_country.clone(),
            tone,
        }));
        self.inner.exit.set_sensitive(true);
        // Keep the view the user chose while this same tunnel was connecting.
        if previous.is_none_or(|marker| marker.place != place) {
            self.inner.exit.set_active(true);
        }
        self.inner.label.set_visible(true);
        self.inner.canvas.queue_draw();
        self.widget.queue_allocate();
    }

    pub fn reset(&self) {
        self.inner.marker.replace(None);
        self.inner.exit.set_sensitive(false);
        self.world.set_active(true);
        self.inner.label.set_visible(false);
        self.inner.canvas.queue_draw();
    }
}

/// The quiet world map at the top of the sign-in pages.
pub fn backdrop() -> gtk::DrawingArea {
    let canvas = gtk::DrawingArea::builder()
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    canvas.set_draw_func(|canvas, cr, width, _| {
        let width = f64::from(width);
        let view = View::new((24.0, 12.0), (width / 2.0, 120.0), (width / 360.0).max(2.1));
        let colors = Colors::of(canvas);
        let draw = || {
            cr.rectangle(0.0, 0.0, width, 300.0);
            cr.clip();
            cr.push_group();
            draw_land(cr, view, (width, 300.0), false, &colors, None)?;
            cr.pop_group_to_source()?;
            cr.paint_with_alpha(0.55)?;
            fade(
                cr,
                &colors.content,
                [(0.0, 0.0), (225.0, 1.0), (300.0, 1.0)],
            )
        };
        if let Err(error) = draw() {
            log::warn!("Could not draw the map: {error}");
        }
    });
    redraw_with_theme(&canvas);
    canvas
}

fn redraw_with_theme(canvas: &gtk::DrawingArea) {
    adw::StyleManager::default().connect_closure(
        "notify::dark",
        false,
        glib::closure_local!(
            #[watch]
            canvas,
            move |_: adw::StyleManager, _: glib::ParamSpec| canvas.queue_draw()
        ),
    );
}

fn exit_point(server: &LogicalServer) -> Option<(f64, f64)> {
    server.exit_coordinates().or_else(|| {
        COUNTRY_COORDINATES
            .get(server.exit_country.as_str())
            .copied()
    })
}

/// The stylesheet's colors, so the map always matches the widgets on it.
struct Colors {
    content: gdk::RGBA,
    land: gdk::RGBA,
    exit: gdk::RGBA,
    target: gdk::RGBA,
    protected: gdk::RGBA,
    progress: gdk::RGBA,
    glow: f64,
}

impl Colors {
    fn of(widget: &impl IsA<gtk::Widget>) -> Self {
        // GTK has no newer way to read a named color from a stylesheet.
        #[allow(deprecated)]
        let color = |name| {
            widget
                .style_context()
                .lookup_color(name)
                .unwrap_or(gdk::RGBA::TRANSPARENT)
        };
        Self {
            content: color("content"),
            land: color("map_land"),
            exit: color("map_exit"),
            target: color("map_target"),
            protected: color("protected"),
            progress: color("progress"),
            glow: if adw::StyleManager::default().is_dark() {
                0.22
            } else {
                0.15
            },
        }
    }

    fn tone(&self, tone: Tone) -> &gdk::RGBA {
        match tone {
            Tone::Progress => &self.progress,
            Tone::Protected => &self.protected,
        }
    }
}

fn set_color(cr: &cairo::Context, color: &gdk::RGBA, alpha: f64) {
    cr.set_source_rgba(
        color.red().into(),
        color.green().into(),
        color.blue().into(),
        f64::from(color.alpha()) * alpha,
    );
}

fn add_stop(gradient: &cairo::Gradient, offset: f64, color: &gdk::RGBA, alpha: f64) {
    gradient.add_color_stop_rgba(
        offset,
        color.red().into(),
        color.green().into(),
        color.blue().into(),
        alpha,
    );
}

fn draw_land(
    cr: &cairo::Context,
    view: View,
    (width, height): (f64, f64),
    zoomed: bool,
    colors: &Colors,
    marker: Option<&Marker>,
) -> Result<(), cairo::Error> {
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_width(if zoomed { 1.0 } else { 0.6 });
    // Repeat across the antimeridian so islands near ±180° stay in view.
    let turns: &[f64] = if zoomed { &[-TAU, 0.0, TAU] } else { &[0.0] };
    for turn in turns {
        let x = |value: f64| view.left + (value + turn) * view.scale;
        let y = |value: f64| view.top + value * view.scale;
        for shape in SHAPES.iter() {
            let (left, top, right, bottom) = shape.bounds;
            if x(right) < 0.0 || x(left) > width || y(bottom) < 0.0 || y(top) > height {
                continue;
            }
            cr.new_path();
            for ring in &shape.rings {
                for point in ring {
                    cr.line_to(x(point.0), y(point.1));
                }
                cr.close_path();
                cr.new_sub_path();
            }
            let color = match marker {
                Some(marker) if marker.country == shape.country => match marker.tone {
                    Tone::Progress => &colors.target,
                    Tone::Protected => &colors.exit,
                },
                _ => &colors.land,
            };
            set_color(cr, color, 1.0);
            cr.fill_preserve()?;
            set_color(cr, &colors.content, 1.0);
            cr.stroke()?;
        }
    }
    Ok(())
}

/// Blends the map into the page. Stops are (height, opacity), from top to bottom;
/// the first and last opacity continue past the ends.
fn fade(
    cr: &cairo::Context,
    color: &gdk::RGBA,
    stops: [(f64, f64); 3],
) -> Result<(), cairo::Error> {
    let (start, end) = (stops[0].0, stops[2].0);
    let gradient = cairo::LinearGradient::new(0.0, start, 0.0, end);
    for (y, alpha) in stops {
        add_stop(
            &gradient,
            (y - start) / (end - start).max(1.0),
            color,
            alpha,
        );
    }
    cr.set_source(&gradient)?;
    cr.paint()
}

fn draw_glow(
    cr: &cairo::Context,
    (x, y): (f64, f64),
    colors: &Colors,
    tone: Tone,
) -> Result<(), cairo::Error> {
    let gradient = cairo::RadialGradient::new(x, y, 0.0, x, y, 520.0);
    for (offset, alpha) in [(0.0, colors.glow), (0.45, colors.glow * 0.36), (1.0, 0.0)] {
        add_stop(&gradient, offset, colors.tone(tone), alpha);
    }
    cr.set_source(&gradient)?;
    cr.paint()
}

fn draw_pin(
    cr: &cairo::Context,
    (x, y): (f64, f64),
    colors: &Colors,
    tone: Tone,
) -> Result<(), cairo::Error> {
    let color = colors.tone(tone);
    for (radius, color, alpha) in [
        (52.0, color, 0.08),
        (28.0, color, 0.18),
        (10.0, &colors.content, 1.0),
        (6.0, color, 1.0),
    ] {
        cr.new_path();
        cr.arc(x, y, radius, 0.0, TAU);
        set_color(cr, color, alpha);
        cr.fill()?;
    }
    Ok(())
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

    #[test]
    fn every_country_outline_holds_that_countrys_fallback_position() {
        let coded: Vec<_> = SHAPES.iter().filter(|s| !s.country.is_empty()).collect();
        assert!(coded.len() > 230, "{} outlines", coded.len());
        for shape in coded {
            let place = COUNTRY_COORDINATES[shape.country];
            let (x, y) = project(place);
            let (left, top, right, bottom) = shape.bounds;
            // Small islands are drawn coarsely, so allow about a degree.
            let slack = 0.02;
            assert!(
                (left - slack..=right + slack).contains(&x)
                    && (top - slack..=bottom + slack).contains(&y),
                "{} is not at {place:?}",
                shape.country
            );
        }
    }

    #[test]
    fn views_center_the_exit_and_fit_the_world() {
        let stage = Stage {
            width: 900.0,
            top: 126.0,
            bottom: 474.0,
        };
        let athens = (37.98, 23.73);
        let (x, y) = stage.view(Some(athens)).point(athens);
        assert!((x - 450.0).abs() < 1e-6 && (y - 300.0).abs() < 1e-6);
        let world = stage.view(None);
        assert!(world.point((0.0, -170.0)).0 >= 0.0 && world.point((0.0, 180.0)).0 <= 926.0);
        assert!(world.point((60.0, 0.0)).1 < world.point((-30.0, 0.0)).1);
    }
}
