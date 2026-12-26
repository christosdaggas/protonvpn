//! Country flags from the flag-icons project (MIT, see assets/flags-LICENSE).
use gtk::gdk_pixbuf::Pixbuf;
use gtk::{gdk, prelude::*};
use gtk4 as gtk;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::LazyLock;

// One picture holds every flag at twice its size on screen, 16 to a row, in the
// order of countries.tsv.
const COLUMNS: usize = 16;
const WIDTH: i32 = 56;
const HEIGHT: i32 = 42;

static POSITIONS: LazyLock<HashMap<&str, usize>> = LazyLock::new(|| {
    include_str!("../assets/countries.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .enumerate()
        .map(|(position, (code, _))| (code, position))
        .collect()
});

thread_local! {
    static SHEET: Option<Pixbuf> =
        Pixbuf::from_read(Cursor::new(include_bytes!("../assets/flags.png")))
            .inspect_err(|error| log::warn!("Could not load the flags: {error}"))
            .ok();
    static FLAGS: RefCell<HashMap<usize, gdk::Texture>> = RefCell::default();
}

fn texture(code: &str) -> Option<gdk::Texture> {
    let position = *POSITIONS.get(code)?;
    if let Some(flag) = FLAGS.with_borrow(|flags| flags.get(&position).cloned()) {
        return Some(flag);
    }
    let (column, row) = (position % COLUMNS, position / COLUMNS);
    let flag = SHEET.with(|sheet| {
        let sheet = sheet.as_ref()?;
        let (x, y) = (column as i32 * WIDTH, row as i32 * HEIGHT);
        (x + WIDTH <= sheet.width() && y + HEIGHT <= sheet.height())
            .then(|| gdk::Texture::for_pixbuf(&sheet.new_subpixbuf(x, y, WIDTH, HEIGHT)))
    })?;
    FLAGS.with_borrow_mut(|flags| flags.insert(position, flag.clone()));
    Some(flag)
}

/// A flag beside the name of its country, so it has no name of its own.
pub fn image(code: &str) -> gtk::Image {
    let image = gtk::Image::builder()
        .pixel_size(WIDTH / 2)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    image.add_css_class("flag");
    set(&image, code);
    image
}

pub fn set(image: &gtk::Image, code: &str) {
    image.set_paintable(texture(code).as_ref());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_country_has_its_own_flag_on_the_sheet() {
        let sheet = Pixbuf::from_read(Cursor::new(include_bytes!("../assets/flags.png"))).unwrap();
        assert_eq!(sheet.width(), COLUMNS as i32 * WIDTH);
        assert_eq!(
            sheet.height(),
            POSITIONS.len().div_ceil(COLUMNS) as i32 * HEIGHT
        );
        let pixels = |code: &str| {
            let (x, y) = (POSITIONS[code] % COLUMNS, POSITIONS[code] / COLUMNS);
            let flag = sheet.new_subpixbuf(x as i32 * WIDTH, y as i32 * HEIGHT, WIDTH, HEIGHT);
            // The middle of the left, central and right thirds.
            [9, 28, 47].map(|x| {
                let at = 21 * flag.rowstride() as usize + x * flag.n_channels() as usize;
                let bytes = flag.read_pixel_bytes();
                <[u8; 3]>::try_from(&bytes[at..at + 3]).unwrap()
            })
        };
        let [blue, white, red] = pixels("FR");
        assert!(blue[2] > 2 * blue[0] && white.iter().all(|c| *c > 240) && red[0] > 2 * red[2]);
        let [left, center, right] = pixels("JP");
        assert!(left == right && left.iter().all(|c| *c > 240) && center[0] > 2 * center[1]);
        assert_eq!(pixels("UK"), pixels("GB"));
    }
}
