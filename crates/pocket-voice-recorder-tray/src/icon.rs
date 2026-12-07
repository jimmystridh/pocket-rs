//! The menu bar icon: the Pocket itself, a landscape card with its button on top and its
//! LED at the left, filled from the bottom to its battery level. It is a template image
//! (black with alpha), which macOS tints to fit a light or dark menu bar.

/// Pixel size: 26 x 18 points at 2x.
pub const WIDTH: u32 = 52;
pub const HEIGHT: u32 = 36;

/// The card's outline, in pixels.
const BODY: Rect = Rect {
    x0: 2.0,
    y0: 9.0,
    x1: 50.0,
    y1: 34.0,
    radius: 7.0,
};
const STROKE: f32 = 3.0;
/// Between the outline and the fill.
const GAP: f32 = 2.0;
/// The side button, standing up from the top edge.
const BUTTON: Rect = Rect {
    x0: 18.0,
    y0: 5.0,
    x1: 28.0,
    y1: 10.0,
    radius: 1.5,
};
/// The LED: centre and radius.
const LED: (f32, f32, f32) = (11.5, 18.5, 2.4);
/// The thinnest fill shown, so an almost flat battery still shows.
const MIN_FILL: f32 = 1.5;
/// Samples per pixel side, for smooth edges.
const SAMPLES: u32 = 4;

/// What the icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    /// The battery at this percent.
    Level(u8),
    /// Never seen: the outline and LED, no fill.
    Unknown,
}

/// The icon's RGBA pixels, `WIDTH * HEIGHT * 4` bytes.
pub fn render(face: Face) -> Vec<u8> {
    let fill_top = match face {
        Face::Level(percent) => Some(fill_top(percent)),
        Face::Unknown => None,
    };
    let mut pixels = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let mut hits = 0;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    hits += u32::from(ink(px, py, fill_top));
                }
            }
            let alpha = (hits * 255 / (SAMPLES * SAMPLES)) as u8;
            pixels.extend_from_slice(&[0, 0, 0, alpha]);
        }
    }
    pixels
}

/// Where the fill starts for `percent`: the fill reaches from there to the bottom.
fn fill_top(percent: u8) -> f32 {
    let inner = BODY.inset(STROKE + GAP);
    let height = inner.y1 - inner.y0;
    let filled = (height * f32::from(percent.min(100)) / 100.0).max(MIN_FILL);
    inner.y1 - filled
}

/// Whether the point is drawn.
fn ink(px: f32, py: f32, fill_top: Option<f32>) -> bool {
    let frame = BODY.contains(px, py) && !BODY.inset(STROKE).contains(px, py);
    let button = BUTTON.contains(px, py);
    let filled = fill_top.is_some_and(|top| py >= top && BODY.inset(STROKE + GAP).contains(px, py));
    let (cx, cy, r) = LED;
    let led = (px - cx).powi(2) + (py - cy).powi(2) <= r * r;
    // The LED shows as a dot above the fill and as a hole in it.
    frame || button || (filled != led)
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
}

impl Rect {
    fn inset(self, by: f32) -> Self {
        Self {
            x0: self.x0 + by,
            y0: self.y0 + by,
            x1: self.x1 - by,
            y1: self.y1 - by,
            radius: (self.radius - by).max(0.0),
        }
    }

    fn contains(self, px: f32, py: f32) -> bool {
        if px < self.x0 || px > self.x1 || py < self.y0 || py > self.y1 {
            return false;
        }
        let r = self.radius;
        let nx = px.clamp(self.x0 + r, self.x1 - r);
        let ny = py.clamp(self.y0 + r, self.y1 - r);
        (px - nx).powi(2) + (py - ny).powi(2) <= r * r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(pixels: &[u8], x: u32, y: u32) -> u8 {
        pixels[((y * WIDTH + x) * 4 + 3) as usize]
    }

    /// Mostly opaque pixels down a column right of the LED, inside the outline.
    fn filled(pixels: &[u8]) -> usize {
        let inner = BODY.inset(STROKE + GAP);
        (inner.y0 as u32..inner.y1 as u32)
            .filter(|&y| alpha(pixels, 30, y) > 127)
            .count()
    }

    #[test]
    fn the_fill_rises_with_the_level() {
        let levels = [0, 10, 25, 50, 75, 100].map(|p| filled(&render(Face::Level(p))));
        assert!(levels.windows(2).all(|w| w[0] <= w[1]), "{levels:?}");
        assert!(levels[0] < levels[3] && levels[3] < levels[5], "{levels:?}");
        assert!(levels[0] >= 1, "an empty battery still shows a sliver");
        let inner = BODY.inset(STROKE + GAP);
        assert_eq!(levels[5], (inner.y1 - inner.y0) as usize, "full is full");
    }

    #[test]
    fn the_led_is_a_dot_above_the_fill_and_a_hole_in_it() {
        let (cx, cy, _) = LED;
        let (x, y) = (cx as u32, cy as u32);
        assert_eq!(alpha(&render(Face::Level(10)), x, y), 255);
        assert_eq!(alpha(&render(Face::Unknown), x, y), 255);
        assert_eq!(alpha(&render(Face::Level(100)), x, y), 0);
    }

    #[test]
    fn an_unknown_level_has_no_fill() {
        assert_eq!(filled(&render(Face::Unknown)), 0);
    }

    #[test]
    fn it_has_an_outline_and_a_button() {
        let pixels = render(Face::Level(50));
        assert_eq!(alpha(&pixels, 30, BODY.y0 as u32 + 1), 255, "top edge");
        assert_eq!(alpha(&pixels, 23, 6), 255, "button");
        assert_eq!(alpha(&pixels, 10, 6), 0, "nothing beside the button");
        assert!(alpha(&pixels, 2, 9) < 128, "rounded corner");
    }

    #[test]
    fn levels_above_a_hundred_are_full() {
        assert_eq!(render(Face::Level(255)), render(Face::Level(100)));
    }

    #[test]
    fn the_icon_is_a_black_template() {
        let pixels = render(Face::Level(60));
        assert_eq!(pixels.len(), (WIDTH * HEIGHT * 4) as usize);
        assert!(pixels.chunks(4).all(|p| p[..3] == [0, 0, 0]));
        assert!(
            pixels.chunks(4).any(|p| p[3] > 0 && p[3] < 255),
            "smooth edges"
        );
    }
}
