//! Calm `magpie`-inspired light and dark palette tokens synced to `gpui-component`.

use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, px, rgb, rgba};

/// Resolved surface, hairline, typography, and accent colors for the custom shell.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub sidebar: Hsla,
    pub sidebar_border: Hsla,
    pub sidebar_active_bg: Hsla,
    pub sidebar_active_border: Hsla,
    pub sidebar_hover: Hsla,
    pub canvas: Hsla,
    pub surface_subtle: Hsla,
    pub surface_hover: Hsla,
    pub hairline: Hsla,
    pub border_control: Hsla,
    pub ink: Hsla,
    pub ink_secondary: Hsla,
    pub ink_muted: Hsla,
    pub ink_faint: Hsla,
    pub emerald: Hsla,
    pub emerald_bright: Hsla,
    pub emerald_soft: Hsla,
    pub amber: Hsla,
    pub rose: Hsla,
    pub rose_hover: Hsla,
    pub primary_btn_bg: Hsla,
    pub primary_btn_hover: Hsla,
    pub primary_btn_fg: Hsla,
    pub brand_bg: Hsla,
    pub brand_fg: Hsla,
    pub seg_track: Hsla,
    pub seg_active_bg: Hsla,
    pub seg_active_border: Hsla,
    pub win_close_hover: Hsla,
}

impl Palette {
    pub fn for_mode(is_dark: bool) -> Self {
        if is_dark { Self::dark() } else { Self::light() }
    }

    pub fn light() -> Self {
        Self {
            sidebar: rgb(0xF7F8FA).into(),
            sidebar_border: rgb(0xE8EAEE).into(),
            sidebar_active_bg: rgb(0xFFFFFF).into(),
            sidebar_active_border: rgb(0xE3E6EC).into(),
            sidebar_hover: rgb(0xECEFF3).into(),
            canvas: rgb(0xFFFFFF).into(),
            surface_subtle: rgb(0xF7F8FA).into(),
            surface_hover: rgb(0xF4F5F7).into(),
            hairline: rgb(0xECEEF2).into(),
            border_control: rgb(0xE1E4EA).into(),
            ink: rgb(0x181A1F).into(),
            ink_secondary: rgb(0x4B5563).into(),
            ink_muted: rgb(0x6B7280).into(),
            ink_faint: rgb(0x9CA3AF).into(),
            emerald: rgb(0x059669).into(),
            emerald_bright: rgb(0x10B981).into(),
            emerald_soft: rgb(0xECFDF5).into(),
            amber: rgb(0xD97706).into(),
            rose: rgb(0xDC2626).into(),
            rose_hover: rgb(0xB91C1C).into(),
            primary_btn_bg: rgb(0x181A1F).into(),
            primary_btn_hover: rgb(0x2B2F38).into(),
            primary_btn_fg: rgb(0xFFFFFF).into(),
            brand_bg: rgb(0x181A1F).into(),
            brand_fg: rgb(0xFFFFFF).into(),
            seg_track: rgb(0xF2F4F7).into(),
            seg_active_bg: rgb(0xFFFFFF).into(),
            seg_active_border: rgb(0xDFE3E8).into(),
            win_close_hover: rgb(0xE81123).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            sidebar: rgb(0x14161A).into(),
            sidebar_border: rgb(0x232730).into(),
            sidebar_active_bg: rgb(0x20242C).into(),
            sidebar_active_border: rgb(0x2E333E).into(),
            sidebar_hover: rgb(0x1C1F26).into(),
            canvas: rgb(0x1A1D22).into(),
            surface_subtle: rgb(0x1E2228).into(),
            surface_hover: rgb(0x22262E).into(),
            hairline: rgb(0x272B33).into(),
            border_control: rgb(0x313641).into(),
            ink: rgb(0xF3F4F6).into(),
            ink_secondary: rgb(0xCBD5E1).into(),
            ink_muted: rgb(0x9CA3AF).into(),
            ink_faint: rgb(0x6B7280).into(),
            emerald: rgb(0x10B981).into(),
            emerald_bright: rgb(0x34D399).into(),
            emerald_soft: rgb(0x0D281F).into(),
            amber: rgb(0xF59E0B).into(),
            rose: rgb(0xF87171).into(),
            rose_hover: rgb(0xEF4444).into(),
            primary_btn_bg: rgb(0x059669).into(),
            primary_btn_hover: rgb(0x10B981).into(),
            primary_btn_fg: rgb(0xFFFFFF).into(),
            brand_bg: rgb(0x10B981).into(),
            brand_fg: rgb(0x041C14).into(),
            seg_track: rgb(0x22262E).into(),
            seg_active_bg: rgb(0x1A1D22).into(),
            seg_active_border: rgb(0x343A46).into(),
            win_close_hover: rgb(0xE81123).into(),
        }
    }
}

