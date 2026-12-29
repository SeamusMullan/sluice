//! Draggable EQ curve, drawn over the water.
//!
//! Drag a handle to set frequency and gain, scroll over it to change Q,
//! right-click it to reset its gain.

use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke, Text};
use iced::{Color, Event, Point, Rectangle, Renderer, Theme, Vector, alignment, mouse};

use crate::Message;
use crate::eq::{self, Band};
use crate::signal::SAMPLE_RATE;
use crate::theme;

const GRAB_RADIUS: f32 = 20.0;
const HANDLE_RADIUS: f32 = 7.0;
/// Keeps the ±18 dB extremes off the very edge.
const MARGIN: f32 = 36.0;

pub struct EqEditor<'a> {
    pub bands: &'a [Band],
    pub selected: usize,
}

#[derive(Default)]
pub struct State {
    dragging: Option<usize>,
}

fn gain_to_y(gain_db: f32, height: f32) -> f32 {
    height / 2.0 - gain_db / eq::MAX_GAIN_DB * (height / 2.0 - MARGIN)
}

fn y_to_gain(y: f32, height: f32) -> f32 {
    (height / 2.0 - y) / (height / 2.0 - MARGIN).max(1.0) * eq::MAX_GAIN_DB
}

impl EqEditor<'_> {
    fn handle(&self, band: &Band, bounds: Rectangle) -> Point {
        Point::new(
            eq::freq_to_x(band.freq) * bounds.width,
            gain_to_y(band.gain_db, bounds.height),
        )
    }

    fn band_at(&self, position: Point, bounds: Rectangle) -> Option<usize> {
        self.bands
            .iter()
            .enumerate()
            .map(|(i, band)| (i, self.handle(band, bounds).distance(position)))
            .filter(|(_, distance)| *distance <= GRAB_RADIUS)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }
}

