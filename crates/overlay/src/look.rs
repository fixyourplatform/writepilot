//! Every visual parameter of the suggestion display in one place: hint ink, padding and gaps, the mirror panel, the
//! list window (emoji, Word Alternatives, Synonyms), the field icon, light and dark themes. A change of look is one edit here.
//!
//! Sizes are in typographic ems of the font being drawn (`*_em`) or in device-independent pixels (`*_dip`, 1/96 inch);
//! [`crate::geometry`] turns both into physical pixels.

/// An sRGB colour with straight (not premultiplied) alpha, components 0..=1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
        Rgba { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }
    }

    pub const fn with_alpha(self, a: f32) -> Rgba {
        Rgba { a, ..self }
    }

    /// Bytes 0..=255 of the opaque colour, for exact-colour checks of screenshots.
    pub fn rgb_bytes(self) -> [u8; 3] {
        [(self.r * 255.0).round() as u8, (self.g * 255.0).round() as u8, (self.b * 255.0).round() as u8]
    }
}

/// Colours of the mirror panel and the icon for one Windows theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub panel_background: Rgba,
    pub panel_border: Rgba,
    /// Suggestion text inside the panel (the field's own colour may not be readable on the panel).
    pub panel_text: Rgba,
    /// Shadow colour under the panel; its alpha is spread over the shadow width.
    pub shadow: Rgba,
    pub icon_background: Rgba,
    pub icon_border: Rgba,
    /// The icon's mark: the "typed" bar and the caret; the "suggested" bar uses it at `Look::icon_ghost_alpha`.
    pub icon_mark: Rgba,
    /// The list window: background (translucent over the blur, as the panel), border, item text.
    pub list_background: Rgba,
    pub list_border: Rgba,
    pub list_text: Rgba,
    /// Item numbers of Word Alternatives and Synonyms, and the emoji's short name.
    pub list_secondary: Rgba,
    /// Background and text of the marked item (the one `Tab` takes).
    pub list_selected_background: Rgba,
    pub list_selected_text: Rgba,
}

/// The icon's mark, every value a fraction of the icon's side: a solid "typed" bar, a caret, a translucent
/// "suggested" bar, all centred vertically except the caret's own top and bottom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IconMark {
    /// Thickness of both bars (drawn at least 1 px).
    pub bar_thickness: f32,
    /// The "typed" bar: left and right edges.
    pub typed_left: f32,
    pub typed_right: f32,
    /// The caret: left edge, width (drawn at least 1 px), top and bottom.
    pub caret_left: f32,
    pub caret_width: f32,
    pub caret_top: f32,
    pub caret_bottom: f32,
    /// The "suggested" bar: left and right edges.
    pub ghost_left: f32,
    pub ghost_right: f32,
}

