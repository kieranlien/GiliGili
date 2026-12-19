use std::{
    cell::Cell,
    hash::{BuildHasher, RandomState},
};

use gpui_kit::{
    App, Axis, Background, linear_color_stop, linear_gradient, FontWeight, Rgba, Window,
    component::ThemeMode, rgb,
};
use material_colors::{
    color::Rgb,
    dislike::is_disliked,
    hct::Hct,
    scheme::Scheme,
    theme::{Schemes, ThemeBuilder},
};
use ui_core::{
    preferences::{
        DarkTheme, LightTheme, ThemeColors, ThemePreset, ThemeSettings, WallpaperAdjustments,
    },
    services::CurrentSettings,
};

use super::player;

const fn shade(color: u32, toward: u32, percent: u32) -> u32 {
    const fn channel(color: u32, toward: u32, shift: u32, percent: u32) -> u32 {
        let a = (color >> shift) & 0xff;
        let b = (toward >> shift) & 0xff;
        ((a * (100 - percent) + b * percent + 50) / 100) << shift
    }
    channel(color, toward, 16, percent)
        | channel(color, toward, 8, percent)
        | channel(color, toward, 0, percent)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StatusColor {
    pub ink: u32,
    pub tint: u32,
    pub on_fill: u32,
}

impl StatusColor {
    const fn new(ink: u32, tint: u32, on_fill: u32) -> Self {
        Self { ink, tint, on_fill }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WallpaperPanel {
    chrome_opacity: u8,
    chrome_divider: bool,
    opacity: u8,
    mask: u8,
    ink: u32,
    muted: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WallpaperColors {
    primary: u32,
    on_primary: u32,
    on_selection: u32,
    panel_accent: u32,
    panel_selection: u32,
    chrome_accent: u32,
    focus_ring: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    colors: Option<WallpaperColors>,
    mode: ThemeMode,
    panel: Option<WallpaperPanel>,
    pub background: u32,
    pub chrome: u32,
    pub popover: u32,
    pub surface: u32,
    pub input: u32,
    pub ink: u32,
    pub muted: u32,
    pub meta: u32,
    pub border: u32,
    pub accent: u32,
    pub hover: u32,
    pub pressed: u32,
    pub selection: u32,
    pub scrollbar_hover: u32,
    pub danger: StatusColor,
    pub warning: StatusColor,
    pub success: StatusColor,
    pub info: StatusColor,
    family: Accent,
    pub(super) primary_hover: u32,
    pub(super) primary_active: u32,
}

struct Base {
    background: u32,
    chrome: u32,
    surface: u32,
    popover: u32,
    ink: u32,
    muted: u32,
    meta: u32,
    input: u32,
    scrollbar_hover: u32,
    border: u32,
    hover: u32,
    pressed: u32,
}

impl Base {
    const GLACIER: Self = Self {
        background: 0xf4f9fd,
        chrome: 0xe6f1fa,
        surface: 0xfafcff,
        popover: 0xffffff,
        ink: 0x192e40,
        muted: 0x486176,
        meta: 0x546b80,
        input: 0x76899a,
        scrollbar_hover: 0x486176,
        border: shade(0xf4f9fd, 0, 9),
        hover: 0xe0ebf4,
        pressed: 0xd4e2ef,
    };
    const WHITE: Self = Self {
        background: 0xffffff,
        chrome: 0xf4f4f5,
        surface: 0xf8f8f9,
        popover: 0xffffff,
        ink: 0x242426,
        muted: 0x5c5c60,
        meta: 0x68686c,
        input: 0x86868b,
        scrollbar_hover: 0x5c5c60,
        border: shade(0xffffff, 0, 9),
        hover: 0xededee,
        pressed: 0xe3e3e5,
    };
    const WARM: Self = Self {
        background: 0xfaf9f6,
        chrome: 0xefeeea,
        surface: 0xfaf9f6,
        popover: 0xffffff,
        ink: 0x24292d,
        muted: 0x585f65,
        meta: 0x626c75,
        input: 0x888880,
        scrollbar_hover: 0x585f65,
        border: shade(0xfaf9f6, 0, 9),
        hover: 0xe8e7e1,
        pressed: 0xdfded7,
    };
    const MINT: Self = Self {
        background: 0xf7faf9,
        chrome: 0xeaf2ef,
        surface: 0xfbfcfc,
        popover: 0xffffff,
        ink: 0x20312e,
        muted: 0x50635f,
        meta: 0x5b6c69,
        input: 0x7a8a86,
        scrollbar_hover: 0x50635f,
        border: shade(0xf7faf9, 0, 9),
        hover: 0xe3ede9,
        pressed: 0xd8e5e0,
    };
    const DARK: Self = Self {
        background: 0x202429,
        chrome: 0x191d21,
        popover: 0x292e34,
        surface: 0x22272c,
        input: 0x727b85,
        ink: 0xeceff1,
        muted: 0x9ca3af,
        meta: 0x8b949f,
        border: 0x343a42,
        hover: 0x2c3239,
        pressed: 0x383f47,
        scrollbar_hover: 0xaab3bd,
    };
    const BLACK: Self = Self {
        background: 0x000000,
        chrome: 0x000000,
        popover: 0x151719,
        surface: 0x0d0f11,
        hover: 0x1b1e22,
        pressed: 0x282d33,
        ..Self::DARK
    };
    const PINE: Self = Self {
        background: 0x1e2625,
        chrome: 0x171e1d,
        popover: 0x293331,
        surface: 0x222c2a,
        input: 0x707f7c,
        ink: 0xecf2f0,
        muted: 0xa0afab,
        meta: 0x909f9b,
        border: 0x34403e,
        hover: 0x2c3735,
        pressed: 0x374341,
        scrollbar_hover: 0xacbbb7,
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Accent {
    Blue,
    Jade,
    Custom(u32),
}

struct AccentColors {
    fill: u32,
    hover: u32,
    active: u32,
    selection: u32,
}

impl Accent {
    const fn colors(self, mode: ThemeMode) -> AccentColors {
        match (self, mode) {
            (Self::Custom(fill), _) => AccentColors {
                fill,
                hover: shade(fill, 0xffffff, 10),
                active: shade(fill, 0, 10),
                selection: shade(Base::DARK.background, fill, 15),
            },
            (Self::Blue, ThemeMode::Light) => AccentColors {
                fill: 0x165d95,
                hover: 0x226da5,
                active: 0x124f80,
                selection: 0xdeeefc,
            },
            (Self::Blue, ThemeMode::Dark) => AccentColors {
                fill: 0x5ab8ff,
                hover: 0x6cc4ff,
                active: 0x489bd9,
                selection: 0x243b4d,
            },
            (Self::Jade, ThemeMode::Light) => AccentColors {
                fill: 0x11695c,
                hover: 0x19796a,
                active: 0x0c594e,
                selection: 0xd9efe9,
            },
            (Self::Jade, ThemeMode::Dark) => AccentColors {
                fill: 0x75cebb,
                hover: 0x8bd9c8,
                active: 0x61b5a4,
                selection: 0x263f39,
            },
        }
    }
}

struct StatusColors {
    danger: StatusColor,
    warning: StatusColor,
    success: StatusColor,
    info: StatusColor,
}

impl StatusColors {
    const LIGHT: Self = Self {
        danger: StatusColor::new(0x973740, 0xf5e6e5, 0xfff8f7),
        warning: StatusColor::new(0x7c5117, 0xf5eddc, 0xfffaf1),
        success: StatusColor::new(0x2d634a, 0xe7efe8, 0xf7fbf7),
        info: StatusColor::new(0x2a5e83, 0xe6eff5, 0xf7fbff),
    };
    const DARK: Self = Self {
        danger: StatusColor::new(0xf39c9d, 0x3b282d, 0x291316),
        warning: StatusColor::new(0xe9bd73, 0x392f21, 0x2b2012),
        success: StatusColor::new(0x90c5a1, 0x26382f, 0x12261a),
        info: StatusColor::new(0x96bede, 0x253644, 0x142331),
    };
}

impl Palette {
    pub const LIGHT: Self = Self::for_light(LightTheme::DEFAULT);
    pub const DARK: Self = Self::for_dark(DarkTheme::DEFAULT);

    pub const fn for_light(theme: LightTheme) -> Self {
        let (base, accent) = match theme {
            LightTheme::Glacier | LightTheme::Generated => (Base::GLACIER, Accent::Blue),
            LightTheme::White => (Base::WHITE, Accent::Blue),
            LightTheme::Warm => (Base::WARM, Accent::Blue),
            LightTheme::Mint => (Base::MINT, Accent::Jade),
        };
        Self::new(ThemeMode::Light, base, accent)
    }

    pub const fn for_dark(theme: DarkTheme) -> Self {
        let (base, accent) = match theme {
            DarkTheme::Default | DarkTheme::Generated => (Base::DARK, Accent::Blue),
            DarkTheme::Black => (Base::BLACK, Accent::Blue),
            DarkTheme::Pine => (Base::PINE, Accent::Jade),
        };
        Self::new(ThemeMode::Dark, base, accent)
    }

    const fn new(mode: ThemeMode, base: Base, family: Accent) -> Self {
        let accent = family.colors(mode);
        let status = match mode {
            ThemeMode::Light => StatusColors::LIGHT,
            ThemeMode::Dark => StatusColors::DARK,
        };
        Self {
            mode,
            panel: None,
            colors: None,
            family,
            background: base.background,
            chrome: base.chrome,
            popover: base.popover,
            surface: base.surface,
            ink: base.ink,
            muted: base.muted,
            meta: base.meta,
            input: base.input,
            scrollbar_hover: base.scrollbar_hover,
            border: base.border,
            hover: base.hover,
            pressed: base.pressed,
            accent: accent.fill,
            primary_hover: accent.hover,
            primary_active: accent.active,
            selection: accent.selection,
            danger: status.danger,
            warning: status.warning,
            success: status.success,
            info: status.info,
        }
    }

    pub fn random_seed(previous: u32) -> [u8; 3] {
        let hue = Hct::new(Rgb::from_u32(previous)).get_hue();
        let offset = 60 + RandomState::new().hash_one(previous) % 241;
        let mut color = Hct::from((hue + offset as f64) % 360., 54., 55.);
        if is_disliked(&color) {
            color.set_tone(72.);
        }
        let rgb = Rgb::from(color);
        [rgb.red, rgb.green, rgb.blue]
    }

    pub(in crate::ui) fn schemes(seed: Rgb) -> Schemes {
        ThemeBuilder::with_source(seed).build().schemes
    }

    pub fn generated([r, g, b]: [u8; 3], mode: ThemeMode) -> Self {
        thread_local! {
            static PAIR: Cell<Option<([u8; 3], Palette, Palette)>> = const { Cell::new(None) };
        }
        let seed = [r, g, b];
        let (_, light, dark) = PAIR.get().filter(|(key, ..)| *key == seed).unwrap_or_else(|| {
            let schemes = Self::schemes(Rgb::new(r, g, b));
            let make = |base: Self, scheme: &Scheme| {
                let palette = base.with_scheme(scheme);
                palette.customized(ThemeColors {
                    accent: Some(((palette.accent << 8) | 255).to_be_bytes()),
                    ..Default::default()
                })
            };
            let pair = (seed, make(Self::LIGHT, &schemes.light), make(Self::DARK, &schemes.dark));
            PAIR.set(Some(pair));
            pair
        });
        match mode {
            ThemeMode::Light => light,
            ThemeMode::Dark => dark,
        }
    }

    fn with_scheme(mut self, scheme: &Scheme) -> Self {
        self.background = scheme.surface.as_u32();
        self.chrome = scheme.surface_container.as_u32();
        self.surface = scheme.surface_container_low.as_u32();
        self.popover = if self.is_dark() {
            scheme.surface_container_high.as_u32()
        } else {
            scheme.surface_container_lowest.as_u32()
        };
        self.ink = scheme.on_surface.as_u32();
        self.muted = scheme.on_surface_variant.as_u32();
        self.meta = shade(self.muted, self.background, 15);
        self.border = scheme.outline_variant.as_u32();
        self.input = scheme.outline.as_u32();
        self.scrollbar_hover = self.muted;
        self.hover = shade(self.background, self.ink, 8);
        self.pressed = shade(self.background, self.ink, 13);
        self.accent = scheme.primary.as_u32();
        self
    }

    pub(in crate::ui) fn with_wallpaper_scheme(self, scheme: &Scheme) -> Self {
        let mut palette = self.with_scheme(scheme);
        palette.primary_hover = shade(palette.accent, palette.ink, 10);
        palette.primary_active = shade(palette.accent, palette.ink, 18);
        palette.selection = scheme.primary_container.as_u32();
        palette.colors = Some(WallpaperColors {
            primary: palette.accent,
            on_primary: scheme.on_primary.as_u32(),
            on_selection: scheme.on_primary_container.as_u32(),
            panel_accent: palette.accent,
            panel_selection: scheme.on_primary_container.as_u32(),
            chrome_accent: palette.accent,
            focus_ring: palette.accent,
        });
        palette
    }

    pub(in crate::ui) fn with_wallpaper(
        mut self,
        adjustments: WallpaperAdjustments,
        backdrop: Rgba,
    ) -> Self {
        let dark = self.is_dark();
        let adjustments = adjustments.normalized();
        let opacity = adjustments.interface_opacity(dark);
        let surface = rgb(self.surface).opacity(f32::from(opacity) / 100.);
        let paper = luminance(u32::from(backdrop) >> 8);
        let panel = luminance(u32::from(backdrop.blend(surface)) >> 8);
        let strength = if self.follows_wallpaper() { 100 } else { 75 };
        let readable = |color, background: f32, ratio: f32| {
            let limit = shade(color, if dark { 0xffffff } else { 0 }, strength);
            if dark {
                let min = (background + 0.05) * ratio - 0.05;
                adjust(color, limit, |l| l >= min)
            } else {
                let max = (background + 0.05) / ratio - 0.05;
                adjust(color, limit, |l| l <= max)
            }
        };
        self.panel = Some(WallpaperPanel {
            opacity,
            mask: adjustments.mask,
            chrome_opacity: adjustments.chrome_opacity,
            chrome_divider: adjustments.chrome_divider,
            ink: readable(self.ink, panel, 6.),
            muted: readable(self.muted, panel, 4.8),
        });
        self.ink = readable(self.ink, paper, 6.);
        self.muted = readable(self.muted, paper, 4.8);
        self.meta = readable(self.meta, paper, 4.5);
        if let Some(mut colors) = self.colors {
            let chrome = backdrop.blend(self.navigation_fill());
            let selection = self.selection_fill();
            let selected = luminance(u32::from(backdrop.blend(selection)) >> 8);
            let selected_chrome = luminance(u32::from(chrome.blend(selection)) >> 8);
            let selected_panel = luminance(u32::from(backdrop.blend(surface).blend(selection)) >> 8);
            colors.panel_selection = readable(colors.panel_selection, selected_panel, 4.5);
            colors.on_selection = readable(colors.on_selection, selected, 4.5);
            colors.chrome_accent = readable(colors.primary, selected_chrome, 4.5);
            colors.panel_accent = readable(colors.primary, panel, 4.5);
            colors.focus_ring = readable(colors.primary, paper, 3.);
            self.accent = readable(colors.primary, paper, 4.5);
            self.colors = Some(colors);
        }
        self
    }

    pub fn follows_wallpaper(self) -> bool {
        self.colors.is_some()
    }

    pub fn primary_fill(self) -> u32 {
        self.colors.map_or(self.accent, |colors| colors.primary)
    }

    pub fn selection_ink(self) -> u32 {
        self.colors.map_or(self.accent, |colors| colors.on_selection)
    }

    pub fn chrome_accent(self) -> u32 {
        self.colors.map_or(self.accent, |colors| colors.chrome_accent)
    }

    pub fn panel_accent(self) -> u32 {
        self.colors.map_or(self.accent, |colors| colors.panel_accent)
    }

    pub fn panel_selection(self) -> u32 {
        self.colors.map_or(self.accent, |colors| colors.panel_selection)
    }

    pub fn focus_ring(self) -> u32 {
        self.colors.map_or(self.accent, |colors| colors.focus_ring)
    }

    pub fn title_weight(self) -> FontWeight {
        if self.has_wallpaper() {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        }
    }

    pub fn panel_ink(self) -> u32 {
        self.panel.map_or(self.ink, |panel| panel.ink)
    }

    pub fn panel_muted(self) -> u32 {
        self.panel.map_or(self.muted, |panel| panel.muted)
    }

    pub fn has_wallpaper(self) -> bool {
        self.panel.is_some()
    }

    pub fn wallpaper_mask_alpha(self) -> Option<f32> {
        self.panel.map(|panel| f32::from(panel.mask) / 100.)
    }

    pub fn interface_alpha(self) -> f32 {
        f32::from(self.panel.map_or(100, |panel| panel.opacity)) / 100.
    }

    pub fn wallpaper(cx: &App) -> Option<Self> {
        cx.try_global::<Self>().copied().filter(|p| p.has_wallpaper())
    }

    pub fn hover_fill(self) -> Rgba {
        if self.has_wallpaper() {
            rgb(self.ink).opacity(0.06 + self.interface_alpha() * 0.06)
        } else {
            rgb(self.hover)
        }
    }

    pub fn subtle_fill(self) -> Rgba {
        self.hover_fill().opacity(self.interface_alpha())
    }

    pub fn panel_border(self) -> Rgba {
        if self.has_wallpaper() {
            rgb(self.ink).opacity(self.interface_alpha() * 0.15)
        } else {
            rgb(self.border)
        }
    }

    pub fn pressed_fill(self) -> Rgba {
        if self.has_wallpaper() {
            rgb(self.ink).opacity(0.1 + self.interface_alpha() * 0.10)
        } else {
            rgb(self.pressed)
        }
    }

    pub fn surface_fill(self) -> Rgba {
        rgb(self.surface).opacity(self.interface_alpha())
    }

    pub fn card_action_fill(self) -> Rgba {
        rgb(self.popover).opacity(0.65)
    }

    pub fn selection_fill(self) -> Rgba {
        if self.follows_wallpaper() {
            rgb(self.selection).opacity(self.interface_alpha())
        } else if self.has_wallpaper() {
            rgb(shade(self.selection, self.accent, 18)).opacity(self.interface_alpha() * 0.62)
        } else {
            rgb(self.selection)
        }
    }

    pub fn control_fill(self) -> Rgba {
        if !self.has_wallpaper() {
            return rgb(self.surface);
        }
        let color = if self.is_dark() {
            self.chrome
        } else {
            self.background
        };
        rgb(color).opacity(self.interface_alpha() * 0.36)
    }

    pub fn accent_fill(self, opacity: f32) -> Rgba {
        rgb(self.primary_fill()).opacity(opacity * self.interface_alpha())
    }

    pub fn soft_fill(self, opacity: f32) -> Rgba {
        if self.follows_wallpaper() {
            self.selection_fill()
        } else {
            self.accent_fill(opacity)
        }
    }

    pub fn field_fill(self) -> Rgba {
        if self.has_wallpaper() {
            self.control_fill()
        } else {
            rgb(self.background)
        }
    }

    pub fn segment_fill(self) -> Option<Rgba> {
        self.panel.map(|_| {
            let color = if self.is_dark() {
                self.pressed
            } else {
                self.popover
            };
            rgb(color).opacity(self.interface_alpha() * 0.82)
        })
    }

    pub fn card_colors(self) -> (Rgba, Rgba) {
        let Some(WallpaperPanel { opacity, .. }) = self.panel else {
            return (rgb(self.surface), rgb(self.hover));
        };
        let hover = (opacity + if self.is_dark() { 20 } else { 25 }).min(100);
        let color = rgb(if self.follows_wallpaper() {
            self.surface
        } else {
            self.popover
        });
        (color.opacity(self.interface_alpha()), color.opacity(f32::from(hover) / 100.))
    }

    pub fn reading_surface(self) -> Option<Rgba> {
        self.panel.map(|_| self.surface_fill())
    }

    pub fn navigation_divider(self) -> Rgba {
        match self.panel {
            Some(panel) if panel.chrome_divider => rgb(self.ink).opacity(0.12),
            Some(_) => gpui_kit::transparent_black().into(),
            None => self.panel_border(),
        }
    }

    fn mica(self, fill: Rgba, angle: f32, highlight_scale: f32) -> Background {
        let strength = 1. / fill.a.sqrt().max(0.5);
        let (light, shade) = if self.is_dark() {
            (0.085, 0.09)
        } else {
            (0.38, 0.045)
        };
        let highlight = fill.blend(rgb(0xffffff).opacity(light * strength * highlight_scale));
        let shadow = fill
            .blend(rgb(self.accent).opacity(0.035 * strength))
            .blend(rgb(0).opacity(shade * strength));
        linear_gradient(angle, linear_color_stop(highlight, 0.), linear_color_stop(shadow, 1.))
    }

    pub fn navigation_material(self, axis: Axis) -> Background {
        self.mica(
            self.navigation_fill(),
            match axis {
                Axis::Horizontal => 90.,
                Axis::Vertical => 180.,
            },
            1.,
        )
    }

    pub fn audio_material(self) -> Background {
        let fill = self.navigation_fill();
        let strength = 1. / fill.a.sqrt().max(0.5);
        let shade = if self.is_dark() { 0.09 } else { 0.045 };
        let start = fill
            .blend(rgb(self.accent).opacity(0.035 * strength))
            .blend(rgb(0).opacity(shade * strength));
        let end = start.blend(rgb(0).opacity(shade * strength));
        linear_gradient(90., linear_color_stop(start, 0.), linear_color_stop(end, 1.))
    }

    pub fn card_material(self, fill: Rgba) -> Background {
        self.mica(fill, 155., 1.)
    }

    pub fn card_edge(self, fill: Rgba) -> Rgba {
        rgb(self.ink).opacity(fill.a.sqrt() * if self.is_dark() { 0.045 } else { 0.09 })
    }

    pub fn navigation_fill(self) -> Rgba {
        let opacity = self.panel.map_or(1., |panel| f32::from(panel.chrome_opacity) / 100.);
        rgb(self.chrome).opacity(opacity)
    }

    pub fn chrome_divider(self) -> Rgba {
        if self.has_wallpaper() && self.chrome == self.background {
            gpui_kit::transparent_black().into()
        } else {
            self.panel_border()
        }
    }

    pub fn chrome_fill(self) -> Rgba {
        let opacity = if self.has_wallpaper() && self.chrome == self.background {
            0.
        } else {
            self.interface_alpha()
        };
        rgb(self.chrome).opacity(opacity)
    }

    pub fn on_accent(self) -> u32 {
        if let Some(colors) = self.colors {
            colors.on_primary
        } else if self.is_dark() {
            0x102735
        } else {
            0xffffff
        }
    }

    pub(super) fn danger_hover(self) -> u32 {
        if self.is_dark() { 0xf6aeae } else { 0xa2444a }
    }

    pub(super) fn danger_active(self) -> u32 {
        if self.is_dark() { 0xdf898e } else { 0x843038 }
    }

    pub(super) fn gallery(self) -> Self {
        Self::new(ThemeMode::Dark, Base::DARK, self.family)
    }

    pub fn player(self) -> Self {
        let dark = self.gallery();
        Self {
            background: player::STRIP,
            chrome: player::STRIP,
            ink: player::INK,
            border: player::BORDER,
            hover: player::HOVER,
            pressed: player::PRESSED,
            selection: shade(player::STRIP, dark.accent, 20),
            primary_hover: shade(dark.accent, 0xffffff, 13),
            primary_active: shade(dark.accent, 0, 10),
            ..dark
        }
    }

    pub const fn mode(self) -> ThemeMode {
        self.mode
    }

    pub const fn is_dark(self) -> bool {
        matches!(self.mode, ThemeMode::Dark)
    }

    pub fn current(window: &Window, cx: &App) -> Self {
        cx.try_global::<Self>()
            .copied()
            .unwrap_or_else(|| Self::for_theme(&cx.global::<CurrentSettings>().0.theme, window))
    }

    pub fn for_theme(theme: &ThemeSettings, window: &Window) -> Self {
        Self::for_mode(theme, theme.effective_mode(window.appearance()))
    }

    pub fn preset(theme: &ThemeSettings, preset: ThemePreset) -> Self {
        if let Some(seed) = theme.seed() {
            match preset {
                ThemePreset::Light(LightTheme::Generated) => {
                    return Self::generated(seed, ThemeMode::Light);
                }
                ThemePreset::Dark(DarkTheme::Generated) => {
                    return Self::generated(seed, ThemeMode::Dark);
                }
                _ => {}
            }
        }
        match preset {
            ThemePreset::Light(theme) => Self::for_light(theme),
            ThemePreset::Dark(theme) => Self::for_dark(theme),
        }
    }

    pub(super) fn for_mode(theme: &ThemeSettings, mode: ThemeMode) -> Self {
        Self::for_preset(theme, theme.preset(mode))
    }

    pub fn for_preset(theme: &ThemeSettings, preset: ThemePreset) -> Self {
        Self::preset(theme, preset).customized(theme.colors(preset))
    }

    pub fn customized(mut self, colors: ThemeColors) -> Self {
        if colors == ThemeColors::default() {
            return self;
        }
        let dark = self.is_dark();
        let paper = if dark { 0 } else { 0xffffff };
        let ink = if dark { 0xffffff } else { 0 };
        let surface = |color| adjust(color, paper, |l| if dark { l <= 0.055 } else { l >= 0.68 });
        if let Some(color) = colors.background {
            self.background = surface(blend(self.background, color));
            self.surface = shade(self.background, 0xffffff, if dark { 4 } else { 36 });
            self.popover = shade(self.background, 0xffffff, if dark { 7 } else { 70 });
            self.border = if dark {
                shade(self.background, self.ink, 12)
            } else {
                shade(self.background, 0, 9)
            };
            self.hover = shade(self.background, self.ink, 8);
            self.pressed = shade(self.background, self.ink, 13);
        }
        if let Some(color) = colors.chrome {
            self.chrome = surface(blend(self.chrome, color));
        }
        let limit = |surfaces: &[u32]| {
            let mut worst = luminance(paper);
            for &color in surfaces {
                let l = luminance(color);
                worst = if dark { worst.max(l) } else { worst.min(l) };
            }
            if dark {
                (worst + 0.05) * 4.5 - 0.05
            } else {
                (worst + 0.05) / 4.5 - 0.05
            }
        };
        let readable = |color, threshold| {
            adjust(color, ink, |l| if dark { l >= threshold } else { l <= threshold })
        };
        let text_limit = limit(&[self.background, self.chrome, self.surface, self.popover]);
        if colors.background.is_some() || colors.chrome.is_some() {
            self.muted = readable(self.muted, text_limit);
            self.meta = readable(self.meta, text_limit);
        }
        let requested = colors.accent.map_or(self.accent, |color| blend(self.accent, color));
        if colors.accent.is_some() {
            let media = adjust(requested, 0xffffff, |l| l >= 0.39);
            self.family = Accent::Custom(media);
        }
        let fill_limit = limit(&[
            self.background,
            self.chrome,
            self.popover,
            self.pressed,
            self.on_accent(),
        ]);
        let fill = readable(requested, fill_limit);
        self.selection = shade(self.background, fill, 13);
        self.accent = readable(fill, limit(&[self.selection]));
        if let Some(wallpaper) = &mut self.colors {
            wallpaper.primary = self.accent;
            wallpaper.on_selection = self.accent;
            wallpaper.panel_selection = self.accent;
        }
        if colors.accent.is_some() || self.accent != requested {
            let toward = if (luminance(self.accent) - luminance(ink)).abs() < 0.04 {
                paper
            } else {
                ink
            };
            self.primary_hover = shade(self.accent, toward, 10);
            self.primary_active = shade(self.accent, toward, 18);
        }
        self
    }
}

fn blend(base: u32, [r, g, b, a]: [u8; 4]) -> u32 {
    let alpha = u32::from(a);
    let mix = |base: u8, over: u8| {
        ((u32::from(base) * (255 - alpha) + u32::from(over) * alpha + 127) / 255) as u8
    };
    let [_, red, green, blue] = base.to_be_bytes();
    u32::from_be_bytes([0, mix(red, r), mix(green, g), mix(blue, b)])
}

fn adjust(color: u32, toward: u32, valid: impl Fn(f32) -> bool) -> u32 {
    if valid(luminance(color)) {
        return color;
    }
    if !valid(luminance(toward)) {
        return toward;
    }
    let mut low = 0;
    let mut high = 100;
    while high - low > 1 {
        let mid = (low + high) / 2;
        if valid(luminance(shade(color, toward, mid))) {
            high = mid;
        } else {
            low = mid;
        }
    }
    shade(color, toward, high)
}

fn luminance(color: u32) -> f32 {
    use std::sync::LazyLock;
    static LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
        std::array::from_fn(|i| {
            let c = i as f32 / 255.;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        })
    });
    let [_, r, g, b] = color.to_be_bytes();
    let linear = &*LINEAR;
    0.2126 * linear[r as usize] + 0.7152 * linear[g as usize] + 0.0722 * linear[b as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_text(foreground: u32, background: u32) {
        let a = luminance(foreground);
        let b = luminance(background);
        let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(contrast >= 4.5, "#{foreground:06x} on #{background:06x}: {contrast:.2}");
    }

    #[test]
    fn wallpaper_scheme_preserves_button_pairs_and_adapts_to_each_surface() {
        use material_colors::{color::Rgb, theme::ThemeBuilder};
        for seed in [0x7da5c2, 0x32bc77, 0x9933ff, 0xff8822, 0xe21a37] {
            let schemes = ThemeBuilder::with_source(Rgb::from_u32(seed)).build().schemes;
            for (base, scheme, backdrop) in [
                (Palette::LIGHT, schemes.light, 0x80919f),
                (Palette::DARK, schemes.dark, 0x555960),
            ] {
                for opacity in [0, 42, 100] {
                    let prefs = WallpaperAdjustments {
                        follow_colors: true,
                        interface_opacity: Some(opacity),
                        ..Default::default()
                    };
                    let p = base.with_wallpaper_scheme(&scheme).with_wallpaper(prefs, rgb(backdrop));
                    for fill in [p.primary_fill(), p.primary_hover, p.primary_active] {
                        check_text(p.on_accent(), fill);
                    }
                    let over = |fill| u32::from(rgb(backdrop).blend(fill)) >> 8;
                    check_text(p.accent, backdrop);
                    check_text(p.panel_accent(), over(p.surface_fill()));
                    check_text(p.selection_ink(), over(p.soft_fill(0.14)));
                    check_text(
                        p.panel_selection(),
                        u32::from(rgb(backdrop).blend(p.surface_fill()).blend(p.soft_fill(0.14))) >> 8,
                    );
                    check_text(
                        p.chrome_accent(),
                        u32::from(rgb(backdrop).blend(p.navigation_fill()).blend(p.selection_fill()))
                            >> 8,
                    );
                    assert_eq!(p.selection_fill().a, p.interface_alpha());
                    assert_eq!(p.primary_fill(), scheme.primary.as_u32());
                    assert!(p.danger == base.danger && p.success == base.success);
                    assert!(p.gallery() == base.gallery());
                }
            }
        }
    }

    #[test]
    fn wallpaper_text_uses_the_contrast_of_its_own_surface() {
        for (base, backdrop) in [(Palette::LIGHT, 0x738b9e), (Palette::DARK, 0x535862)] {
            let at = |opacity| {
                base.with_wallpaper(
                    WallpaperAdjustments {
                        interface_opacity: Some(opacity),
                        ..Default::default()
                    },
                    rgb(backdrop),
                )
            };
            let clear = at(0);
            let glass = at(42);
            let solid = at(100);
            for color in [clear.ink, clear.muted, clear.meta] {
                check_text(color, backdrop);
            }
            assert_ne!(clear.ink, clear.muted);
            assert_ne!(clear.muted, clear.meta);
            assert_eq!(clear.muted, clear.panel_muted());
            assert_eq!(glass.muted, solid.muted);
            assert_ne!(glass.panel_muted(), clear.panel_muted());
            assert_eq!(solid.panel_ink(), base.ink);
            assert_eq!(solid.panel_muted(), base.muted);
            check_text(glass.panel_muted(), u32::from(rgb(backdrop).blend(glass.surface_fill())) >> 8);
            assert_eq!(glass.accent, base.accent);
            assert_eq!(glass.title_weight(), FontWeight::SEMIBOLD);
            assert_eq!(base.title_weight(), FontWeight::MEDIUM);
            assert!(glass.player() == base.player());
        }
    }

    #[test]
    fn wallpaper_mask_is_independent_of_interface_opacity() {
        for base in [Palette::LIGHT, Palette::DARK] {
            assert_eq!(base.wallpaper_mask_alpha(), None);
            for mask in [0, 15, 65, 90, 255] {
                let adjustments = WallpaperAdjustments {
                    mask,
                    interface_opacity: Some(28),
                    ..Default::default()
                };
                let palette = base.with_wallpaper(adjustments, rgb(base.background));
                assert_eq!(palette.wallpaper_mask_alpha(), Some(adjustments.opacity(false)));
                assert_eq!(palette.interface_alpha(), 0.28);
            }
        }
    }

    #[test]
    fn wallpaper_opacity_reaches_panels_controls_and_selection() {
        for (base, rest, hover) in [
            (Palette::for_light(LightTheme::Glacier), 0.30, 0.55),
            (Palette::for_dark(DarkTheme::Default), 0.25, 0.45),
        ] {
            assert_eq!(base.card_colors(), (rgb(base.surface), rgb(base.hover)));
            assert!(base.reading_surface().is_none());
            assert_eq!(base.control_fill(), rgb(base.surface));
            assert_eq!(base.field_fill(), rgb(base.background));
            assert_eq!(base.subtle_fill(), rgb(base.hover));
            assert_eq!(base.panel_border(), rgb(base.border));
            let glass = base.with_wallpaper(Default::default(), rgb(base.background));
            let (fill, highlighted) = glass.card_colors();
            assert_eq!((fill.a, highlighted.a), (rest, hover));
            for percent in [0, 42, 100] {
                let custom = base.with_wallpaper(
                    WallpaperAdjustments {
                        interface_opacity: Some(percent),
                        ..Default::default()
                    },
                    rgb(base.background),
                );
                let (fill, highlighted) = custom.card_colors();
                assert_eq!(fill.a, f32::from(percent) / 100.);
                assert_eq!(custom.card_edge(fill).a == 0., percent == 0);
                assert!(highlighted.a >= fill.a && highlighted.a <= 1.);
                assert_eq!(custom.reading_surface().unwrap().a, fill.a);
                assert_eq!(custom.navigation_fill().a, 0.2);
                assert_eq!(custom.control_fill().a, fill.a * 0.36);
                assert_eq!(custom.panel_border().a, fill.a * 0.15);
                assert_eq!(custom.subtle_fill().a, custom.hover_fill().a * fill.a);
                assert_eq!(custom.field_fill(), custom.control_fill());
                assert_eq!(custom.accent_fill(0.14).a, fill.a * 0.14);
                assert_eq!(custom.selection_fill().a, fill.a * 0.62);
                assert_eq!(custom.segment_fill().unwrap().a, fill.a * 0.82);
            }
        }
    }

    #[test]
    fn wallpaper_chrome_is_independent_of_theme_colors_and_surface_opacity() {
        let glacier = Palette::for_light(LightTheme::Glacier);
        let matching = Palette { chrome: glacier.background, ..glacier };
        for base in [glacier, matching, Palette::DARK] {
            assert_eq!(base.navigation_fill(), rgb(base.chrome));
            assert_eq!(base.navigation_divider(), base.panel_border());
            let backdrop = rgb(base.background);
            let default = base.with_wallpaper(Default::default(), backdrop);
            assert_eq!(default.navigation_fill().a, 0.2);
            assert_eq!(default.navigation_divider().a, 0.);
            for chrome_opacity in [0, 37, 100] {
                for chrome_divider in [true, false] {
                    let prefs = WallpaperAdjustments {
                        interface_opacity: Some(0),
                        chrome_opacity,
                        chrome_divider,
                        ..Default::default()
                    };
                    let palette = base.with_wallpaper(prefs, backdrop);
                    assert_eq!(palette.navigation_fill().a, f32::from(chrome_opacity) / 100.);
                    assert_eq!(palette.navigation_divider().a > 0., chrome_divider);
                    assert_eq!(palette.chrome_fill().a, 0.);
                    assert_eq!(palette.chrome_divider().a, 0.);
                }
            }
        }
    }

    #[test]
    fn text_stays_readable_on_surfaces_and_interactive_states() {
        let light = LightTheme::ALL.map(Palette::for_light);
        let dark = DarkTheme::ALL.map(Palette::for_dark);
        for p in light.into_iter().chain(dark) {
            for surface in [p.background, p.chrome, p.surface] {
                check_text(p.meta, surface);
            }
            for surface in [p.background, p.chrome, p.surface, p.popover] {
                for text in [p.ink, p.muted, p.accent] {
                    check_text(text, surface);
                }
            }
            for state in [p.selection, p.hover, p.pressed] {
                check_text(p.ink, state);
                check_text(p.accent, state);
            }
            for fill in [p.accent, p.primary_hover, p.primary_active] {
                check_text(p.on_accent(), fill);
            }
            for status in [p.danger, p.warning, p.success, p.info] {
                check_text(status.ink, status.tint);
                check_text(status.on_fill, status.ink);
            }
            let player = p.player();
            check_text(player.accent, player.background);
            check_text(player.accent, player.selection);
        }
    }

    #[test]
    fn generated_themes_match_preview_and_keep_wallpaper_following_independent() {
        for seed in [
            [0; 3],
            [255; 3],
            [255, 0, 0],
            [255, 255, 0],
            [13, 133, 75],
            [64, 23, 235],
        ] {
            let mut theme = ThemeSettings::default();
            theme.generate(seed);
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                let base = Palette::for_mode(&theme, mode);
                assert!(base == Palette::generated(seed, mode));
                assert!(!base.has_wallpaper() && !base.follows_wallpaper());
                let glass = base.with_wallpaper(Default::default(), rgb(base.background));
                assert!(glass.has_wallpaper() && !glass.follows_wallpaper());
                for surface in [base.background, base.chrome, base.surface, base.popover] {
                    for ink in [base.ink, base.muted, base.meta, base.accent] {
                        check_text(ink, surface);
                    }
                }
                for state in [base.hover, base.pressed, base.selection] {
                    check_text(base.accent, state);
                }
                for fill in [base.accent, base.primary_hover, base.primary_active] {
                    check_text(base.on_accent(), fill);
                }
                let custom = base.customized(ThemeColors {
                    accent: Some([245, 1, 104, 255]),
                    ..Default::default()
                });
                assert_ne!(custom.primary_fill(), base.primary_fill());
                check_text(custom.on_accent(), custom.primary_fill());
            }
        }
    }

    #[test]
    fn custom_colors_preserve_readability_and_do_not_replace_presets() {
        let presets = LightTheme::ALL
            .map(Palette::for_light)
            .into_iter()
            .chain(DarkTheme::ALL.map(Palette::for_dark));
        for base in presets {
            assert!(base.customized(ThemeColors::default()) == base);
            for value in [
                [255, 255, 255, 255],
                [0, 0, 0, 255],
                [255, 0, 255, 255],
                [255, 255, 0, 255],
                [10, 45, 90, 127],
                [0, 255, 140, 255],
            ] {
                let p = base.customized(ThemeColors {
                    accent: Some(value),
                    background: Some(value),
                    chrome: Some(value),
                });
                for surface in [p.background, p.chrome, p.surface, p.popover] {
                    for text in [p.ink, p.muted, p.meta, p.accent] {
                        check_text(text, surface);
                    }
                }
                for surface in [p.hover, p.pressed, p.selection] {
                    check_text(p.accent, surface);
                }
                for fill in [p.accent, p.primary_hover, p.primary_active] {
                    check_text(p.on_accent(), fill);
                }
                check_text(p.player().accent, p.player().selection);
                check_text(p.gallery().accent, p.gallery().selection);
            }
        }
    }

    #[test]
    fn custom_accent_follows_the_preset_into_media_and_resets() {
        let mut theme = ThemeSettings::default();
        let preset = ThemePreset::Light(LightTheme::Glacier);
        theme.set_colors(
            preset,
            ThemeColors {
                accent: Some([169, 22, 75, 255]),
                ..Default::default()
            },
        );
        let current = Palette::for_mode(&theme, ThemeMode::Light);
        assert_eq!(current.accent, 0xa9164b);
        assert_eq!(current.background, Palette::LIGHT.background);
        assert_eq!(current.gallery().accent, current.player().accent);
        assert_ne!(current.player().accent, Palette::DARK.accent);
        assert!(Palette::for_mode(&theme, ThemeMode::Dark) == Palette::DARK);
        theme.set_colors(preset, ThemeColors::default());
        assert!(Palette::for_mode(&theme, ThemeMode::Light) == Palette::LIGHT);
    }

    #[test]
    fn media_keeps_the_accent_family_on_dark_surfaces() {
        assert_eq!(Palette::LIGHT.accent, 0x165d95);
        assert_eq!(Palette::DARK.accent, 0x5ab8ff);
        for (light, dark) in [
            (LightTheme::Glacier, DarkTheme::Default),
            (LightTheme::White, DarkTheme::Default),
            (LightTheme::Warm, DarkTheme::Default),
            (LightTheme::Mint, DarkTheme::Pine),
        ] {
            let p = Palette::for_light(light);
            let dark = Palette::for_dark(dark);
            assert_eq!(p.player().accent, dark.accent);
            assert_eq!(p.gallery().accent, dark.accent);
        }
        for p in DarkTheme::ALL.map(Palette::for_dark) {
            assert_eq!(p.player().accent, p.accent);
            assert_eq!(p.gallery().accent, p.accent);
        }
    }

    #[test]
    fn system_appearance_uses_the_saved_day_and_night_palettes() {
        use gpui_kit::WindowAppearance;
        use ui_core::preferences::AppearanceMode;

        let mut theme = ThemeSettings::default();
        theme.set_mode(AppearanceMode::System);
        theme.set_light(LightTheme::White);
        theme.set_dark(DarkTheme::Pine);
        for (appearance, expected) in [
            (WindowAppearance::Light, Palette::for_light(LightTheme::White)),
            (WindowAppearance::Dark, Palette::for_dark(DarkTheme::Pine)),
        ] {
            assert!(Palette::for_mode(&theme, theme.effective_mode(appearance)) == expected);
        }
    }
}
