//! The menu bar icon: the Pocket itself, a landscape card with its button on top and its
//! LED at the left, filled from the bottom to its battery level.
//!
//! Idle and out of reach it is a template image (black with alpha), which macOS tints to
//! fit the menu bar; out of reach it is faint and empty. Recording, its LED is lit a dark,
//! matte red, and paused an amber: a template cannot carry colour, so then the card is
//! drawn in black or white to suit the menu bar.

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
/// The LED when dark: centre and radius.
const LED: (f32, f32, f32) = (11.5, 18.5, 2.4);
/// The LED when lit, larger so its colour reads: centre and radius.
const LIT_LED: (f32, f32, f32) = (13.0, 21.5, 4.5);
/// Clear space around the lit LED.
const LIT_LED_MARGIN: f32 = 1.5;
/// The thinnest fill shown, so an almost flat battery still shows.
const MIN_FILL: f32 = 1.5;
/// Samples per pixel side, for smooth edges.
const SAMPLES: u32 = 4;
/// A very dark, matte red: recording.
pub const RECORDING_RED: [u8; 3] = [0x7a, 0x14, 0x14];
/// A dull amber: paused.
pub const PAUSED_AMBER: [u8; 3] = [0xa8, 0x6a, 0x0c];
/// How strongly the card shows while the Pocket is out of reach.
const FAINT: u32 = 40;

/// What the Pocket is doing, as the icon shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// Connected and not recording.
    Idle,
    /// Recording: the LED lit red.
    Recording,
    /// Paused: the LED lit amber.
    Paused,
    /// Not connected: faint, no fill.
    Offline,
}

/// What the icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Face {
    /// The battery, if known.
    pub level: Option<u8>,
    pub look: Look,
}

impl Face {
    /// Whether macOS should tint it to the menu bar: only the faces without colour.
    pub fn is_template(self) -> bool {
        matches!(self.look, Look::Idle | Look::Offline)
    }

    fn lit(self) -> Option<[u8; 3]> {
        match self.look {
            Look::Recording => Some(RECORDING_RED),
            Look::Paused => Some(PAUSED_AMBER),
            Look::Idle | Look::Offline => None,
        }
    }
}

/// What colour the card of a coloured face is drawn in, to suit the menu bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    /// Black, for a light menu bar.
    Dark,
    /// White, for a dark menu bar.
    Light,
}

/// The icon's RGBA pixels, `WIDTH * HEIGHT * 4` bytes.
pub fn render(face: Face, ink: Ink) -> Vec<u8> {
    let fill_top = match face.look {
        Look::Offline => None,
        _ => face.level.map(fill_top),
    };
    let lit = face.lit();
    let card = match (lit, ink) {
        (None, _) | (Some(_), Ink::Dark) => [0, 0, 0],
        (Some(_), Ink::Light) => [255, 255, 255],
    };
    let strength = if face.look == Look::Offline {
        FAINT
    } else {
        100
    };
    let total = SAMPLES * SAMPLES;
    let mut pixels = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let (mut card_hits, mut led_hits) = (0, 0);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    match lit {
                        Some(_) if in_lit_led(px, py, 0.0) => led_hits += 1,
                        Some(_) => card_hits += u32::from(lit_ink(px, py, fill_top)),
                        None => card_hits += u32::from(dark_led_ink(px, py, fill_top)),
                    }
                }
            }
            let hits = card_hits + led_hits;
            let alpha = (hits * 255 * strength / (total * 100)) as u8;
            let colour = match (lit, hits) {
                (_, 0) => [0, 0, 0],
                (Some(led), _) => blend(card, card_hits, led, led_hits),
                (None, _) => card,
            };
            pixels.extend_from_slice(&[colour[0], colour[1], colour[2], alpha]);
        }
    }
    pixels
}

fn blend(a: [u8; 3], a_hits: u32, b: [u8; 3], b_hits: u32) -> [u8; 3] {
    let total = a_hits + b_hits;
    std::array::from_fn(|i| ((u32::from(a[i]) * a_hits + u32::from(b[i]) * b_hits) / total) as u8)
}

/// Where the fill starts for `percent`: the fill reaches from there to the bottom.
fn fill_top(percent: u8) -> f32 {
    let inner = BODY.inset(STROKE + GAP);
    let height = inner.y1 - inner.y0;
    let filled = (height * f32::from(percent.min(100)) / 100.0).max(MIN_FILL);
    inner.y1 - filled
}

fn frame_or_button(px: f32, py: f32) -> bool {
    let frame = BODY.contains(px, py) && !BODY.inset(STROKE).contains(px, py);
    frame || BUTTON.contains(px, py)
}

fn filled(px: f32, py: f32, fill_top: Option<f32>) -> bool {
    fill_top.is_some_and(|top| py >= top && BODY.inset(STROKE + GAP).contains(px, py))
}

/// Whether the point is drawn, with the LED dark.
fn dark_led_ink(px: f32, py: f32, fill_top: Option<f32>) -> bool {
    let (cx, cy, r) = LED;
    let led = (px - cx).powi(2) + (py - cy).powi(2) <= r * r;
    // The dark LED shows as a dot above the fill and as a hole in it.
    frame_or_button(px, py) || (filled(px, py, fill_top) != led)
}

