//! Lines and handles for effects that work on level: compressor and limiter.
//!
//! Everything shares one dB axis with the water behind it, so a line, a peak
//! and the amber weight can be compared by eye.

use iced::widget::canvas::{Frame, LineDash, Path, Stroke};
use iced::{Color, Point, Rectangle, Size, alignment};
use sluice_dsp::{compressor, limiter};

use crate::flow::label;
use crate::meter::{BOTTOM_DB, db_to_unit, unit_to_db};
use crate::theme;

/// How close to a line counts as on it.
const REACH: f32 = 10.0;

pub fn db_to_y(db: f32, area: Rectangle) -> f32 {
    area.y + (1.0 - db_to_unit(db)) * area.height
}

fn y_to_db(y: f32, area: Rectangle) -> f32 {
    unit_to_db(1.0 - (y - area.y) / area.height.max(1.0))
}

/// Where the compressor's in/out curve is drawn. Its height is the full axis.
fn curve_area(area: Rectangle) -> Rectangle {
    Rectangle {
        width: (area.width * 0.32).min(area.height * 0.62),
        ..area
    }
}

fn input_to_x(db: f32, curve: Rectangle) -> f32 {
    curve.x + (db - BOTTOM_DB) / -BOTTOM_DB * curve.width
}

fn ratio_handle(settings: &compressor::Settings, area: Rectangle) -> Point {
    let curve = curve_area(area);
    Point::new(
        curve.x + curve.width,
        db_to_y(settings.output_db(0.0), area),
    )
}

pub fn on_ratio(settings: &compressor::Settings, position: Point, area: Rectangle) -> bool {
    ratio_handle(settings, area).distance(position) <= 18.0
}

pub fn on_level(db: f32, position: Point, area: Rectangle) -> bool {
    area.contains(position) && (db_to_y(db, area) - position.y).abs() <= REACH
}

pub fn drag_threshold(
    settings: &compressor::Settings,
    position: Point,
    area: Rectangle,
) -> compressor::Settings {
    compressor::Settings {
        threshold_db: y_to_db(position.y, area),
        ..*settings
    }
}

/// Finds the ratio that puts the end of the curve under the pointer.
pub fn drag_ratio(
    settings: &compressor::Settings,
    position: Point,
    area: Rectangle,
) -> compressor::Settings {
    let wanted = y_to_db(position.y, area);
    let (mut low, mut high) = (*compressor::RATIO.start(), *compressor::RATIO.end());
    // The curve's end only ever falls as the ratio rises, so halving finds it,
    // whatever the knee does.
    for _ in 0..24 {
        let ratio = (low * high).sqrt();
        if (compressor::Settings { ratio, ..*settings }).output_db(0.0) > wanted {
            low = ratio;
        } else {
            high = ratio;
        }
    }
    compressor::Settings {
        ratio: (low * high).sqrt(),
        ..*settings
    }
}

pub fn drag_ceiling(
    settings: &limiter::Settings,
    position: Point,
    area: Rectangle,
) -> limiter::Settings {
    limiter::Settings {
        ceiling_db: y_to_db(position.y, area),
        ..*settings
    }
}

fn grid(frame: &mut Frame, area: Rectangle, detail: f32) {
    for db in [-48.0f32, -36.0, -24.0, -12.0, 0.0] {
        let y = db_to_y(db, area);
        let alpha = if db == 0.0 { 0.16 } else { 0.07 };
        frame.stroke(
            &Path::line(Point::new(area.x, y), Point::new(area.x + area.width, y)),
            Stroke::default().with_color(Color::WHITE.scale_alpha(alpha * detail)),
        );
        let name = if db == 0.0 {
            "0 dB".into()
        } else {
            format!("{db:.0}")
        };
        frame.fill_text(label(
            name,
            Point::new(area.x + 10.0, y - 8.0),
            11.0,
            Color::WHITE.scale_alpha(0.5 * detail),
            alignment::Horizontal::Left,
        ));
    }
}

/// A line across the chamber that can be dragged up and down.
fn level_line(
    frame: &mut Frame,
    name: &str,
    db: f32,
    area: Rectangle,
    color: Color,
    active: bool,
    detail: f32,
) {
    let y = db_to_y(db, area);
    let right = area.x + area.width;
    let strength = 0.55 + 0.25 * detail + if active { 0.2 } else { 0.0 };
    frame.stroke(
        &Path::line(Point::new(area.x, y), Point::new(right, y)),
        Stroke {
            line_dash: LineDash {
                segments: &[7.0, 5.0],
                offset: 0,
            },
            ..Stroke::default()
                .with_width(if active { 2.0 } else { 1.25 })
                .with_color(color.scale_alpha(strength))
        },
    );
    if detail < 0.01 {
        return;
    }
    let size = Size::new(148.0, 24.0);
    let corner = Point::new(right - size.width - 12.0, y - size.height / 2.0);
    let pill = Path::rounded_rectangle(corner, size, 12.0.into());
    let fill = if active { color } else { theme::INK };
    frame.fill(&pill, fill.scale_alpha(0.92 * detail));
    frame.stroke(
        &pill,
        Stroke::default().with_color(color.scale_alpha(detail)),
    );
    let text = if active { theme::INK } else { color };
    frame.fill_text(label(
        format!("{name}  {db:.1} dB"),
        Point::new(corner.x + size.width / 2.0, y),
        12.0,
        text.scale_alpha(detail),
        alignment::Horizontal::Center,
    ));
}

