//! The menu bar icon: a battery filled to the Pocket's level, drawn as a template image
//! (black on transparent, which macOS tints to fit a light or dark menu bar).

/// Pixel size: 26 x 18 points at 2x.
pub const WIDTH: u32 = 52;
pub const HEIGHT: u32 = 36;

/// Body and tip, in pixels: `x0..x1`, `y0..y1`.
const BODY: (u32, u32, u32, u32) = (2, 44, 7, 29);
const TIP: (u32, u32, u32, u32) = (45, 49, 13, 23);
const STROKE: u32 = 3;
const GAP: u32 = 2;

/// What the icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    /// The battery at this percent.
    Level(u8),
    /// Never seen: an empty outline with a dash.
    Unknown,
}

/// The icon's RGBA pixels, `WIDTH * HEIGHT * 4` bytes.
pub fn render(face: Face) -> Vec<u8> {
    let mut canvas = Canvas::new();
    let (x0, x1, y0, y1) = BODY;
    canvas.frame(x0, x1, y0, y1, STROKE);
    let (tx0, tx1, ty0, ty1) = TIP;
    canvas.fill(tx0, tx1, ty0, ty1);
    let inner = (
        x0 + STROKE + GAP,
        x1 - STROKE - GAP,
        y0 + STROKE + GAP,
        y1 - STROKE - GAP,
    );
    match face {
        Face::Level(percent) => {
            let width = fill_width(percent, inner.1 - inner.0);
            canvas.fill(inner.0, inner.0 + width, inner.2, inner.3);
        }
        Face::Unknown => {
            let middle = u32::midpoint(inner.2, inner.3);
            let centre = u32::midpoint(inner.0, inner.1);
            canvas.fill(centre - 5, centre + 5, middle - 1, middle + 2);
        }
    }
    canvas.pixels
}

/// How many pixels of `full` show `percent`: never none, so an almost flat battery still
/// shows a sliver, and only a full one fills the body.
pub fn fill_width(percent: u8, full: u32) -> u32 {
    let percent = u32::from(percent.min(100));
    (full * percent).div_ceil(100).clamp(2, full)
}

struct Canvas {
    pixels: Vec<u8>,
}

impl Canvas {
    fn new() -> Self {
        Self {
            pixels: vec![0; (WIDTH * HEIGHT * 4) as usize],
        }
    }

    fn fill(&mut self, x0: u32, x1: u32, y0: u32, y1: u32) {
        for y in y0..y1.min(HEIGHT) {
            for x in x0..x1.min(WIDTH) {
                let at = ((y * WIDTH + x) * 4) as usize;
                self.pixels[at..at + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }

    fn frame(&mut self, x0: u32, x1: u32, y0: u32, y1: u32, stroke: u32) {
        self.fill(x0, x1, y0, y0 + stroke);
        self.fill(x0, x1, y1 - stroke, y1);
        self.fill(x0, x0 + stroke, y0, y1);
        self.fill(x1 - stroke, x1, y0, y1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opaque(pixels: &[u8], x: u32, y: u32) -> bool {
        pixels[((y * WIDTH + x) * 4 + 3) as usize] == 255
    }

    /// Opaque pixels along the body's middle row, inside the outline.
    fn filled(pixels: &[u8]) -> usize {
        let (x0, x1, y0, y1) = BODY;
        let y = u32::midpoint(y0, y1);
        (x0 + STROKE + GAP..x1 - STROKE - GAP)
            .filter(|&x| opaque(pixels, x, y))
            .count()
    }

    #[test]
    fn the_fill_follows_the_level() {
        let levels = [0, 5, 25, 50, 75, 100].map(|p| filled(&render(Face::Level(p))));
        assert!(levels.windows(2).all(|w| w[0] <= w[1]), "{levels:?}");
        assert_eq!(levels[0], 2, "an empty battery still shows a sliver");
        let (x0, x1, ..) = BODY;
        assert_eq!(levels[5], (x1 - x0 - 2 * (STROKE + GAP)) as usize);
        assert!(levels[3] > levels[5] / 2 - 2 && levels[3] < levels[5] / 2 + 2);
    }

    #[test]
    fn levels_above_a_hundred_are_full() {
        assert_eq!(render(Face::Level(255)), render(Face::Level(100)));
    }

    #[test]
    fn the_icon_is_a_black_template() {
        let pixels = render(Face::Level(60));
        assert_eq!(pixels.len(), (WIDTH * HEIGHT * 4) as usize);
        assert!(
            pixels
                .chunks(4)
                .all(|p| p == [0, 0, 0, 0] || p == [0, 0, 0, 255])
        );
        let (_, _, ty0, ty1) = TIP;
        assert!(opaque(&pixels, TIP.0, u32::midpoint(ty0, ty1)), "has a tip");
    }

    #[test]
    fn an_unknown_level_is_an_outline_with_a_dash() {
        let pixels = render(Face::Unknown);
        let dash = filled(&pixels);
        assert!(dash > 0 && dash < 12, "{dash}");
    }
}