impl canvas::Program<Message> for EqEditor<'_> {
    type State = State;

    fn update(
        &self,
        state: &mut State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let Event::Mouse(event) = event else {
            return None;
        };
        let hovered = || {
            cursor
                .position_in(bounds)
                .and_then(|p| self.band_at(p, bounds))
        };
        let act = |message| Some(canvas::Action::publish(message).and_capture());

        match event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let band = hovered()?;
                state.dragging = Some(band);
                act(Message::BandSelected(band))
            }
            mouse::Event::ButtonPressed(mouse::Button::Right) => {
                act(Message::GainReset(hovered()?))
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) => {
                state.dragging.take().map(|_| canvas::Action::capture())
            }
            mouse::Event::CursorMoved { .. } => {
                let band = state.dragging?;
                // Keep following the pointer after it leaves the canvas.
                let position = cursor.position()? - Vector::new(bounds.x, bounds.y);
                act(Message::BandMoved {
                    band,
                    freq: eq::x_to_freq((position.x / bounds.width).clamp(0.0, 1.0)),
                    gain_db: y_to_gain(position.y, bounds.height),
                })
            }
            mouse::Event::WheelScrolled { delta } => {
                let band = state.dragging.or_else(hovered)?;
                let steps = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => y / 40.0,
                };
                act(Message::QScaled(band, 1.12f32.powf(steps)))
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let (width, height) = (bounds.width, bounds.height);
        let faint = Color::from_rgba(1.0, 1.0, 1.0, 0.06);
        let label = |content: String, position, align_x| Text {
            content,
            position,
            align_x,
            align_y: alignment::Vertical::Center,
            size: 11.0.into(),
            color: Color::from_rgba(1.0, 1.0, 1.0, 0.45),
            ..Text::default()
        };

        for (freq, name) in [(100.0, "100"), (1_000.0, "1k"), (10_000.0, "10k")] {
            let x = eq::freq_to_x(freq) * width;
            frame.stroke(
                &Path::line(Point::new(x, 0.0), Point::new(x, height)),
                Stroke::default().with_color(faint),
            );
            frame.fill_text(label(
                name.into(),
                Point::new(x + 6.0, height - 12.0),
                alignment::Horizontal::Left.into(),
            ));
        }
        for gain in [-12.0, -6.0, 0.0, 6.0, 12.0] {
            let y = gain_to_y(gain, height);
            frame.stroke(
                &Path::line(Point::new(0.0, y), Point::new(width, y)),
                Stroke::default().with_color(faint),
            );
            let name = if gain == 0.0 {
                "0 dB".into()
            } else {
                format!("{gain:+.0}")
            };
            frame.fill_text(label(
                name,
                Point::new(width - 8.0, y - 8.0),
                alignment::Horizontal::Right.into(),
            ));
        }

        let curve = Path::new(|path| {
            let steps = (width / 3.0).max(2.0) as usize;
            for step in 0..=steps {
                let x = step as f32 / steps as f32;
                let gain = eq::total_response_db(self.bands, eq::x_to_freq(x), SAMPLE_RATE);
                let point = Point::new(x * width, gain_to_y(gain, height));
                if step == 0 {
                    path.move_to(point);
                } else {
                    path.line_to(point);
                }
            }
        });
        for (stroke_width, alpha) in [(9.0, 0.07), (5.0, 0.12), (2.0, 0.95)] {
            frame.stroke(
                &curve,
                Stroke::default()
                    .with_width(stroke_width)
                    .with_color(theme::FOAM.scale_alpha(alpha)),
            );
        }

        let hovered = cursor
            .position_in(bounds)
            .and_then(|p| self.band_at(p, bounds));
        for (i, band) in self.bands.iter().enumerate() {
            let centre = self.handle(band, bounds);
            let active = state.dragging == Some(i) || hovered == Some(i);
            let selected = self.selected == i;
            if active || selected {
                let halo = if active { 18.0 } else { 14.0 };
                frame.fill(
                    &Path::circle(centre, halo),
                    theme::AMBER.scale_alpha(if active { 0.30 } else { 0.18 }),
                );
            }
            let fill = if selected { theme::AMBER } else { theme::FOAM };
            frame.fill(&Path::circle(centre, HANDLE_RADIUS), fill);
            frame.stroke(
                &Path::circle(centre, HANDLE_RADIUS),
                Stroke::default().with_width(2.0).with_color(theme::INK),
            );
        }

        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.dragging.is_some() {
            return mouse::Interaction::Grabbing;
        }
        match cursor
            .position_in(bounds)
            .and_then(|p| self.band_at(p, bounds))
        {
            Some(_) => mouse::Interaction::Grab,
            None => mouse::Interaction::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq::Shape;
    use iced::Size;

    #[test]
    fn dragging_survives_leaving_the_canvas_and_ends_on_release() {
        let bands = [Band::new(Shape::Peak, 1_000.0, 0.0, 1.0)];
        let editor = EqEditor {
            bands: &bands,
            selected: 0,
        };
        let bounds = Rectangle::new(Point::new(270.0, 0.0), Size::new(800.0, 500.0));
        let grab = editor.handle(&bands[0], bounds) + Vector::new(bounds.x, bounds.y);
        let mut state = State::default();
        let mut send = |event, position| {
            use canvas::Program;
            let cursor = mouse::Cursor::Available(position);
            let action = editor.update(&mut state, &Event::Mouse(event), bounds, cursor);
            (action.is_some(), state.dragging)
        };
        let press = mouse::Event::ButtonPressed(mouse::Button::Left);
        let release = mouse::Event::ButtonReleased(mouse::Button::Left);
        let outside = Point::new(5.0, 900.0);
        let moved = mouse::Event::CursorMoved { position: outside };

        assert_eq!(send(press, Point::new(280.0, 10.0)), (false, None));
        assert_eq!(send(press, grab), (true, Some(0)));
        assert_eq!(send(moved, outside), (true, Some(0)));
        assert_eq!(send(release, outside), (true, None));
        assert_eq!(send(moved, outside), (false, None));
    }

    #[test]
    fn gain_axis_round_trips() {
        for gain in [-18.0, -3.0, 0.0, 12.5] {
            assert!((y_to_gain(gain_to_y(gain, 500.0), 500.0) - gain).abs() < 1e-3);
        }
    }

    #[test]
    fn picks_the_nearest_handle_in_reach() {
        let bands = [
            Band::new(Shape::Peak, 1_000.0, 0.0, 1.0),
            Band::new(Shape::Peak, 1_050.0, 0.0, 1.0),
        ];
        let editor = EqEditor {
            bands: &bands,
            selected: 0,
        };
        let bounds = Rectangle::with_size(Size::new(800.0, 500.0));
        let second = editor.handle(&bands[1], bounds);
        assert_eq!(editor.band_at(second, bounds), Some(1));
        assert_eq!(editor.band_at(Point::ORIGIN, bounds), None);
    }
}