/// Apply the calm light or dark palette to `gpui-component`'s global `Theme`.
pub fn apply_theme(is_dark: bool, cx: &mut App) {
    let mode = if is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);

    let p = Palette::for_mode(is_dark);
    let thumb: Hsla = if is_dark {
        rgba(0xFFFFFF40).into()
    } else {
        rgba(0x181A1F38).into()
    };
    let thumb_hover: Hsla = if is_dark {
        rgba(0xFFFFFF66).into()
    } else {
        rgba(0x181A1F5E).into()
    };

    Theme::update(cx, |theme| {
        theme.shadow = false;
        theme.focus_ring = false;
        theme.radius = px(7.);
        theme.radius_lg = px(10.);
        theme.scrollbar_mode = ScrollbarMode::Always;

        #[cfg(target_os = "windows")]
        {
            theme.font_family = "Microsoft YaHei UI".into();
        }

        let c = &mut theme.colors;
        c.background = p.canvas;
        c.foreground = p.ink;
        c.muted = p.surface_subtle;
        c.muted_foreground = p.ink_muted;
        c.popover = if is_dark { p.surface_subtle } else { p.canvas };
        c.popover_foreground = p.ink;
        c.border = p.hairline;
        c.input = p.border_control;
        c.ring = p.emerald_bright;

        c.sidebar = p.sidebar;
        c.sidebar_foreground = p.ink_secondary;
        c.sidebar_accent = p.sidebar_active_bg;
        c.sidebar_accent_foreground = p.ink;
        c.sidebar_border = p.sidebar_border;

        c.primary = p.primary_btn_bg;
        c.primary_hover = p.primary_btn_hover;
        c.primary_active = p.primary_btn_hover;
        c.primary_foreground = p.primary_btn_fg;
        c.button_primary = p.primary_btn_bg;
        c.button_primary_hover = p.primary_btn_hover;
        c.button_primary_active = p.primary_btn_hover;
        c.button_primary_foreground = p.primary_btn_fg;

        c.secondary = p.seg_track;
        c.secondary_hover = p.surface_hover;
        c.secondary_active = p.border_control;
        c.secondary_foreground = p.ink;
        c.button_secondary = p.seg_track;
        c.button_secondary_hover = p.surface_hover;
        c.button_secondary_active = p.border_control;
        c.button_secondary_foreground = p.ink;

        c.accent = p.surface_hover;
        c.accent_foreground = p.ink;
        c.list = p.canvas;
        c.list_even = p.canvas;
        c.list_hover = p.surface_hover;
        c.list_active = p.emerald_soft;
        c.list_active_border = p.emerald_bright;

        c.success = p.emerald;
        c.warning = p.amber;
        c.danger = p.rose;
        c.button_danger = p.rose;
        c.button_danger_hover = p.rose_hover;
        c.button_danger_active = p.rose_hover;
        c.button_danger_foreground = rgb(0xFFFFFF).into();

        c.title_bar = p.canvas;
        c.title_bar_border = p.hairline;
        c.status_bar = p.canvas;
        c.status_bar_border = p.hairline;

        c.switch = if is_dark {
            rgb(0x2F3541).into()
        } else {
            rgb(0xE1E4EA).into()
        };
        c.switch_thumb = if is_dark {
            rgb(0xF3F4F6).into()
        } else {
            rgb(0xFFFFFF).into()
        };

        c.tab_bar = p.canvas;
        c.tab_bar_segmented = p.seg_track;
        c.tab_active = p.seg_active_bg;
        c.tab_active_foreground = p.ink;
        c.tab_foreground = p.ink_muted;

        c.scrollbar = gpui_kit::transparent_black();
        c.scrollbar_thumb = thumb;
        c.scrollbar_thumb_hover = thumb_hover;
        c.window_border = p.sidebar_border;
    });
}
