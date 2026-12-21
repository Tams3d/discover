use gpui_kit::component::Theme;
use gpui_kit::{App, Window, rgb};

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

pub fn apply(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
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