pub fn draw_limiter(
    frame: &mut Frame,
    settings: &limiter::Settings,
    active: bool,
    area: Rectangle,
    detail: f32,
) {
    if detail > 0.01 {
        grid(frame, area, detail);
    }
    let color = theme::FOAM;
    level_line(
        frame,
        "Ceiling",
        settings.ceiling_db,
        area,
        color,
        active,
        detail,
    );
}

pub struct CompressorView<'a> {
    pub settings: &'a compressor::Settings,
    /// Level going in now, for the dot on the curve.
    pub input_db: f32,
    pub on_threshold: bool,
    pub on_ratio: bool,
}

impl CompressorView<'_> {
    pub fn draw(&self, frame: &mut Frame, area: Rectangle, detail: f32) {
        let curve = curve_area(area);
        if detail > 0.01 {
            // Darker, so the curve reads over bright water.
            frame.fill_rectangle(
                curve.position(),
                curve.size(),
                theme::INK.scale_alpha(0.42 * detail),
            );
            grid(frame, area, detail);
        }
        level_line(
            frame,
            "Threshold",
            self.settings.threshold_db,
            area,
            theme::AMBER,
            self.on_threshold,
            detail,
        );
        if detail < 0.01 {
            return;
        }

        let point = |db: f32| {
            Point::new(
                input_to_x(db, curve),
                db_to_y(self.settings.output_db(db), area),
            )
        };
        frame.stroke(
            &Path::line(
                Point::new(curve.x, db_to_y(BOTTOM_DB, area)),
                Point::new(curve.x + curve.width, db_to_y(0.0, area)),
            ),
            Stroke::default().with_color(Color::WHITE.scale_alpha(0.16 * detail)),
        );
        let line = Path::new(|path| {
            path.move_to(point(BOTTOM_DB));
            for step in 1..=80 {
                path.line_to(point(BOTTOM_DB * (1.0 - step as f32 / 80.0)));
            }
        });
        for (width, alpha) in [(6.0, 0.12), (2.0, 0.95)] {
            frame.stroke(
                &line,
                Stroke::default()
                    .with_width(width)
                    .with_color(theme::FOAM.scale_alpha(alpha * detail)),
            );
        }
        if self.input_db > BOTTOM_DB {
            let now = point(self.input_db.min(0.0));
            frame.fill(
                &Path::circle(now, 10.0),
                theme::AQUA.scale_alpha(0.25 * detail),
            );
            frame.fill(&Path::circle(now, 4.5), theme::AQUA.scale_alpha(detail));
        }

        let handle = ratio_handle(self.settings, area);
        theme::handle(frame, handle, self.on_ratio, self.on_ratio, detail);
        frame.fill_text(label(
            format!("{:.1} : 1", self.settings.ratio),
            Point::new(handle.x - 12.0, handle.y - 20.0),
            12.0,
            theme::FOAM.scale_alpha(detail),
            alignment::Horizontal::Right,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rectangle = Rectangle {
        x: 40.0,
        y: 18.0,
        width: 900.0,
        height: 540.0,
    };

    #[test]
    fn dragging_the_ratio_puts_the_curve_under_the_pointer() {
        for knee_db in [0.0, 9.0, 36.0] {
            let settings = compressor::Settings {
                knee_db,
                ..Default::default()
            };
            let y = db_to_y(-9.0, AREA);
            let settings = drag_ratio(&settings, Point::new(0.0, y), AREA);
            assert!(
                (settings.output_db(0.0) - -9.0).abs() < 0.05,
                "knee {knee_db}"
            );
        }
    }

    #[test]
    fn dragging_the_ratio_too_far_stops_at_its_limits() {
        let settings = compressor::Settings::default();
        let to = |y| drag_ratio(&settings, Point::new(0.0, y), AREA).ratio;
        assert!((to(-1_000.0) - 1.0).abs() < 1e-3);
        assert!((to(5_000.0) - 20.0).abs() < 1e-2);
    }

    #[test]
    fn a_dragged_line_lands_under_the_pointer() {
        let at = Point::new(500.0, db_to_y(-31.0, AREA));
        let settings = drag_threshold(&compressor::Settings::default(), at, AREA);
        assert!((settings.threshold_db - -31.0).abs() < 1e-3);
        assert!(on_level(settings.threshold_db, at, AREA));
    }
}
