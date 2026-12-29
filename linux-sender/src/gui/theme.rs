use crate::i18n::Language;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{rgb, App};

// Palette (Zed / LocalSend inspired sleek dark slate + teal)
pub(super) const BG_APP: u32 = 0x0B0F17;
pub(super) const BG_CARD: u32 = 0x131A26;
pub(super) const BG_ELEVATED: u32 = 0x1B2434;
pub(super) const BORDER_SUBTLE: u32 = 0x243044;
pub(super) const BORDER_FOCUS: u32 = 0x2DD4BF;
pub(super) const ACCENT_TEAL: u32 = 0x14B8A6;
pub(super) const ACCENT_TEAL_LIGHT: u32 = 0x2DD4BF;
pub(super) const TEXT_PRIMARY: u32 = 0xF1F5F9;
pub(super) const TEXT_MUTED: u32 = 0x94A3B8;
pub(super) const TEXT_DIM: u32 = 0x64748B;

pub(super) fn apply_locale(lang: Language) {
    let code = match lang {
        Language::En => "en",
        Language::Tr => "tr",
        Language::De => "de",
    };
    gpui_kit::component::set_locale(code);
}

pub(super) fn configure_theme(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.colors.background = rgb(BG_APP).into();
        theme.colors.foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.secondary = rgb(BG_ELEVATED).into();
        theme.colors.secondary_hover = rgb(0x243044).into();
        theme.colors.secondary_foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.primary = rgb(ACCENT_TEAL).into();
        theme.colors.primary_hover = rgb(ACCENT_TEAL_LIGHT).into();
        theme.colors.primary_active = rgb(0x0D9488).into();
        theme.colors.primary_foreground = rgb(0x041210).into();
        theme.colors.button = rgb(BG_ELEVATED).into();
        theme.colors.button_hover = rgb(0x243044).into();
        theme.colors.button_active = rgb(0x1E293B).into();
        theme.colors.button_foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.button_primary = rgb(ACCENT_TEAL).into();
        theme.colors.button_primary_hover = rgb(ACCENT_TEAL_LIGHT).into();
        theme.colors.button_primary_active = rgb(0x0D9488).into();
        theme.colors.button_primary_foreground = rgb(0x041210).into();
        theme.colors.button_secondary = rgb(BG_ELEVATED).into();
        theme.colors.button_secondary_hover = rgb(0x243044).into();
        theme.colors.button_secondary_foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.border = rgb(BORDER_SUBTLE).into();
        theme.colors.input = rgb(BORDER_SUBTLE).into();
        theme.colors.ring = rgb(BORDER_FOCUS).into();
        theme.colors.link = rgb(ACCENT_TEAL_LIGHT).into();
        theme.colors.muted = rgb(BG_ELEVATED).into();
        theme.colors.muted_foreground = rgb(TEXT_MUTED).into();
        theme.colors.tab_bar = rgb(BG_APP).into();
        theme.colors.tab = rgb(BG_APP).into();
        theme.colors.tab_active = rgb(ACCENT_TEAL).into();
        theme.colors.tab_active_foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.tab_foreground = rgb(TEXT_MUTED).into();
    });
}