/// The whole look.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// Hint in the line: opacity of the field's text colour (black at 0.45 is 140 on white).
    pub inline_alpha: f32,
    /// Hint in the line when the field does not report its text colour: on a light background
    /// ([`Look::inline_ink`]).
    pub inline_default_ink: Rgba,
    /// The same on a dark background.
    pub inline_dark_ink: Rgba,
    /// Transparent margin around the hint text inside its window, ems.
    pub inline_pad_em: f32,
    /// Fade of the windows when they appear and when they go, seconds for the whole way: the
    /// original's limit notice fades out in 0.25 s with an ease-out curve.
    pub fade_in_s: f32,
    pub fade_out_s: f32,
    /// The hint window width is rounded up to this many pixels; 1 = the text's own width (a wider
    /// window is an invisible rectangle the user picks up when taking a screenshot of a window).
    pub inline_width_step_px: i32,

    /// Mirror panel: inner padding left and right, ems.
    pub mirror_pad_x_em: f32,
    /// Mirror panel: inner padding top and bottom, ems.
    pub mirror_pad_y_em: f32,
    /// Gap between the panel and the field, ems, at least `mirror_gap_min_px` (at 225 %: 5 px).
    pub mirror_gap_em: f32,
    pub mirror_gap_min_px: i32,
    /// Border width, ems, at least 1 px.
    pub mirror_border_em: f32,
    pub mirror_corner_dip: f32,
    /// Shadow width around the panel, DIPs; 0 = no shadow.
    pub mirror_shadow_dip: f32,
    /// Shadow offset downwards, DIPs.
    pub mirror_shadow_offset_dip: f32,
    /// The panel wraps its text at the field's width, but never narrower than this, ems.
    pub mirror_min_width_em: f32,
    /// Blur what lies under the panel where Windows allows it (Windows 11); the panel's own
    /// background and border are then translucent tints over the blur (their alpha in [`Theme`]). Without blur the
    /// same tints lie over the unblurred screen.
    pub mirror_backdrop: bool,
    /// Weight of the blur under the panel, the plate under the hint in the line and the list window, 0..=1: the
    /// opacity of the blurred layer over the unblurred screen. 1: what lies
    /// under them is only soft spots. 0.5 let a quarter of the unblurred screen through and kept the text under the
    /// panel readable.
    pub mirror_backdrop_weight: f32,
    /// Fill of the plate under the hint in the line over the blurred screen, 0..=1; black or white by the screen
    /// under it ([`crate::pixel::plate_under`]).
    pub inline_plate_alpha: f32,
    /// Corner radius of that plate, DIP.
    pub inline_plate_corner_dip: f32,
    /// Font of the panel when the field's font is unknown: the system message font, scaled by this factor.
    pub mirror_system_font_scale: f32,
    /// Font of the panel when the system does not answer for its message font: family and size, points.
    pub mirror_fallback_family: &'static str,
    pub mirror_fallback_size_pt: f32,
    /// Family drawn instead of the field's when the field's family is not installed here.
    pub substitute_family: &'static str,

    /// Icon: side of the square, DIPs.
    pub icon_size_dip: f32,
    /// Icon: gap to the field, DIPs.
    pub icon_gap_dip: f32,
    pub icon_corner_dip: f32,
    pub icon_border_dip: f32,
    /// Icon: opacity of the "suggested" bar.
    pub icon_ghost_alpha: f32,
    pub icon_mark: IconMark,

    /// List window: inner padding of the panel left and right, and top and bottom, ems of the list font.
    pub list_pad_x_em: f32,
    pub list_pad_y_em: f32,
    /// Padding inside an item (the marked item's background reaches it), left and right, top and bottom, ems.
    pub list_item_pad_x_em: f32,
    pub list_item_pad_y_em: f32,
    /// Gap between the lead column (number or emoji) and the item text, ems.
    pub list_column_gap_em: f32,
    /// The panel is never narrower than this, ems.
    pub list_min_width_em: f32,
    /// Gap between the caret (or the selection) and the panel, DIPs.
    pub list_gap_dip: f32,
    /// Border width, DIPs, at least 1 px.
    pub list_border_dip: f32,
    pub list_corner_dip: f32,
    /// Corner radius of the marked item's background, DIPs.
    pub list_item_corner_dip: f32,
    /// Shadow width around the panel and its downward offset, DIPs; 0 = no shadow.
    pub list_shadow_dip: f32,
    pub list_shadow_offset_dip: f32,
    /// Font of the list: the system message font scaled by this factor (a list belongs to no field font).
    pub list_font_scale: f32,
    /// Family of the emoji column, drawn with colour glyphs.
    pub list_emoji_family: &'static str,
    /// The suggestion strip: place numbers in the list font scaled by this factor, in
    /// `list_secondary`; gap between a number and its place's content, ems of the list font; side of the WritePilot
    /// mark of place 0, ems.
    pub strip_number_scale: f32,
    pub strip_number_gap_em: f32,
    pub strip_mark_em: f32,

    pub light: Theme,
    pub dark: Theme,
}

/// Opacity of the fill of the mirror panel and of the list window over the full blur, both themes:
/// dark and translucent, while 30 % of the blurred screen still shows as
/// soft spots. At 0.85 over the heavy blur the panel looked solid; 0.5 went
/// with a half-weight blur that left the text under it sharp.
const PANEL_TINT: f32 = 0.7;

