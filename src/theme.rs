use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Window, rgb};

use crate::config::ThemePreference;

#[derive(Debug)]
pub struct Palette {
    pub background: u32,
    pub foreground: u32,
    pub muted: u32,
    pub selection: u32,
}

pub const DARK: Palette = Palette {
    background: 0x20201f,
    foreground: 0xeceae6,
    muted: 0x85817a,
    selection: 0x2e2d2b,
};

pub const LIGHT: Palette = Palette {
    background: 0xffffff,
    foreground: 0x202633,
    muted: 0x9099a8,
    selection: 0xeceef2,
};

pub fn apply(window: &mut Window, cx: &mut App, preference: ThemePreference) {
    match preference {
        ThemePreference::System => Theme::sync_system_appearance(Some(window), cx),
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, Some(window), cx),
    }
    let palette = if Theme::global(cx).mode.is_dark() {
        DARK
    } else {
        LIGHT
    };

    Theme::update(cx, |theme| {
        theme.background = rgb(palette.background).into();
        theme.foreground = rgb(palette.foreground).into();
        theme.muted_foreground = rgb(palette.muted).into();
        theme.selection = rgb(palette.selection).into();
        theme.caret = rgb(palette.foreground).into();
    });
}
