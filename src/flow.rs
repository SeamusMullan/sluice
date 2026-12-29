//! The chain, drawn over the water: names, switches, curves and handles.
//!
//! In the overview, click an effect to open it or drag it to reorder. With one
//! open, its handles can be dragged, and Escape goes back.

use iced::keyboard::{self, key};
use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke, Text};
use iced::{Color, Event, Point, Rectangle, Renderer, Theme, Vector, alignment, mouse};
use sluice_dsp::{Edit, Settings, StageId, compressor};

use crate::Message;
use crate::dynamics_editor::{self as dynamics, CompressorView};
use crate::rack::{MARGIN, Rack, Stage};
use crate::{eq_editor, theme};

/// Narrower than this, an effect shows only its name, on its side.
const SLIVER: f32 = 120.0;
/// Pointer travel that turns a click into a drag.
const DRAG_AFTER: f32 = 6.0;
const ADD_RADIUS: f32 = 12.0;

pub struct Flow<'a> {
    pub rack: &'a Rack,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Handle {
    Band(usize),
    Threshold,
    Ratio,
    Ceiling,
}

/// What is under the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    Add(usize),
    Bypass(StageId),
    Remove(StageId),
    Handle(StageId, Handle),
    Stage(StageId),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Press {
    Handle(StageId, Handle),
    Stage {
        id: StageId,
        from: Point,
        /// Pointer position inside the effect, so it does not jump when picked up.
        grip: f32,
        moved: bool,
    },
}

#[derive(Default)]
pub struct State {
    press: Option<Press>,
}

pub fn label(
    content: impl Into<String>,
    position: Point,
    size: f32,
    color: Color,
    align: alignment::Horizontal,
) -> Text {
    Text {
        content: content.into(),
        position,
        size: size.into(),
        color,
        align_x: align.into(),
        align_y: alignment::Vertical::Center,
        ..Text::default()
    }
}

fn switch_at(area: Rectangle) -> Point {
    let x = if area.width < SLIVER {
        area.center_x()
    } else {
        area.x + 24.0
    };
    Point::new(x, area.y + 26.0)
}

fn remove_at(area: Rectangle) -> Point {
    Point::new(area.x + area.width - 24.0, area.y + 26.0)
}