/// The look the product uses.
pub const LOOK: Look = Look {
    inline_alpha: 0.45,
    inline_default_ink: Rgba::rgb(0, 0, 0),
    inline_dark_ink: Rgba::rgb(0xFF, 0xFF, 0xFF),
    inline_pad_em: 0.1,
    inline_width_step_px: 1,
    fade_in_s: 0.12,
    fade_out_s: 0.25,

    mirror_pad_x_em: 0.35,
    mirror_pad_y_em: 0.2,
    mirror_gap_em: 0.15,
    mirror_gap_min_px: 2,
    mirror_border_em: 1.0 / 16.0,
    mirror_corner_dip: 8.0,
    mirror_shadow_dip: 3.0,
    mirror_shadow_offset_dip: 1.0,
    mirror_min_width_em: 6.0,
    mirror_backdrop: true,
    mirror_backdrop_weight: 1.0,
    inline_plate_alpha: 0.5,
    inline_plate_corner_dip: 4.0,
    mirror_system_font_scale: 1.0,
    mirror_fallback_family: "Segoe UI",
    mirror_fallback_size_pt: 9.0,
    substitute_family: "Segoe UI",

    icon_size_dip: 16.0,
    icon_gap_dip: 6.0,
    icon_corner_dip: 4.0,
    icon_border_dip: 1.0,
    icon_ghost_alpha: 0.45,
    icon_mark: IconMark {
        bar_thickness: 0.14,
        typed_left: 0.2,
        typed_right: 0.47,
        caret_left: 0.52,
        caret_width: 0.07,
        caret_top: 0.28,
        caret_bottom: 0.72,
        ghost_left: 0.62,
        ghost_right: 0.8,
    },

    list_pad_x_em: 0.25,
    list_pad_y_em: 0.25,
    list_item_pad_x_em: 0.5,
    list_item_pad_y_em: 0.2,
    list_column_gap_em: 0.6,
    list_min_width_em: 4.0,
    list_gap_dip: 4.0,
    list_border_dip: 1.0,
    list_corner_dip: 6.0,
    list_item_corner_dip: 4.0,
    list_shadow_dip: 3.0,
    list_shadow_offset_dip: 1.0,
    list_font_scale: 1.0,
    list_emoji_family: "Segoe UI Emoji",
    strip_number_scale: 0.8,
    strip_number_gap_em: 0.3,
    strip_mark_em: 1.5,

    light: Theme {
        panel_background: Rgba::rgb(0xF4, 0xF4, 0xF4).with_alpha(PANEL_TINT),
        panel_border: Rgba::rgb(0xA0, 0xA0, 0xA0).with_alpha(0.85),
        panel_text: Rgba::rgb(0, 0, 0).with_alpha(0.45),
        shadow: Rgba::rgb(0, 0, 0).with_alpha(0.12),
        icon_background: Rgba::rgb(0xF4, 0xF4, 0xF4),
        icon_border: Rgba::rgb(0xA0, 0xA0, 0xA0),
        icon_mark: Rgba::rgb(0x40, 0x40, 0x40),
        list_background: Rgba::rgb(0xF4, 0xF4, 0xF4).with_alpha(PANEL_TINT),
        list_border: Rgba::rgb(0xA0, 0xA0, 0xA0),
        list_text: Rgba::rgb(0x1A, 0x1A, 0x1A),
        list_secondary: Rgba::rgb(0x6E, 0x6E, 0x6E),
        list_selected_background: Rgba::rgb(0xD6, 0xE4, 0xF5),
        list_selected_text: Rgba::rgb(0, 0, 0),
    },
    dark: Theme {
        panel_background: Rgba::rgb(0x2B, 0x2B, 0x2B).with_alpha(PANEL_TINT),
        panel_border: Rgba::rgb(0x5C, 0x5C, 0x5C).with_alpha(0.85),
        panel_text: Rgba::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.6),
        shadow: Rgba::rgb(0, 0, 0).with_alpha(0.3),
        icon_background: Rgba::rgb(0x2B, 0x2B, 0x2B),
        icon_border: Rgba::rgb(0x5C, 0x5C, 0x5C),
        icon_mark: Rgba::rgb(0xE0, 0xE0, 0xE0),
        list_background: Rgba::rgb(0x2B, 0x2B, 0x2B).with_alpha(PANEL_TINT),
        list_border: Rgba::rgb(0x5C, 0x5C, 0x5C),
        list_text: Rgba::rgb(0xF0, 0xF0, 0xF0),
        list_secondary: Rgba::rgb(0xA8, 0xA8, 0xA8),
        list_selected_background: Rgba::rgb(0x3D, 0x4D, 0x63),
        list_selected_text: Rgba::rgb(0xFF, 0xFF, 0xFF),
    },
};

impl Look {
    pub fn theme(&self, dark: bool) -> &Theme {
        if dark { &self.dark } else { &self.light }
    }

    /// Ink of the hint in the line and where it came from: the field's text colour at `inline_alpha` (`field`); a
    /// field that tells none gets black or white at the same alpha by the background under the line, the most
    /// frequent grey of the strip the baseline fit took, darker than the middle (128) taking white (`screen`); without
    /// a strip, by the Windows theme (`theme`).
    pub fn inline_ink(&self, field_color: Option<Rgba>, background: Option<u8>, dark_theme: bool) -> (Rgba, &'static str) {
        let (color, source) = match (field_color, background) {
            (Some(c), _) => (c, "field"),
            (None, Some(b)) => (if b < 128 { self.inline_dark_ink } else { self.inline_default_ink }, "screen"),
            (None, None) => (if dark_theme { self.inline_dark_ink } else { self.inline_default_ink }, "theme"),
        };
        (color.with_alpha(self.inline_alpha), source)
    }
}