/// Whether the card is drawn at the point, with the LED lit: the fill keeps clear of it.
fn lit_ink(px: f32, py: f32, fill_top: Option<f32>) -> bool {
    frame_or_button(px, py) || (filled(px, py, fill_top) && !in_lit_led(px, py, LIT_LED_MARGIN))
}

fn in_lit_led(px: f32, py: f32, margin: f32) -> bool {
    let (cx, cy, r) = LIT_LED;
    (px - cx).powi(2) + (py - cy).powi(2) <= (r + margin).powi(2)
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

    fn idle(level: u8) -> Face {
        Face {
            level: Some(level),
            look: Look::Idle,
        }
    }

    fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
        let at = ((y * WIDTH + x) * 4) as usize;
        [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
    }

    fn alpha(pixels: &[u8], x: u32, y: u32) -> u8 {
        pixel(pixels, x, y)[3]
    }

    /// Mostly opaque pixels down a column right of the LED, inside the outline.
    fn filled_rows(pixels: &[u8]) -> usize {
        let inner = BODY.inset(STROKE + GAP);
        (inner.y0 as u32..inner.y1 as u32)
            .filter(|&y| alpha(pixels, 30, y) > 127)
            .count()
    }

    #[test]
    fn the_fill_rises_with_the_level() {
        let levels = [0, 10, 25, 50, 75, 100].map(|p| filled_rows(&render(idle(p), Ink::Dark)));
        assert!(levels.windows(2).all(|w| w[0] <= w[1]), "{levels:?}");
        assert!(levels[0] < levels[3] && levels[3] < levels[5], "{levels:?}");
        assert!(levels[0] >= 1, "an empty battery still shows a sliver");
        let inner = BODY.inset(STROKE + GAP);
        assert_eq!(levels[5], (inner.y1 - inner.y0) as usize, "full is full");
    }

    #[test]
    fn the_dark_led_is_a_dot_above_the_fill_and_a_hole_in_it() {
        let (cx, cy, _) = LED;
        let (x, y) = (cx as u32, cy as u32);
        assert_eq!(alpha(&render(idle(10), Ink::Dark), x, y), 255);
        let unknown = Face {
            level: None,
            look: Look::Idle,
        };
        assert_eq!(alpha(&render(unknown, Ink::Dark), x, y), 255);
        assert_eq!(alpha(&render(idle(100), Ink::Dark), x, y), 0);
    }

    #[test]
    fn it_has_an_outline_and_a_button() {
        let pixels = render(idle(50), Ink::Dark);
        assert_eq!(alpha(&pixels, 30, BODY.y0 as u32 + 1), 255, "top edge");
        assert_eq!(alpha(&pixels, 23, 6), 255, "button");
        assert_eq!(alpha(&pixels, 10, 6), 0, "nothing beside the button");
        assert!(alpha(&pixels, 2, 9) < 128, "rounded corner");
    }

    #[test]
    fn levels_above_a_hundred_are_full() {
        assert_eq!(render(idle(255), Ink::Dark), render(idle(100), Ink::Dark));
    }

    #[test]
    fn idle_is_a_black_template() {
        let face = idle(60);
        assert!(face.is_template());
        let pixels = render(face, Ink::Light);
        assert_eq!(pixels.len(), (WIDTH * HEIGHT * 4) as usize);
        assert!(pixels.chunks(4).all(|p| p[..3] == [0, 0, 0]));
        assert!(
            pixels.chunks(4).any(|p| p[3] > 0 && p[3] < 255),
            "smooth edges"
        );
    }

    #[test]
    fn out_of_reach_it_is_faint_and_empty() {
        let face = Face {
            level: Some(90),
            look: Look::Offline,
        };
        assert!(face.is_template());
        let pixels = render(face, Ink::Dark);
        assert_eq!(filled_rows(&pixels), 0);
        let edge = alpha(&pixels, 30, BODY.y0 as u32 + 1);
        assert!(edge > 0 && edge < 128, "{edge}");
    }

    #[test]
    fn recording_lights_the_led_dark_red_in_a_clear_ring() {
        let face = Face {
            level: Some(100),
            look: Look::Recording,
        };
        assert!(!face.is_template());
        let (cx, cy, r) = LIT_LED;
        for ink in [Ink::Dark, Ink::Light] {
            let pixels = render(face, ink);
            let [red, green, blue, a] = pixel(&pixels, cx as u32, cy as u32);
            assert_eq!([red, green, blue, a], [0x7a, 0x14, 0x14, 255]);
            let ring = pixel(&pixels, cx as u32, (cy - r - 1.0) as u32);
            assert_eq!(ring[3], 0, "clear around the LED, in the full fill");
        }
    }

    #[test]
    fn a_coloured_card_is_drawn_to_suit_the_menu_bar() {
        let face = Face {
            level: Some(50),
            look: Look::Paused,
        };
        let edge = |ink| pixel(&render(face, ink), 30, BODY.y0 as u32 + 1);
        assert_eq!(edge(Ink::Dark), [0, 0, 0, 255]);
        assert_eq!(edge(Ink::Light), [255, 255, 255, 255]);
        let (cx, cy, _) = LIT_LED;
        let led = pixel(&render(face, Ink::Light), cx as u32, cy as u32);
        assert_eq!(led[..3], PAUSED_AMBER);
    }
}
