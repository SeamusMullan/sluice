//! Colours and widget styles.

use iced::theme::Palette;
use iced::widget::canvas::{Frame, Path, Stroke};
use iced::widget::{button, container, overlay, pick_list};
use iced::{Background, Border, Color, Point, Theme, color};

pub const INK: Color = color!(0x060d14);
pub const PANEL: Color = color!(0x0a141d);
pub const RAISED: Color = color!(0x12202c);
pub const LINE: Color = color!(0x1e3140);
pub const MUTED: Color = color!(0x7f98a8);
pub const TEXT: Color = color!(0xdcebf0);
pub const FOAM: Color = color!(0xc9fff4);
pub const AQUA: Color = color!(0x3fd0c9);
pub const AMBER: Color = color!(0xffb454);

pub fn sluice() -> Theme {
    Theme::custom(
        "Sluice",
        Palette {
            background: INK,
            text: TEXT,
            primary: AQUA,
            success: AQUA,
            warning: AMBER,
            danger: color!(0xff6b6b),
        },
    )
}

fn border(color: Color) -> Border {
    Border {
        color,
        width: 1.0,
        radius: 8.0.into(),
    }
}

pub fn panel(_: &Theme) -> container::Style {
    container::Style::default().background(PANEL)
}

pub fn menu(_: &Theme) -> container::Style {
    container::Style {
        border: border(LINE),
        ..container::Style::default().background(PANEL)
    }
}

/// Dims what is behind a notice.
pub fn veil(_: &Theme) -> container::Style {
    container::Style::default().background(INK.scale_alpha(0.6))
}

/// The list of output devices, closed.
pub fn pick(_: &Theme, status: pick_list::Status) -> pick_list::Style {
    let edge = match status {
        pick_list::Status::Active => LINE,
        _ => AQUA,
    };
    pick_list::Style {
        text_color: TEXT,
        placeholder_color: MUTED,
        handle_color: MUTED,
        background: RAISED.into(),
        border: border(edge),
    }
}

/// The list of output devices, open.
pub fn pick_menu(_: &Theme) -> overlay::menu::Style {
    overlay::menu::Style {
        background: PANEL.into(),
        border: border(LINE),
        text_color: TEXT,
        selected_text_color: FOAM,
        selected_background: RAISED.into(),
        shadow: iced::Shadow::default(),
    }
}

/// Quiet buttons: menu entries, back, undo.
pub fn plain(_: &Theme, status: button::Status) -> button::Style {
    let (background, text_color) = match status {
        button::Status::Hovered | button::Status::Pressed => (Some(RAISED.into()), FOAM),
        _ => (None, TEXT),
    };
    button::Style {
        background,
        text_color,
        border: Border::default().rounded(6),
        ..button::Style::default()
    }
}

/// A round handle on a curve.
pub fn handle(frame: &mut Frame, at: Point, selected: bool, active: bool, alpha: f32) {
    if active || selected {
        let (radius, glow) = if active { (18.0, 0.30) } else { (14.0, 0.18) };
        frame.fill(&Path::circle(at, radius), AMBER.scale_alpha(glow * alpha));
    }
    let fill = if selected { AMBER } else { FOAM };
    frame.fill(&Path::circle(at, 7.0), fill.scale_alpha(alpha));
    frame.stroke(
        &Path::circle(at, 7.0),
        Stroke::default()
            .with_width(2.0)
            .with_color(INK.scale_alpha(alpha)),
    );
}

/// The button that opens and shuts the gate.
pub fn gate(open: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let fill = if open { AQUA } else { RAISED };
        let alpha = match status {
            button::Status::Hovered => 0.88,
            button::Status::Pressed => 0.75,
            _ => 1.0,
        };
        button::Style {
            background: Some(Background::Color(fill.scale_alpha(alpha))),
            text_color: if open { INK } else { TEXT },
            border: border(if open { AQUA } else { LINE }),
            ..button::Style::default()
        }
    }
}