impl Flow<'_> {
    fn target(&self, at: Point) -> Option<Target> {
        for (index, x) in self.rack.gaps().enumerate() {
            if !self.rack.is_full() && at.distance(Point::new(x, self.add_y())) <= ADD_RADIUS + 4.0
            {
                return Some(Target::Add(index));
            }
        }
        let (stage, area) = self
            .rack
            .stages
            .iter()
            .map(|stage| (stage, self.rack.rect(stage)))
            .find(|(_, area)| area.contains(at))?;
        let id = stage.id;
        if at.distance(switch_at(area)) <= 15.0 {
            return Some(Target::Bypass(id));
        }
        if area.width >= SLIVER && at.distance(remove_at(area)) <= 15.0 {
            return Some(Target::Remove(id));
        }
        if self.rack.focused == Some(id)
            && let Some(handle) = handle_at(stage, at, area)
        {
            return Some(Target::Handle(id, handle));
        }
        Some(Target::Stage(id))
    }

    fn add_y(&self) -> f32 {
        self.rack.area.height / 2.0
    }

    fn stage(&self, id: StageId) -> Option<(&Stage, Rectangle)> {
        let stage = &self.rack.stages[self.rack.index(id)?];
        Some((stage, self.rack.rect(stage)))
    }

    fn drag(&self, id: StageId, handle: Handle, at: Point) -> Option<Message> {
        let (stage, area) = self.stage(id)?;
        let edit = match (&stage.settings, handle) {
            (Settings::Equaliser(eq), Handle::Band(band)) => eq_editor::drag(eq, band, at, area)?,
            (Settings::Compressor(c), Handle::Threshold) => {
                Edit::Compressor(dynamics::drag_threshold(c, at, area))
            }
            (Settings::Compressor(c), Handle::Ratio) => {
                Edit::Compressor(dynamics::drag_ratio(c, at, area))
            }
            (Settings::Limiter(l), Handle::Ceiling) => {
                Edit::Limiter(dynamics::drag_ceiling(l, at, area))
            }
            _ => return None,
        };
        Some(Message::Edit(id, edit))
    }

    fn scroll(&self, target: Target, steps: f32) -> Option<Message> {
        let (Target::Handle(id, _) | Target::Stage(id)) = target else {
            return None;
        };
        if self.rack.focused != Some(id) {
            return None;
        }
        let edit = match (&self.stage(id)?.0.settings, target) {
            (Settings::Equaliser(eq), Target::Handle(_, Handle::Band(band))) => {
                eq_editor::scroll(eq, band, steps)?
            }
            (Settings::Compressor(c), _) => Edit::Compressor(compressor::Settings {
                knee_db: c.knee_db + steps * 1.5,
                ..*c
            }),
            _ => return None,
        };
        Some(Message::Edit(id, edit))
    }

    fn draw_stage(&self, frame: &mut Frame, stage: &Stage, pointed: Option<Target>, grip: Grip) {
        let area = self.rack.rect(stage);
        let name = stage.kind().name();
        let shown = 0.45 + 0.55 * stage.alive;
        let text = theme::TEXT.scale_alpha(shown);

        let switch = switch_at(area);
        let on = theme::AQUA.scale_alpha(stage.alive);
        if pointed == Some(Target::Bypass(stage.id)) {
            frame.fill(&Path::circle(switch, 13.0), theme::FOAM.scale_alpha(0.16));
        }
        frame.fill(&Path::circle(switch, 5.0), on);
        frame.stroke(
            &Path::circle(switch, 8.0),
            Stroke::default().with_width(1.5).with_color(text),
        );

        if area.width < SLIVER {
            if area.width > 24.0 {
                frame.with_save(|frame| {
                    frame.translate(Vector::new(area.center_x(), area.y + 52.0));
                    frame.rotate(std::f32::consts::FRAC_PI_2);
                    let left = alignment::Horizontal::Left;
                    frame.fill_text(label(name, Point::ORIGIN, 15.0, text, left));
                });
            }
            return;
        }

        let detail = stage.focus;
        let is = |handle| grip == Some((stage.id, handle));
        match &stage.settings {
            Settings::Equaliser(eq) => {
                let active = match grip {
                    Some((id, Handle::Band(band))) if id == stage.id => Some(band),
                    _ => None,
                };
                eq_editor::draw(
                    frame,
                    eq,
                    self.rack.sample_rate,
                    stage.selected,
                    active,
                    area,
                    detail,
                );
            }
            Settings::Compressor(effect) => CompressorView {
                settings: effect,
                input_db: stage.meter.input_db,
                on_threshold: is(Handle::Threshold),
                on_ratio: is(Handle::Ratio),
            }
            .draw(frame, area, detail),
            Settings::Limiter(effect) => {
                let active = is(Handle::Ceiling);
                dynamics::draw_limiter(frame, effect, active, area, detail);
            }
        }

        let left = alignment::Horizontal::Left;
        let title = Point::new(area.x + 42.0, area.y + 26.0);
        frame.fill_text(label(name, title, 16.0, text, left));
        let below = title + Vector::new(0.0, 21.0);
        if stage.idle {
            frame.fill_text(label("Bypassed", below, 12.0, theme::MUTED, left));
        } else if !matches!(stage.settings, Settings::Equaliser(_)) {
            let reduction = match stage.meter.reduction_db {
                ..0.05 => "0.0 dB".into(),
                amount => format!("-{amount:.1} dB"),
            };
            frame.fill_text(label(reduction, below, 13.0, theme::AMBER, left));
        }

        let on_remove = pointed == Some(Target::Remove(stage.id));
        let on_stage = pointed.is_some_and(|target| match target {
            Target::Add(_) => false,
            Target::Bypass(id) | Target::Remove(id) | Target::Handle(id, _) | Target::Stage(id) => {
                id == stage.id
            }
        });
        if on_stage {
            let centre = remove_at(area);
            let color = if on_remove { theme::FOAM } else { theme::MUTED };
            let cross = Path::new(|path| {
                for side in [-1.0, 1.0] {
                    path.move_to(centre + Vector::new(-4.5, -4.5 * side));
                    path.line_to(centre + Vector::new(4.5, 4.5 * side));
                }
            });
            let stroke = Stroke::default().with_width(1.75).with_color(color);
            frame.stroke(&cross, stroke);
        }
    }

    fn draw_gaps(&self, frame: &mut Frame, pointed: Option<Target>) {
        if self.rack.dragged.is_some() || self.rack.is_full() {
            return;
        }
        for (index, x) in self.rack.gaps().enumerate() {
            let centre = Point::new(x, self.add_y());
            let hovered = pointed == Some(Target::Add(index));
            let (fill, sign) = if hovered {
                (theme::AQUA, theme::INK)
            } else {
                (theme::RAISED, theme::MUTED)
            };
            frame.fill(&Path::circle(centre, ADD_RADIUS), fill);
            let plus = Path::new(|path| {
                path.move_to(centre - Vector::new(5.0, 0.0));
                path.line_to(centre + Vector::new(5.0, 0.0));
                path.move_to(centre - Vector::new(0.0, 5.0));
                path.line_to(centre + Vector::new(0.0, 5.0));
            });
            let stroke = Stroke::default().with_width(1.75).with_color(sign);
            frame.stroke(&plus, stroke);
        }
    }
}