/// Colour from a Win32 `COLORREF` (0x00BBGGRR), the form UI Automation gives for `ForegroundColor`.
pub fn from_colorref(value: u32) -> Rgba {
    Rgba::rgb((value & 0xFF) as u8, ((value >> 8) & 0xFF) as u8, ((value >> 16) & 0xFF) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test picture of 2026-11-20: at one em the mark's caret was 0.44 em, lower than a small letter, and
    /// place 0 read as a speck «-|-». Its caret is as tall as a capital of the list font (Segoe UI: 0.7 em), its bars
    /// span about a word's width.
    #[test]
    fn strip_mark_is_as_tall_as_a_capital_letter_of_the_list_font() {
        let m = LOOK.icon_mark;
        assert!(LOOK.strip_mark_em * (m.caret_bottom - m.caret_top) >= 0.65, "caret {} em", LOOK.strip_mark_em * (m.caret_bottom - m.caret_top));
        assert!(LOOK.strip_mark_em * (m.ghost_right - m.typed_left) >= 0.9, "bars {} em", LOOK.strip_mark_em * (m.ghost_right - m.typed_left));
    }

    #[test]
    fn hint_ink_is_the_field_colour_at_045_or_by_the_background_or_the_theme() {
        let ink = |c, b, d| {
            let (i, s) = LOOK.inline_ink(c, b, d);
            (i.rgb_bytes(), i.a, s)
        };
        // the field's colour wins over the screen and the theme
        assert_eq!(ink(Some(from_colorref(0x00_30_20_10)), Some(20), true), ([0x10, 0x20, 0x30], 0.45, "field"));
        // Telegram's dark theme: no colour, background 0x17 under the line -> white at 0.45
        assert_eq!(ink(None, Some(0x17), false), ([255, 255, 255], 0.45, "screen"));
        assert_eq!(ink(None, Some(127), false), ([255, 255, 255], 0.45, "screen"));
        assert_eq!(ink(None, Some(128), true), ([0, 0, 0], 0.45, "screen"));
        // no strip of the screen: the Windows theme
        assert_eq!(ink(None, None, true), ([255, 255, 255], 0.45, "theme"));
        assert_eq!(ink(None, None, false), ([0, 0, 0], 0.45, "theme"));
    }

    #[test]
    fn colorref_is_bgr_in_the_low_three_bytes() {
        assert_eq!(from_colorref(0x0000_00FF).rgb_bytes(), [255, 0, 0]);
        assert_eq!(from_colorref(0x00FF_0000).rgb_bytes(), [0, 0, 255]);
        // The high byte (COLORREF flags) is ignored.
        assert_eq!(from_colorref(0x0100_FF00).rgb_bytes(), [0, 255, 0]);
    }

    #[test]
    fn themes_differ_and_light_panel_matches_the_probe() {
        assert_eq!(LOOK.theme(false).panel_background.rgb_bytes(), [0xF4, 0xF4, 0xF4]);
        assert_eq!(LOOK.theme(false).panel_border.rgb_bytes(), [0xA0, 0xA0, 0xA0]);
        assert_eq!(LOOK.theme(true).panel_background.rgb_bytes(), [0x2B, 0x2B, 0x2B]);
        // the screen under the panel is fully blurred, nothing
        // of it shows sharp; at 0.5 a quarter of it did and the text under the panel stayed readable
        assert_eq!(LOOK.mirror_backdrop_weight, 1.0);
        for dark in [false, true] {
            let tint = LOOK.theme(dark).panel_background.a;
            let sharp = (1.0 - tint) * (1.0 - LOOK.mirror_backdrop_weight);
            assert_eq!(sharp, 0.0, "the unblurred screen shows through the panel");
            // the blurred screen still shows as soft spots (at 0.85 the panel looked solid), yet the
            // panel stays dark enough to read on a white page
            let blurred = (1.0 - tint) * LOOK.mirror_backdrop_weight;
            assert!((0.2..=0.35).contains(&blurred), "{blurred} of the blurred screen shows through the panel");
        }
    }

    #[test]
    fn list_matches_the_mirror_panel_and_marks_the_item_visibly() {
        for dark in [false, true] {
            let t = LOOK.theme(dark);
            // The same tint as the panel, translucent over the same blur; before
            // it the list stayed opaque.
            assert_eq!(t.list_background, t.panel_background);
            assert_eq!(t.list_border, t.panel_border.with_alpha(1.0));
            assert_ne!(t.list_selected_background, t.list_background);
        }
        assert_eq!(LOOK.theme(false).list_selected_background.rgb_bytes(), [0xD6, 0xE4, 0xF5]);
        assert_eq!(LOOK.theme(true).list_selected_background.rgb_bytes(), [0x3D, 0x4D, 0x63]);
    }
}
