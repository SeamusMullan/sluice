//! The equaliser's curve and handles.
//!
//! Drag a handle to set frequency and gain, scroll over it to change Q,
//! right-click it to reset its gain.

use iced::widget::canvas::{Frame, Path, Stroke};
use iced::{Color, Point, Rectangle, alignment};
use sluice_dsp::Equaliser;
use sluice_dsp::eq::{self, Band};

use crate::flow::label;
use crate::meter::SAMPLE_RATE;
use crate::rack::Edit;
use crate::theme;

const GRAB_RADIUS: f32 = 20.0;
/// Keeps the ±18 dB extremes clear of the name and the edges.
const MARGIN: f32 = 64.0;

fn gain_to_y(gain_db: f32, area: Rectangle) -> f32 {
    area.center_y() - gain_db / eq::MAX_GAIN_DB * (area.height / 2.0 - MARGIN)
}

fn y_to_gain(y: f32, area: Rectangle) -> f32 {
    (area.center_y() - y) / (area.height / 2.0 - MARGIN).max(1.0) * eq::MAX_GAIN_DB
}

pub fn handle(band: &Band, area: Rectangle) -> Point {
    Point::new(
        area.x + eq::freq_to_x(band.freq) * area.width,
        gain_to_y(band.gain_db, area),
    )
}

pub fn band_at(eq: &Equaliser, position: Point, area: Rectangle) -> Option<usize> {
    eq.bands
        .iter()
        .enumerate()
        .map(|(i, band)| (i, handle(band, area).distance(position)))
        .filter(|(_, distance)| *distance <= GRAB_RADIUS)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

pub fn drag(eq: &Equaliser, band: usize, position: Point, area: Rectangle) -> Option<Edit> {
    let x = (position.x - area.x) / area.width.max(1.0);
    let moved = Band {
        freq: eq::x_to_freq(x.clamp(0.0, 1.0)),
        gain_db: y_to_gain(position.y, area),
        ..*eq.bands.get(band)?
    };
    Some(Edit::Band(band, moved))
}

pub fn scroll(eq: &Equaliser, band: usize, steps: f32) -> Option<Edit> {
    let band_now = *eq.bands.get(band)?;
    let q = band_now.q * 1.12f32.powf(steps);
    Some(Edit::Band(band, Band { q, ..band_now }))
}

pub fn reset(eq: &Equaliser, band: usize) -> Option<Edit> {
    let band_now = *eq.bands.get(band)?;
    let gain_db = 0.0;
    Some(Edit::Band(
        band,
        Band {
            gain_db,
            ..band_now
        },
    ))
}

/// `detail` runs from 0, only the curve, to 1, everything needed for editing.
pub fn draw(
    frame: &mut Frame,
    eq: &Equaliser,
    selected: usize,
    active: Option<usize>,
    area: Rectangle,
    detail: f32,
) {
    let grid = Color::WHITE.scale_alpha(0.07 * detail);
    let faint = Color::WHITE.scale_alpha(0.5 * detail);
    let (right, bottom) = (area.x + area.width, area.y + area.height);

    if detail > 0.01 {
        for (freq, name) in [(100.0, "100"), (1_000.0, "1k"), (10_000.0, "10k")] {
            let x = area.x + eq::freq_to_x(freq) * area.width;
            frame.stroke(
                &Path::line(Point::new(x, area.y), Point::new(x, bottom)),
                Stroke::default().with_color(grid),
            );
            let at = Point::new(x + 6.0, bottom - 14.0);
            frame.fill_text(label(name, at, 11.0, faint, alignment::Horizontal::Left));
        }
        for gain in [-12.0f32, -6.0, 0.0, 6.0, 12.0] {
            let y = gain_to_y(gain, area);
            frame.stroke(
                &Path::line(Point::new(area.x, y), Point::new(right, y)),
                Stroke::default().with_color(grid),
            );
            let name = if gain == 0.0 {
                "0 dB".into()
            } else {
                format!("{gain:+.0}")
            };
            let at = Point::new(right - 10.0, y - 8.0);
            frame.fill_text(label(name, at, 11.0, faint, alignment::Horizontal::Right));
        }
    }

    let curve = Path::new(|path| {
        let steps = (area.width / 3.0).max(2.0) as usize;
        for step in 0..=steps {
            let x = step as f32 / steps as f32;
            let gain = eq::total_response_db(&eq.bands, eq::x_to_freq(x), SAMPLE_RATE);
            let y = gain_to_y(gain, area).clamp(area.y, bottom);
            let point = Point::new(area.x + x * area.width, y);
            if step == 0 {
                path.move_to(point);
            } else {
                path.line_to(point);
            }
        }
    });
    for (width, alpha) in [(9.0, 0.07), (5.0, 0.12), (2.0, 0.95)] {
        frame.stroke(
            &curve,
            Stroke::default()
                .with_width(width)
                .with_color(theme::FOAM.scale_alpha(alpha * (0.7 + 0.3 * detail))),
        );
    }

    if detail > 0.01 {
        for (i, band) in eq.bands.iter().enumerate() {
            let (active, selected) = (active == Some(i), selected == i);
            theme::handle(frame, handle(band, area), selected, active, detail);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::Size;
    use sluice_dsp::eq::Shape;

    const AREA: Rectangle = Rectangle {
        x: 90.0,
        y: 18.0,
        width: 800.0,
        height: 500.0,
    };

    fn eq(freqs: &[f32]) -> Equaliser {
        let bands = freqs.iter().map(|f| Band::new(Shape::Peak, *f, 3.0, 1.0));
        Equaliser::new(bands.collect(), SAMPLE_RATE)
    }

    #[test]
    fn dropping_a_handle_where_it_is_changes_nothing() {
        let eq = eq(&[1_000.0]);
        let at = handle(&eq.bands[0], AREA);
        let Some(Edit::Band(0, band)) = drag(&eq, 0, at, AREA) else {
            panic!("dragging edits the band");
        };
        assert!((band.freq - 1_000.0).abs() < 0.5);
        assert!((band.gain_db - 3.0).abs() < 1e-3);
    }

    #[test]
    fn picks_the_nearest_handle_in_reach() {
        let eq = eq(&[1_000.0, 1_050.0]);
        let second = handle(&eq.bands[1], AREA);
        assert_eq!(band_at(&eq, second, AREA), Some(1));
        assert_eq!(band_at(&eq, Point::ORIGIN, AREA), None);
    }

    #[test]
    fn a_collapsed_area_is_harmless() {
        let eq = eq(&[1_000.0]);
        let flat = Rectangle::with_size(Size::ZERO);
        assert!(drag(&eq, 0, Point::new(5.0, 5.0), flat).is_some());
    }
}