/// What is left of an effect, side to side, with another held over it.
fn uncovered(area: Rectangle, cover: Rectangle) -> impl Iterator<Item = Rectangle> {
    let (left, right) = (area.x, area.x + area.width);
    let parts = [
        (left, right.min(cover.x)),
        (left.max(cover.x + cover.width), right),
    ];
    parts
        .into_iter()
        .filter(|(from, to)| to > from)
        .map(move |(from, to)| Rectangle {
            x: from,
            width: to - from,
            ..area
        })
}

/// The handle being dragged or pointed at.
type Grip = Option<(StageId, Handle)>;

fn handle_at(stage: &Stage, at: Point, area: Rectangle) -> Option<Handle> {
    match &stage.settings {
        Settings::Equaliser(eq) => eq_editor::band_at(eq, at, area).map(Handle::Band),
        Settings::Compressor(c) => {
            if dynamics::on_ratio(c, at, area) {
                Some(Handle::Ratio)
            } else {
                dynamics::on_level(c.threshold_db, at, area).then_some(Handle::Threshold)
            }
        }
        Settings::Limiter(l) => {
            dynamics::on_level(l.ceiling_db, at, area).then_some(Handle::Ceiling)
        }
    }
}

impl canvas::Program<Message> for Flow<'_> {
    type State = State;

    fn update(
        &self,
        state: &mut State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if bounds.size() != self.rack.area {
            return Some(canvas::Action::publish(Message::Resized(bounds.size())));
        }
        let act = |message| Some(canvas::Action::publish(message).and_capture());
        let pointed = || cursor.position_in(bounds).and_then(|p| self.target(p));

        let event = match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(key::Named::Escape),
                ..
            }) => return act(Message::Back),
            Event::Mouse(event) => event,
            _ => return None,
        };
        match event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let at = cursor.position_in(bounds)?;
                let Some(target) = self.target(at) else {
                    return act(Message::MenuClosed);
                };
                match target {
                    Target::Add(index) => act(Message::MenuOpened(index)),
                    Target::Bypass(id) => act(Message::BypassToggled(id)),
                    Target::Remove(id) => act(Message::Removed(id)),
                    Target::Handle(id, handle) => {
                        state.press = Some(Press::Handle(id, handle));
                        match handle {
                            Handle::Band(band) => act(Message::BandSelected(id, band)),
                            _ => Some(canvas::Action::request_redraw().and_capture()),
                        }
                    }
                    Target::Stage(id) => {
                        let (stage, _) = self.stage(id)?;
                        state.press = Some(Press::Stage {
                            id,
                            from: at,
                            grip: at.x - stage.x,
                            moved: false,
                        });
                        act(Message::MenuClosed)
                    }
                }
            }
            mouse::Event::ButtonPressed(mouse::Button::Right) => match pointed()? {
                Target::Handle(id, Handle::Band(band)) => match &self.stage(id)?.0.settings {
                    Settings::Equaliser(eq) => act(Message::Edit(id, eq_editor::reset(eq, band)?)),
                    _ => None,
                },
                _ => None,
            },
            mouse::Event::ButtonReleased(mouse::Button::Left) => match state.press.take()? {
                Press::Stage {
                    id, moved: false, ..
                } => act(Message::Opened(id)),
                Press::Stage { .. } => act(Message::Dropped),
                Press::Handle(..) => Some(canvas::Action::capture()),
            },
            mouse::Event::CursorMoved { .. } => {
                // Keep following the pointer after it leaves the canvas.
                let at = cursor.position()? - Vector::new(bounds.x, bounds.y);
                match state.press.as_mut()? {
                    Press::Handle(id, handle) => act(self.drag(*id, *handle, at)?),
                    Press::Stage {
                        id,
                        from,
                        grip,
                        moved,
                    } => {
                        *moved |= self.rack.focused.is_none() && at.distance(*from) > DRAG_AFTER;
                        moved.then(|| {
                            canvas::Action::publish(Message::Dragged(*id, at.x - *grip))
                                .and_capture()
                        })
                    }
                }
            }
            mouse::Event::WheelScrolled { delta } => {
                let steps = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => y / 40.0,
                };
                let target = match state.press {
                    Some(Press::Handle(id, handle)) => Target::Handle(id, handle),
                    _ => pointed()?,
                };
                act(self.scroll(target, steps)?)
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
        let pointed = cursor.position_in(bounds).and_then(|p| self.target(p));
        let grip = match (state.press, pointed) {
            (Some(Press::Handle(id, handle)), _) => Some((id, handle)),
            (None, Some(Target::Handle(id, handle))) => Some((id, handle)),
            _ => None,
        };

        let mut frame = Frame::new(renderer, bounds.size());
        let faint = theme::MUTED.scale_alpha(0.8);
        let y = bounds.height * 0.80 - 30.0;
        let middle = alignment::Horizontal::Center;
        for (name, x) in [
            ("IN", (MARGIN - 18.0) / 2.0),
            ("OUT", bounds.width - (MARGIN - 18.0) / 2.0),
        ] {
            frame.fill_text(label(name, Point::new(x, y), 10.0, faint, middle));
        }
        self.draw_gaps(&mut frame, pointed);
        let carried = self.rack.dragged.and_then(|id| self.stage(id));
        for stage in &self.rack.stages {
            match carried {
                None => self.draw_stage(&mut frame, stage, pointed, grip),
                Some((over, _)) if over.id == stage.id => {}
                Some((_, cover)) => {
                    for part in uncovered(self.rack.rect(stage), cover) {
                        frame.with_clip(part, |frame| {
                            self.draw_stage(frame, stage, pointed, grip);
                        });
                    }
                }
            }
        }
        let mut layers = vec![frame.into_geometry()];

        if let Some((stage, _)) = carried {
            let mut carried = Frame::new(renderer, bounds.size());
            self.draw_stage(&mut carried, stage, None, None);
            layers.push(carried.into_geometry());
        }
        layers
    }

    fn mouse_interaction(
        &self,
        state: &State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        let handle = |handle| match handle {
            Handle::Band(_) => mouse::Interaction::Grab,
            _ => mouse::Interaction::ResizingVertically,
        };
        match state.press {
            Some(Press::Stage { moved: true, .. } | Press::Handle(_, Handle::Band(_))) => {
                return mouse::Interaction::Grabbing;
            }
            Some(Press::Handle(_, held)) => return handle(held),
            _ => {}
        }
        match cursor.position_in(bounds).and_then(|p| self.target(p)) {
            Some(Target::Handle(_, over)) => handle(over),
            Some(Target::Stage(id)) if self.rack.focused == Some(id) => {
                mouse::Interaction::default()
            }
            Some(_) => mouse::Interaction::Pointer,
            None => mouse::Interaction::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::Size;
    use iced::widget::canvas::Program;
    use iced::window::RedrawRequest;

    const BOUNDS: Rectangle = Rectangle {
        x: 0.0,
        y: 60.0,
        width: 1_200.0,
        height: 600.0,
    };

    fn rack() -> Rack {
        let mut rack = crate::demo::rack();
        rack.resize(BOUNDS.size());
        rack
    }

    /// Sends one event with the pointer at `at`, inside the canvas.
    fn send(rack: &Rack, state: &mut State, event: mouse::Event, at: Point) -> Option<Message> {
        let cursor = mouse::Cursor::Available(at + Vector::new(BOUNDS.x, BOUNDS.y));
        let event = Event::Mouse(event);
        let action = Flow { rack }.update(state, &event, BOUNDS, cursor)?;
        let (message, _redraw, _status): (_, RedrawRequest, _) = action.into_inner();
        message
    }

    const PRESS: mouse::Event = mouse::Event::ButtonPressed(mouse::Button::Left);
    const RELEASE: mouse::Event = mouse::Event::ButtonReleased(mouse::Button::Left);

    fn moved(at: Point) -> mouse::Event {
        mouse::Event::CursorMoved { position: at }
    }

    #[test]
    fn a_click_opens_and_a_drag_reorders() {
        let rack = rack();
        let mut state = State::default();
        let id = rack.stages[0].id;
        let at = rack.rect(&rack.stages[0]).center();

        send(&rack, &mut state, PRESS, at);
        let nudge = at + Vector::new(2.0, 0.0);
        assert!(send(&rack, &mut state, moved(nudge), nudge).is_none());
        let released = send(&rack, &mut state, RELEASE, nudge);
        assert!(matches!(released, Some(Message::Opened(opened)) if opened == id));

        send(&rack, &mut state, PRESS, at);
        let far = at + Vector::new(300.0, 0.0);
        let Some(Message::Dragged(dragged, x)) = send(&rack, &mut state, moved(far), far) else {
            panic!("moving far should drag");
        };
        assert_eq!(dragged, id);
        assert!((x - (rack.stages[0].x + 300.0)).abs() < 1e-3);
        let released = send(&rack, &mut state, RELEASE, far);
        assert!(matches!(released, Some(Message::Dropped)));
    }

    #[test]
    fn handles_work_only_when_open_and_follow_the_pointer_outside() {
        let mut rack = rack();
        let mut state = State::default();
        let id = rack.stages[1].id;
        let line = |rack: &Rack| {
            let area = rack.rect(&rack.stages[1]);
            let Settings::Compressor(c) = &rack.stages[1].settings else {
                panic!("second stage is a compressor");
            };
            Point::new(
                area.center_x() + 60.0,
                dynamics::db_to_y(c.threshold_db, area),
            )
        };
        assert_eq!(
            Flow { rack: &rack }.target(line(&rack)),
            Some(Target::Stage(id))
        );

        rack.focused = Some(id);
        rack.resize(BOUNDS.size());
        send(&rack, &mut state, PRESS, line(&rack));
        let outside = Point::new(-40.0, 5_000.0);
        let Some(Message::Edit(_, edit)) = send(&rack, &mut state, moved(outside), outside) else {
            panic!("dragging the threshold should edit");
        };
        rack.edit(id, edit);
        let Settings::Compressor(c) = &rack.stages[1].settings else {
            unreachable!();
        };
        assert_eq!(c.threshold_db, *compressor::THRESHOLD_DB.start(), "clamped");
        send(&rack, &mut state, RELEASE, outside);
        assert!(send(&rack, &mut state, moved(outside), outside).is_none());
    }

    #[test]
    fn small_targets_win_over_the_effect_behind_them() {
        let rack = rack();
        let flow = Flow { rack: &rack };
        let stage = &rack.stages[2];
        let area = rack.rect(stage);
        assert_eq!(flow.target(switch_at(area)), Some(Target::Bypass(stage.id)));
        assert_eq!(flow.target(remove_at(area)), Some(Target::Remove(stage.id)));
        let gaps: Vec<_> = rack.gaps().collect();
        assert_eq!(gaps.len(), 4);
        for (index, x) in gaps.into_iter().enumerate() {
            let at = Point::new(x, flow.add_y());
            assert_eq!(flow.target(at), Some(Target::Add(index)));
        }
    }

    #[test]
    fn a_carried_effect_hides_what_is_under_it() {
        let span = |x, width| Rectangle {
            x,
            width,
            height: 10.0,
            y: 0.0,
        };
        let left = |cover| -> Vec<_> {
            uncovered(span(100.0, 50.0), cover)
                .map(|part| (part.x, part.width))
                .collect()
        };
        assert_eq!(left(span(0.0, 50.0)), [(100.0, 50.0)]);
        assert_eq!(left(span(200.0, 50.0)), [(100.0, 50.0)]);
        assert_eq!(left(span(130.0, 50.0)), [(100.0, 30.0)]);
        assert_eq!(left(span(80.0, 30.0)), [(110.0, 40.0)]);
        assert_eq!(left(span(110.0, 20.0)), [(100.0, 10.0), (130.0, 20.0)]);
        assert_eq!(left(span(90.0, 70.0)), []);
    }

    #[test]
    fn a_new_size_is_reported() {
        let rack = rack();
        let bounds = Rectangle::with_size(Size::new(500.0, 400.0));
        let event = Event::Mouse(mouse::Event::CursorLeft);
        let mut state = State::default();
        let action =
            Flow { rack: &rack }.update(&mut state, &event, bounds, mouse::Cursor::Unavailable);
        let message = action.and_then(|action| action.into_inner().0);
        assert!(matches!(message, Some(Message::Resized(size)) if size == bounds.size()));
    }
}
