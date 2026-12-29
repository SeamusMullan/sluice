//! Colours and widget styles.

use iced::theme::Palette;
use iced::widget::{button, container, pick_list, text_input};
use iced::{Background, Border, Color, Theme, color};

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

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    let edge = match status {
        text_input::Status::Focused { .. } => AQUA,
        text_input::Status::Hovered => MUTED,
        _ => LINE,
    };
    text_input::Style {
        background: Background::Color(RAISED),
        border: border(edge),
        icon: MUTED,
        placeholder: MUTED,
        value: TEXT,
        selection: AQUA.scale_alpha(0.35),
    }
}

pub fn dropdown(_: &Theme, status: pick_list::Status) -> pick_list::Style {
    let edge = match status {
        pick_list::Status::Opened { .. } => AQUA,
        pick_list::Status::Hovered => MUTED,
        pick_list::Status::Active => LINE,
    };
    pick_list::Style {
        text_color: TEXT,
        placeholder_color: MUTED,
        handle_color: MUTED,
        background: Background::Color(RAISED),
        border: border(edge),
    }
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
