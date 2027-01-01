//! Model adapter: converts `cloudwind-shelf-core` models into Slint UI structs, manages
//! virtualized horizontal window slicing, multi-select state, and empty-state messaging.

use std::collections::HashSet;

use cloudwind_shelf_core::{
    apply_tokens_to_filter, Category, CategoryColorPreset, CategoryId, Counts, Device, DeviceId,
    DeviceType, Item, ItemId, Kind, Lane, LibraryFilter, LibraryTab, LinkImageKind, Payload, Query,
    SearchSuggestion, SearchToken, SendProgress, SendState, TypeFilter, CATEGORY_COLORS_MUTED,
    CATEGORY_COLORS_TONAL,
};
use slint::{Color, ModelRc, SharedString, VecModel};

use crate::{
    code_card::{detect_code_language, tokenize_code_preview},
    format::{
        elide_one_line, extract_domain, file_extension_badge, file_family, format_compact_time,
        format_compact_ttl, format_relative_time, format_size, format_ttl_countdown,
        item_primary_text, link_path_display, parse_hex_rgba, rgb_label, source_badge_info,
        source_glyph, use_dark_text_on_card, use_dark_text_on_color,
    },
    placeholder::{is_svg_item, ThumbnailCache},
    CardData, CardKind, CategoryColorSwatch, CategoryOption, CodeLine, CodeSpan, DeviceChipData,
    tab_drop, FilterChipData, LinkArtwork, SearchSuggestionData, SearchTokenData, SendStatusData,
    SendTargetData, TabChipData,
};

/// Which tab is active in Normal mode. Quick Send is never mixed with other items: there is no
/// combined "All" view. The Clipboard/History lane is labeled `"All"` in the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveTab {
    Favorites,
    QuickSend,
    History,
    Category(String),
}

impl ActiveTab {
    pub fn from_tab_id(id: &str) -> Self {
        match id {
            "favorites" => Self::Favorites,
            "quick-send" => Self::QuickSend,
            // Legacy `"all"` maps to the History (Clipboard) lane so Quick Send is never mixed in.
            "history" | "all" => Self::History,
            other => Self::Category(other.to_owned()),
        }
    }

    pub fn tab_id(&self) -> String {
        match self {
            Self::Favorites => "favorites".to_owned(),
            Self::QuickSend => "quick-send".to_owned(),
            Self::History => "history".to_owned(),
            Self::Category(id) => id.clone(),
        }
    }

    pub fn to_library_tab(&self) -> LibraryTab {
        match self {
            Self::Favorites => LibraryTab::Favorites,
            Self::QuickSend => LibraryTab::QuickSend,
            Self::History => LibraryTab::History,
            Self::Category(id) => LibraryTab::Category(CategoryId(id.clone())),
        }
    }

    /// Combine this tab, an optional type filter pill, and the search text (with optional leading
    /// `type:<kind>` qualifier) using AND semantics. Returns `None` when a selected type filter
    /// and a `type:` search qualifier are mutually exclusive (meaning zero items can match).
    pub fn to_filter(
        &self,
        selected_type: Option<TypeFilter>,
        search_query: &str,
    ) -> Option<LibraryFilter> {
        self.to_filter_with_tokens(selected_type, &[], search_query, None)
    }

    /// Combine this tab, an optional type filter pill, stacked inline Power Search filter chips,
    /// and free-text search using AND semantics.
    pub fn to_filter_with_tokens(
        &self,
        selected_type: Option<TypeFilter>,
        tokens: &[SearchToken],
        search_query: &str,
        now: Option<u64>,
    ) -> Option<LibraryFilter> {
        // Merge Grid type filter pill with any SearchToken::Kind chip.
        let token_kind = tokens.iter().find_map(|t| match t {
            SearchToken::Kind(k) => Some(*k),
            _ => None,
        });
        let base_kind = match (selected_type, token_kind) {
            (None, k) | (k, None) => k,
            (Some(a), Some(b)) if a == b => Some(a),
            (Some(TypeFilter::Text), Some(TypeFilter::Code))
            | (Some(TypeFilter::Code), Some(TypeFilter::Text)) => Some(TypeFilter::Code),
            (Some(_), Some(_)) => return None,
        };
        let trimmed = search_query.trim();
        let (kind, search) = match Query::shelf_search(trimmed) {
            Query::TypedSearch {
                kind: search_kind,
                search,
            } => {
                let merged = match base_kind {
                    None => Some(search_kind),
                    Some(pill) if pill == search_kind => Some(pill),
                    Some(TypeFilter::Text) if search_kind == TypeFilter::Code => {
                        Some(TypeFilter::Code)
                    }
                    Some(TypeFilter::Code) if search_kind == TypeFilter::Text => {
                        Some(TypeFilter::Code)
                    }
                    Some(_) => return None,
                };
                (merged, search)
            }
            _ => (base_kind, trimmed.to_owned()),
        };
        let mut filter = LibraryFilter {
            tab: self.to_library_tab(),
            kind,
            now,
            search,
            ..Default::default()
        };
        apply_tokens_to_filter(&mut filter, tokens);
        // Preserve merged kind (in case `type:code` narrowed a `Text` pill/token).
        filter.kind = kind;
        Some(filter)
    }
}

/// Build Slint chip rows for the active inline Power Search tokens.
pub fn build_search_token_chips(tokens: &[SearchToken]) -> Vec<SearchTokenData> {
    tokens
        .iter()
        .map(|t| SearchTokenData {
            id: t.chip_id().into(),
            facet: t.facet_kind().into(),
            label: t.label().into(),
            icon_kind: t.icon_kind().into(),
        })
        .collect()
}

/// Longest suggestion label in the collections row, in characters.
const SUGGESTION_CHARS: usize = 26;

/// Split `label` around the letters typed so far: at the start of a word when there is one.
/// Without a match the whole label comes last.
fn split_at_typed(label: &str, typed: &str) -> (String, String, String) {
    let chars: Vec<char> = label.chars().collect();
    let typed: Vec<char> = typed.trim().chars().collect();
    let same = |a: &char, b: &char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let found = || {
        (0..=chars.len().checked_sub(typed.len())?)
            .filter(|&at| chars[at..].iter().zip(&typed).all(|(a, b)| same(a, b)))
            .min_by_key(|&at| at > 0 && chars[at - 1].is_alphanumeric())
    };
    let at = if typed.is_empty() { None } else { found() };
    let (start, end) = at.map_or((0, 0), |at| (at, at + typed.len()));
    let text = |part: &[char]| part.iter().collect::<String>();
    let after = if chars.len() > SUGGESTION_CHARS && end < SUGGESTION_CHARS {
        text(&chars[end..SUGGESTION_CHARS - 1]) + "…"
    } else {
        text(&chars[end..])
    };
    (text(&chars[..start]), text(&chars[start..end]), after)
}

/// Build Slint suggestion rows for `typed`. `icon` has the icon of an app by its name.
pub fn build_search_suggestion_rows(
    suggestions: &[SearchSuggestion],
    typed: &str,
    mut icon: impl FnMut(&str) -> Option<slint::Image>,
) -> Vec<SearchSuggestionData> {
    suggestions
        .iter()
        .map(|s| {
            let (before, hit, after) = split_at_typed(&s.label, typed);
            let image = (s.icon_kind == "app").then(|| icon(&s.label)).flatten();
            // Only what continues the text as it stands in the field.
            let ending = if before.is_empty() && !hit.is_empty() && typed.trim() == typed {
                s.label.chars().skip(hit.chars().count()).collect()
            } else {
                String::new()
            };
            SearchSuggestionData {
            id: s.action_id().into(),
            label: s.label.clone().into(),
            category_label: s.category_label.into(),
            icon_kind: s.icon_kind.into(),
            count: s.count.min(i32::MAX as usize) as i32,
            before: before.into(),
            typed: hit.into(),
            after: after.into(),
            ending: ending.into(),
            has_icon: image.is_some(),
            icon: image.unwrap_or_default(),
            }
        })
        .collect()
}

/// Display order of type filter pills (matches the desktop Library filter strip).
pub const TYPE_FILTER_ORDER: [TypeFilter; 7] = [
    TypeFilter::Text,
    TypeFilter::Code,
    TypeFilter::Link,
    TypeFilter::Image,
    TypeFilter::Video,
    TypeFilter::File,
    TypeFilter::Color,
];

/// Build the type filter pill models for the types present in the current tab.
pub fn build_filter_chips(
    present: &[TypeFilter],
    active: Option<TypeFilter>,
) -> Vec<FilterChipData> {
    TYPE_FILTER_ORDER
        .into_iter()
        .filter(|tf| present.contains(tf))
        .map(|tf| FilterChipData {
            id: tf.as_str().into(),
            label: tf.label().into(),
            active: active == Some(tf),
        })
        .collect()
}

/// Computes the half-open slice range `[start, end)` to materialize for horizontal virtualization.
///
/// Always includes a 2-card overscan buffer on each side so rapid scrolling never flashes blanks,
/// while keeping the materialized Slint model tiny (typically <= 14 items even for 500+ items).
pub fn virtualized_window(
    total: usize,
    first_visible: usize,
    visible_count: usize,
) -> (usize, usize) {
    if total == 0 {
        return (0, 0);
    }
    let overscan = 2;
    let clamped_first = first_visible.min(total.saturating_sub(1));
    let start = clamped_first.saturating_sub(overscan);
    let count = visible_count.max(1);
    let end = (clamped_first + count + overscan).min(total);
    (start, end)
}

/// Resolve a category's optional `#RRGGBB` colour into Slint pill fill, hover fill, label
/// colour, and count colour for the dark shelf palette.
pub fn category_pill_colors(hex: Option<&str>) -> (bool, Color, Color, Color, Color) {
    category_pill_colors_for_theme(hex, false)
}

/// Resolve a category's optional `#RRGGBB` colour into Slint pill fill, hover fill, label
/// colour, and count colour, adapting dark muted presets (including Grain's slate) to soft
/// high-contrast tints in light mode so they never collide with the dark active-tab pill.
pub fn category_pill_colors_for_theme(
    hex: Option<&str>,
    is_light: bool,
) -> (bool, Color, Color, Color, Color) {
    let Some(rgba) = hex.and_then(parse_hex_rgba) else {
        let zero = Color::from_argb_u8(0, 0, 0, 0);
        return (false, zero, zero, zero, zero);
    };
    let (r, g, b, _) = rgba;
    if is_light {
        let canonical = format!("#{r:02X}{g:02X}{b:02X}");
        let light_preset: Option<((u8, u8, u8), (u8, u8, u8), (u8, u8, u8), (u8, u8, u8))> =
            match canonical.as_str() {
                // Grain default slate (#24323C -> exact Figma Soft Glass light #D7DFE9)
                "#24323C" => Some(((0xD7, 0xDF, 0xE9), (0xC9, 0xD4, 0xE2), (0x1B, 0x27, 0x36), (0x42, 0x51, 0x63))),
                // Row 1: Navy, Wine, Pine, Teal, Slate
                "#1A2B45" => Some(((0xC6, 0xD9, 0xEF), (0xB6, 0xCD, 0xE8), (0x14, 0x2D, 0x4F), (0x35, 0x50, 0x73))),
                "#3E1D24" => Some(((0xF2, 0xD8, 0xDE), (0xEB, 0xC8, 0xD0), (0x63, 0x1B, 0x2B), (0x82, 0x3A, 0x4A))),
                "#1B3328" | "#1B3526" | "#16382E" => Some(((0xCF, 0xE0, 0xD6), (0xBF, 0xD5, 0xC8), (0x15, 0x3D, 0x2B), (0x34, 0x5D, 0x4A))),
                "#18353B" | "#163538" | "#143742" => Some(((0xCE, 0xE5, 0xEA), (0xBC, 0xDA, 0xE1), (0x10, 0x43, 0x4C), (0x2E, 0x61, 0x6B))),
                "#262F3D" => Some(((0xD6, 0xDC, 0xE6), (0xC8, 0xD0, 0xDE), (0x1D, 0x26, 0x36), (0x45, 0x50, 0x63))),
                // Row 2: Indigo, Rose, Terracotta, Ochre, Olive
                "#282442" | "#2E2042" | "#2B2346" => Some(((0xE2, 0xDC, 0xF3), (0xD5, 0xCC, 0xEC), (0x34, 0x26, 0x66), (0x54, 0x45, 0x86))),
                "#3D2433" => Some(((0xF0, 0xDC, 0xE7), (0xE8, 0xCC, 0xDC), (0x5C, 0x22, 0x45), (0x7D, 0x41, 0x65))),
                "#40271E" => Some(((0xF2, 0xDF, 0xD6), (0xEA, 0xCF, 0xC3), (0x61, 0x2F, 0x1D), (0x82, 0x4F, 0x3C))),
                "#3A2E1B" | "#3C2A16" | "#3F2D19" => Some(((0xF0, 0xE3, 0xCE), (0xE6, 0xD5, 0xB9), (0x54, 0x3D, 0x16), (0x73, 0x59, 0x2F))),
                "#2B3321" => Some(((0xDF, 0xE6, 0xD3), (0xD1, 0xDC, 0xC1), (0x2F, 0x3F, 0x1D), (0x4F, 0x60, 0x3C))),
                _ => None,
            };
        if let Some((bg, hover, fg, count)) = light_preset {
            return (
                true,
                Color::from_rgb_u8(bg.0, bg.1, bg.2),
                Color::from_rgb_u8(hover.0, hover.1, hover.2),
                Color::from_rgb_u8(fg.0, fg.1, fg.2),
                Color::from_rgb_u8(count.0, count.1, count.2),
            );
        }
        // Arbitrary very dark custom colours synced from another device: softly tint so they
        // remain distinct from the solid #18181C active tab pill in light mode.
        let luma = relative_luminance_rgb(r, g, b);
        if luma < 0.055 {
            let tint = |c: u8, t: f32| -> u8 {
                (c as f32 + (255.0 - c as f32) * t).round().clamp(0.0, 255.0) as u8
            };
            let bg = Color::from_rgb_u8(tint(r, 0.84), tint(g, 0.84), tint(b, 0.84));
            let hover_bg = Color::from_rgb_u8(tint(r, 0.78), tint(g, 0.78), tint(b, 0.78));
            return (
                true,
                bg,
                hover_bg,
                Color::from_rgb_u8(0x14, 0x14, 0x18),
                Color::from_rgb_u8(0x46, 0x46, 0x50),
            );
        }
        // Tonal/saturated or light colours: keep their vivid fill and darken slightly on hover.
        let bg = Color::from_rgb_u8(r, g, b);
        let shade = |c: u8| -> u8 { (c as f32 * 0.88).round().clamp(0.0, 255.0) as u8 };
        let hover_bg = Color::from_rgb_u8(shade(r), shade(g), shade(b));
        let dark_text = use_dark_text_on_color((r, g, b, 255), (242, 242, 246));
        let (fg, count_fg) = if dark_text {
            (
                Color::from_rgb_u8(0x14, 0x14, 0x18),
                Color::from_rgb_u8(0x46, 0x46, 0x50),
            )
        } else {
            (
                Color::from_rgb_u8(0xFF, 0xFF, 0xFF),
                Color::from_argb_u8(0xCC, 0xFF, 0xFF, 0xFF),
            )
        };
        return (true, bg, hover_bg, fg, count_fg);
    }

    // Dark mode: exact Figma Soft Glass collection base colors with harmonized bright frosted ink.
    let canonical = format!("#{r:02X}{g:02X}{b:02X}");
    let dark_preset: Option<((u8, u8, u8), (u8, u8, u8), (u8, u8, u8), (u8, u8, u8))> =
        match canonical.as_str() {
            // Grain default slate (#24323C -> exact Figma Soft Glass dark #242D38)
            "#24323C" => Some(((0x24, 0x2D, 0x38), (0x2E, 0x39, 0x47), (0xD4, 0xDF, 0xEC), (0x95, 0xA3, 0xB4))),
            // Row 1: Navy, Wine, Pine, Teal, Slate
            "#1A2B45" => Some(((0x25, 0x3D, 0x59), (0x2F, 0x4C, 0x6D), (0xCE, 0xE3, 0xFA), (0xA2, 0xBD, 0xDA))),
            "#3E1D24" => Some(((0x3E, 0x20, 0x28), (0x4C, 0x28, 0x32), (0xF0, 0xCF, 0xD8), (0xB8, 0x90, 0x9B))),
            "#1B3328" | "#1B3526" | "#16382E" => Some(((0x1E, 0x35, 0x2B), (0x27, 0x44, 0x37), (0xCE, 0xE8, 0xDC), (0x8C, 0xB1, 0xA0))),
            "#18353B" | "#163538" | "#143742" => Some(((0x1B, 0x37, 0x3E), (0x24, 0x46, 0x4F), (0xC9, 0xEB, 0xF0), (0x8B, 0xB4, 0xBC))),
            "#262F3D" => Some(((0x29, 0x32, 0x41), (0x33, 0x3E, 0x50), (0xD8, 0xE0, 0xEC), (0x9D, 0xA9, 0xBB))),
            // Row 2: Indigo, Rose, Terracotta, Ochre, Olive
            "#282442" | "#2E2042" | "#2B2346" => Some(((0x2C, 0x27, 0x47), (0x38, 0x32, 0x5A), (0xDF, 0xD8, 0xF6), (0xA4, 0x9A, 0xC7))),
            "#3D2433" => Some(((0x41, 0x27, 0x37), (0x50, 0x31, 0x44), (0xF2, 0xD4, 0xE5), (0xBE, 0x9B, 0xAF))),
            "#40271E" => Some(((0x44, 0x2A, 0x21), (0x54, 0x35, 0x2A), (0xF4, 0xDA, 0xCE), (0xC0, 0xA0, 0x92))),
            "#3A2E1B" | "#3C2A16" | "#3F2D19" => Some(((0x3D, 0x30, 0x1E), (0x4C, 0x3C, 0x26), (0xF0, 0xE2, 0xCA), (0xB9, 0xA7, 0x8B))),
            "#2B3321" => Some(((0x2E, 0x37, 0x24), (0x3A, 0x45, 0x2E), (0xDC, 0xE7, 0xCC), (0xA4, 0xB3, 0x92))),
            _ => None,
        };
    if let Some((bg, hover, fg, count)) = dark_preset {
        return (
            true,
            Color::from_rgb_u8(bg.0, bg.1, bg.2),
            Color::from_rgb_u8(hover.0, hover.1, hover.2),
            Color::from_rgb_u8(fg.0, fg.1, fg.2),
            Color::from_rgb_u8(count.0, count.1, count.2),
        );
    }

    let bg = Color::from_rgb_u8(r, g, b);
    // Lift RGB gently toward white on hover so tonal fills give crisp visual feedback.
    let lift = |c: u8| -> u8 {
        let v = c as f32 + (255.0 - c as f32) * 0.14;
        v.round().clamp(0.0, 255.0) as u8
    };
    let hover_bg = Color::from_rgb_u8(lift(r), lift(g), lift(b));
    let dark_text = use_dark_text_on_color((r, g, b, 255), (0, 0, 0));
    let (fg, count_fg) = if dark_text {
        (
            Color::from_argb_u8(0xEB, 0x00, 0x00, 0x00),
            Color::from_argb_u8(0x8C, 0x00, 0x00, 0x00),
        )
    } else {
        // Subtle hue-tinted frosted silver matching Figma's collection labels.
        let tint_ink = |c: u8, base: f32, mix: f32| -> u8 {
            (base * (1.0 - mix) + (c as f32).max(90.0) * mix)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        (
            Color::from_rgb_u8(tint_ink(r, 206.0, 0.22), tint_ink(g, 212.0, 0.22), tint_ink(b, 220.0, 0.22)),
            Color::from_rgb_u8(tint_ink(r, 134.0, 0.22), tint_ink(g, 142.0, 0.22), tint_ink(b, 152.0, 0.22)),
        )
    };
    (true, bg, hover_bg, fg, count_fg)
}

fn relative_luminance_rgb(r: u8, g: u8, b: u8) -> f32 {
    let lin = |c: u8| -> f32 {
        let s = c as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// Convert a static colour-preset slice into Slint [`CategoryColorSwatch`] entries.
pub fn build_color_swatches(presets: &[CategoryColorPreset]) -> Vec<CategoryColorSwatch> {
    presets
        .iter()
        .map(|p| {
            let (r, g, b, _) = parse_hex_rgba(p.hex).unwrap_or((31, 31, 31, 255));
            CategoryColorSwatch {
                hex: p.hex.into(),
                color: Color::from_rgb_u8(r, g, b),
                name: p.name.into(),
            }
        })
        .collect()
}

/// The two 6-hue swatch rows for the category right-click menu (muted row, then tonal row).
pub fn category_swatch_rows() -> (Vec<CategoryColorSwatch>, Vec<CategoryColorSwatch>) {
    (
        build_color_swatches(&CATEGORY_COLORS_MUTED),
        build_color_swatches(&CATEGORY_COLORS_TONAL),
    )
}

/// Built-in Grain collection default colour (outside the 12-swatch 6×2 palette).
pub const GRAIN_DEFAULT_COLOR_HEX: &str = "#24323C";

/// Resolve a category's stored `#RRGGBB` colour into display metadata for the pill menu's
/// compact "Colour" row: swatch colour + human name, or `"None"` when unset.
///
/// Recognizes all 12 built-in 6×2 presets plus Grain's built-in default slate (`#24323C` → `"Slate"`).
/// Any other valid `#RRGGBB` (e.g. synced from another client) displays its swatch and uppercase hex.
pub fn category_color_swatch_info(hex: &str) -> CategoryColorSwatch {
    let trimmed = hex.trim();
    if trimmed.is_empty() {
        return CategoryColorSwatch {
            hex: SharedString::default(),
            color: Color::from_argb_u8(0, 0, 0, 0),
            name: "None".into(),
        };
    }
    let Some((r, g, b, _)) = parse_hex_rgba(trimmed) else {
        return CategoryColorSwatch {
            hex: SharedString::default(),
            color: Color::from_argb_u8(0, 0, 0, 0),
            name: "None".into(),
        };
    };
    let canonical = format!("#{r:02X}{g:02X}{b:02X}");
    let color = Color::from_rgb_u8(r, g, b);
    let name = CATEGORY_COLORS_MUTED
        .iter()
        .chain(CATEGORY_COLORS_TONAL.iter())
        .find(|p| p.hex.eq_ignore_ascii_case(&canonical))
        .map(|p| p.name.to_owned())
        .or_else(|| canonical.eq_ignore_ascii_case(GRAIN_DEFAULT_COLOR_HEX).then(|| "Slate".to_owned()))
        .unwrap_or_else(|| canonical.clone());
    CategoryColorSwatch {
        hex: canonical.into(),
        color,
        name: name.into(),
    }
}

/// Build the tab chips list (`All` [internally History] + user categories; Favorites, the
/// type-filter toggle, and Quick Send are dedicated leading chips in the Slint header).
pub fn build_tab_chips(
    counts: &Counts,
    categories: &[Category],
    active: &ActiveTab,
    is_private: impl Fn(&CategoryId) -> bool,
) -> Vec<TabChipData> {
    build_tab_chips_for_theme(counts, categories, active, is_private, |_| false, false)
}

/// Build the tab chips list with theme-aware pill colouring (`is_light = true` adapts dark
/// muted presets and Grain's slate into high-contrast pastel tints).
pub fn build_tab_chips_for_theme(
    counts: &Counts,
    categories: &[Category],
    active: &ActiveTab,
    is_private: impl Fn(&CategoryId) -> bool,
    cloud_off: impl Fn(&CategoryId) -> bool,
    is_light: bool,
) -> Vec<TabChipData> {
    let mut chips = Vec::with_capacity(1 + categories.len());
    let (_, zero, _, _, _) = category_pill_colors_for_theme(None, is_light);
    chips.push(TabChipData {
        id: "history".into(),
        label: "All".into(),
        count: counts.clipboard.min(i32::MAX as u32) as i32,
        active: *active == ActiveTab::History,
        lock: 0,
        is_category: false,
        private_cat: is_private(&CategoryId("all".into())),
        cloud_off: cloud_off(&CategoryId("all".into())),
        has_color: false,
        color_hex: SharedString::default(),
        pill_bg: zero,
        pill_hover_bg: zero,
        pill_fg: zero,
        pill_count_fg: zero,
    });
    for cat in categories {
        let is_active = matches!(active, ActiveTab::Category(cid) if cid == cat.id.as_str());
        let (has_color, pill_bg, pill_hover_bg, pill_fg, pill_count_fg) =
            category_pill_colors_for_theme(cat.color.as_deref(), is_light);
        chips.push(TabChipData {
            id: cat.id.as_str().into(),
            label: cat.name.as_str().into(),
            count: counts.category(&cat.id).min(i32::MAX as u32) as i32,
            active: is_active,
            lock: 0,
            is_category: true,
            private_cat: is_private(&cat.id),
            cloud_off: cloud_off(&cat.id),
            has_color,
            color_hex: cat.color.as_deref().unwrap_or("").into(),
            pill_bg,
            pill_hover_bg,
            pill_fg,
            pill_count_fg,
        });
    }
    chips
}

/// Build the category options used by both the Move-to-category popup and Drag-mode drop slots.
pub fn build_category_options(counts: &Counts, categories: &[Category]) -> Vec<CategoryOption> {
    categories
        .iter()
        .map(|cat| CategoryOption {
            id: cat.id.as_str().into(),
            name: cat.name.as_str().into(),
            count: counts.category(&cat.id).min(i32::MAX as u32) as i32,
            checked: false,
        })
        .collect()
}

/// Build device chips for the Quick Send drop box and select a reachable or queueable target.
pub fn build_device_chips(
    devices: &[Device],
    selected_id: Option<&DeviceId>,
) -> (Vec<DeviceChipData>, Option<DeviceId>, String) {
    let resolved_selected = selected_id
        .filter(|id| devices.iter().any(|d| &d.id == *id && d.can_send()))
        .cloned()
        .or_else(|| devices.iter().find(|d| d.online).map(|d| d.id.clone()))
        .or_else(|| devices.iter().find(|d| d.can_send()).map(|d| d.id.clone()));

    let mut selected_alias = String::new();
    let chips = devices
        .iter()
        .map(|d| {
            let is_selected = resolved_selected.as_ref() == Some(&d.id);
            if is_selected {
                selected_alias = d.alias.clone();
            }
            DeviceChipData {
                id: d.id.0.as_str().into(),
                alias: d.alias.as_str().into(),
                device_type: match d.device_type {
                    DeviceType::Mobile => "mobile",
                    DeviceType::Desktop => "desktop",
                }
                .into(),
                online: d.online,
                sendable: d.can_send(),
                selected: is_selected,
            }
        })
        .collect();

    (chips, resolved_selected, selected_alias)
}

/// The devices Quick Send opens into: `devices` in their order, and "All devices" last when several
/// can take a send. `states` holds how a drop on all of them is going.
pub fn build_send_targets(devices: &[Device], capacity: usize) -> Vec<SendTargetData> {
    let extra = |id: &str, name: String, kind: &str| SendTargetData {
        id: tab_drop::send_target(id).into(),
        name: name.into(),
        kind: kind.into(),
        note: "".into(),
        sendable: true,
    };
    let all = devices.iter().filter(|device| device.can_send()).count() > 1;
    let fits = devices.len() + usize::from(all) <= capacity;
    let shown = if fits {
        devices.len()
    } else {
        // "More" and "All devices" take a place each.
        capacity.saturating_sub(2).max(1)
    };
    let mut targets: Vec<SendTargetData> = devices
        .iter()
        .take(shown)
        .map(|device| SendTargetData {
            id: tab_drop::send_target(&device.id.0).into(),
            name: device.alias.as_str().into(),
            kind: match device.device_type {
                DeviceType::Mobile => "mobile",
                DeviceType::Desktop => "desktop",
            }
            .into(),
            note: if device.online {
                ""
            } else if device.can_send() {
                "Sends later"
            } else {
                "Offline"
            }
            .into(),
            sendable: device.can_send(),
        })
        .collect();
    if all && !fits {
        let rest = devices.len() - shown;
        targets.push(extra(tab_drop::SEND_TO_MORE, format!("{rest} more"), "more"));
    }
    if all && (fits || capacity > 2) {
        targets.push(extra(tab_drop::SEND_TO_ALL, "All devices".into(), "all"));
    }
    targets
}

/// Longest device name shown in a send status before it is cut with `…` (Slint elides further
/// to the real pixel width).
const SEND_ALIAS_MAX_CHARS: usize = 28;
/// Longest error reason kept for the status line; the unabridged text stays in `full-text`.
const SEND_REASON_MAX_CHARS: usize = 140;

/// How long a successful (or cancelled) send stays visible before the shelf returns to its
/// normal state on its own.
pub const SEND_SUCCESS_LINGER: std::time::Duration = std::time::Duration::from_millis(1600);

/// What the UI does with a send status in a given state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendStatusLifetime {
    /// Still working or waiting for the phone: keep showing progress.
    InProgress,
    /// Finished without needing attention: show briefly, then clear automatically.
    AutoClear,
    /// Finished with an error: stays until dismissed or replaced by the next send.
    Sticky,
}

pub fn send_status_lifetime(state: &SendState) -> SendStatusLifetime {
    match state {
        SendState::Done | SendState::Cancelled => SendStatusLifetime::AutoClear,
        SendState::Expired | SendState::Failed(_) => SendStatusLifetime::Sticky,
        SendState::Queued | SendState::Sending => {
            SendStatusLifetime::InProgress
        }
    }
}

/// `"<prefix> <alias>"`, or `bare` when there is no device name.
fn with_alias(prefix: &str, alias: &str, bare: &str) -> String {
    if alias.is_empty() {
        bare.to_owned()
    } else {
        format!("{prefix} {alias}")
    }
}

/// One- or two-word state for the square Quick Send box.
fn send_verb(state: &SendState) -> &'static str {
    match state {
        SendState::Queued => "Queued",
        SendState::Sending => "Dropping…",
        SendState::Done => "Sent",
        SendState::Cancelled => "Cancelled",
        SendState::Expired | SendState::Failed(_) => "Couldn't send",
    }
}

/// Convert a [`SendProgress`] snapshot into a compact Slint [`SendStatusData`]: a one-line
/// headline ("Dropping to Pixel 8…", "Sent to Pixel 8", "Couldn't send to Pixel 8"), a short
/// reason for errors, and the unabridged text for the tooltip. What was sent is never listed.
pub fn build_send_status(target_alias: &str, progress: &SendProgress) -> SendStatusData {
    let full_alias = target_alias.split_whitespace().collect::<Vec<_>>().join(" ");
    let alias = elide_one_line(&full_alias, SEND_ALIAS_MAX_CHARS);
    let headline = |prefix: &str, a: &str, bare: &str| with_alias(prefix, a, bare);
    let (state_label, reason, is_error, is_done) = match &progress.state {
        SendState::Queued => (
            headline("Waiting for", &alias, "Waiting") + "…",
            "",
            false,
            false,
        ),
        SendState::Sending => (
            headline("Dropping to", &alias, "Dropping") + "…",
            "",
            false,
            false,
        ),
        SendState::Done => (headline("Sent to", &alias, "Sent"), "", false, true),
        SendState::Cancelled => ("Send cancelled".to_owned(), "", false, false),
        SendState::Expired => (
            headline("Couldn't send to", &alias, "Couldn't send"),
            "The transfer expired",
            true,
            false,
        ),
        SendState::Failed(err) => (
            headline("Couldn't send to", &alias, "Couldn't send"),
            err.as_str(),
            true,
            false,
        ),
    };
    let reason = reason.trim();
    let full_text = if is_error {
        let head = with_alias("Couldn't send to", &full_alias, "Couldn't send");
        if reason.is_empty() {
            head
        } else {
            format!("{head}. {reason}")
        }
    } else {
        state_label.clone()
    };

    // Only active transfers carry a progress fraction; queued/waiting (and terminal non-success)
    // states stay at 0.0 so the ring shows no filled progress arc until bytes actually move.
    let shown_progress = match &progress.state {
        SendState::Sending => {
            if progress.bytes_total == 0 {
                0.0
            } else {
                progress.fraction()
            }
        }
        SendState::Done => 1.0,
        SendState::Queued | SendState::Cancelled | SendState::Expired | SendState::Failed(_) => 0.0,
    };

    SendStatusData {
        active: true,
        state_label: state_label.into(),
        verb: send_verb(&progress.state).into(),
        target_alias: alias.into(),
        progress: shown_progress,
        detail: elide_one_line(reason, SEND_REASON_MAX_CHARS).into(),
        full_text: full_text.into(),
        is_error,
        is_done,
        finished: progress.state.is_finished(),
        queued: progress.state == SendState::Queued,
        can_retry: false,
    }
}

pub fn empty_send_status() -> SendStatusData {
    SendStatusData {
        active: false,
        state_label: SharedString::default(),
        verb: SharedString::default(),
        target_alias: SharedString::default(),
        progress: 0.0,
        detail: SharedString::default(),
        full_text: SharedString::default(),
        is_error: false,
        is_done: false,
        finished: false,
        queued: false,
        can_retry: false,
    }
}

/// Tailored empty-state title and subtitle for the current tab, active filters, or search query.
pub fn empty_state_copy_with_tokens(
    active: &ActiveTab,
    type_filter: Option<TypeFilter>,
    tokens: &[SearchToken],
    search_query: &str,
    categories: &[Category],
) -> (String, String) {
    let q = search_query.trim();
    if !tokens.is_empty() {
        let labels: Vec<String> = tokens.iter().map(SearchToken::label).collect();
        let summary = labels.join(" · ");
        if !q.is_empty() {
            return (
                format!("No matches for \"{q}\""),
                format!("Active filters: {summary}. Press Esc or remove a chip to broaden results."),
            );
        }
        return (
            format!("No clips matching {summary}"),
            "Remove a filter chip or press Esc to show everything in this tab.".to_owned(),
        );
    }
    empty_state_copy(active, type_filter, search_query, categories)
}

/// Tailored empty-state title and subtitle for the current tab, active type filter, or search query.
pub fn empty_state_copy(
    active: &ActiveTab,
    type_filter: Option<TypeFilter>,
    search_query: &str,
    categories: &[Category],
) -> (String, String) {
    let q = search_query.trim();
    if !q.is_empty() {
        if let Some(tf) = type_filter {
            return (
                format!("No {} matching \"{q}\"", tf.label().to_ascii_lowercase()),
                "Clear the search or choose another type.".to_owned(),
            );
        }
        return (
            format!("No matches for \"{q}\""),
            "Search looks at names, links, text and the app it came from.".to_owned(),
        );
    }
    if let Some(tf) = type_filter {
        return (
            format!("No {} items", tf.label().to_ascii_lowercase()),
            "Choose another type, or press Esc to see everything.".to_owned(),
        );
    }
    match active {
        ActiveTab::Favorites => (
            "No favorites yet".to_owned(),
            "Star a card to keep it here. Starred cards are never removed.".to_owned(),
        ),
        ActiveTab::QuickSend => (
            "No Quick Send items".to_owned(),
            "What your devices send you arrives here. Save what you want to keep.".to_owned(),
        ),
        ActiveTab::History => (
            "No items yet".to_owned(),
            "Copy something and it shows up here.".to_owned(),
        ),
        ActiveTab::Category(cid) => {
            let name = categories
                .iter()
                .find(|c| c.id.as_str() == cid)
                .map(|c| c.name.as_str())
                .unwrap_or("this collection");
            (
                format!("No items in {name}"),
                "Drag cards or files here. They stay until you delete them."
                    .to_owned(),
            )
        }
    }
}

/// Convert a single [`Item`] into a Slint [`CardData`].
pub fn item_to_card_data(
    item: &Item,
    model_index: usize,
    now: u64,
    selected: bool,
    focused: bool,
    card_bg_rgb: (u8, u8, u8),
    thumbs: &mut ThumbnailCache,
) -> CardData {
    item_to_card_data_with_link_previews(
        item,
        model_index,
        now,
        selected,
        focused,
        card_bg_rgb,
        thumbs,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn item_to_card_data_with_link_previews(
    item: &Item,
    model_index: usize,
    now: u64,
    selected: bool,
    focused: bool,
    card_bg_rgb: (u8, u8, u8),
    thumbs: &mut ThumbnailCache,
    link_previews_enabled: bool,
) -> CardData {
    let kind = match item.kind {
        Kind::Image => CardKind::Image,
        Kind::Video => CardKind::Video,
        Kind::File => CardKind::File,
        Kind::Text => CardKind::Text,
        Kind::Link => CardKind::Link,
        Kind::Color => CardKind::Color,
    };

    let mut file_family_id = "";
    let is_svg = is_svg_item(item);
    let is_code = !item.secret_concealed
        && !is_svg
        && item.kind == Kind::Text
        && matches!(&item.payload, Payload::Text(t) if cloudwind_shelf_core::looks_like_code(t));
    let link = item.link_meta.as_ref().filter(|_| kind == CardKind::Link);
    let (thumbnail, svg_dark_canvas) = if kind == CardKind::Link && !link_previews_enabled {
        (None, false)
    } else {
        thumbs.get_or_load_with_canvas(item)
    };
    let has_svg_artwork = is_svg && thumbnail.is_some();
    let link_artwork = match (link, &thumbnail) {
        (Some(meta), Some(_)) if meta.image_kind == LinkImageKind::Preview => LinkArtwork::Preview,
        (Some(meta), Some(_)) if meta.image_kind == LinkImageKind::Favicon => LinkArtwork::Favicon,
        _ => LinkArtwork::Globe,
    };
    let secret_label_str = if item.secret_concealed {
        item.secret_kind.map(|k| k.label()).unwrap_or("Secret")
    } else {
        ""
    };
    let code_lines: ModelRc<CodeLine> = if is_code {
        if let Payload::Text(t) = &item.payload {
            let lines: Vec<CodeLine> = tokenize_code_preview(t, 5)
                .into_iter()
                .map(|runs| {
                    let spans: Vec<CodeSpan> = runs
                        .into_iter()
                        .map(|r| CodeSpan {
                            text: r.text.into(),
                            role: r.role as i32,
                        })
                        .collect();
                    CodeLine {
                        spans: ModelRc::new(VecModel::from(spans)),
                    }
                })
                .collect();
            ModelRc::new(VecModel::from(lines))
        } else {
            ModelRc::default()
        }
    } else {
        ModelRc::default()
    };
    let (title, subtitle, body_text, size_text, file_ext) = if item.secret_concealed {
        (
            secret_label_str.to_owned(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        )
    } else {
        match (&item.kind, &item.payload) {
            (
                Kind::Image,
                Payload::File { name, size, .. } | Payload::PendingFile { name, size, .. },
            ) => {
                let ext = file_extension_badge(name);
                let ext = if ext == "FILE" {
                    "IMAGE".to_owned()
                } else {
                    ext
                };
                (
                    name.clone(),
                    String::new(),
                    String::new(),
                    format_size(*size),
                    ext,
                )
            }
            (
                Kind::Video,
                Payload::File { name, size, .. } | Payload::PendingFile { name, size, .. },
            ) => {
                let ext = file_extension_badge(name);
                let ext = if ext == "FILE" {
                    "VIDEO".to_owned()
                } else {
                    ext
                };
                (
                    name.clone(),
                    String::new(),
                    String::new(),
                    format_size(*size),
                    ext,
                )
            }
            (
                Kind::File,
                Payload::File { name, size, .. } | Payload::PendingFile { name, size, .. },
            ) => {
                let ext = file_extension_badge(name);
                file_family_id = file_family(&ext);
                (
                    name.clone(),
                    String::new(),
                    String::new(),
                    format_size(*size),
                    ext,
                )
            }
            (Kind::Text, Payload::Text(t)) => (
                if is_svg {
                    "SVG graphic".to_owned()
                } else {
                    item_primary_text(item)
                },
                String::new(),
                t.trim().to_owned(),
                String::new(),
                String::new(),
            ),
            (Kind::Link, Payload::Url(url)) => {
                let domain = extract_domain(url);
                let meta_title = link
                    .and_then(|m| m.title.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                // Every link (with or without preview artwork) puts the domain in `title`
                // (meta line directly above the title) and the page title or readable path in
                // `subtitle` (bottom title, replaced by `custom_title` when renamed).
                let page_title = match meta_title {
                    Some(title) => title.to_owned(),
                    None => link_path_display(url),
                };
                (domain, page_title, String::new(), String::new(), String::new())
            }
            (Kind::Color, Payload::Hex(hex)) => {
                let rgb = parse_hex_rgba(hex).map(rgb_label).unwrap_or_default();
                (
                    hex.clone(),
                    rgb,
                    String::new(),
                    String::new(),
                    String::new(),
                )
            }
            _ => (
                item_primary_text(item),
                String::new(),
                item_primary_text(item),
                String::new(),
                String::new(),
            ),
        }
    };

    let (swatch_color, swatch_dark_text) = match &item.payload {
        Payload::Hex(hex) => {
            let rgba = parse_hex_rgba(hex).unwrap_or((0, 128, 255, 255));
            let dark_text = use_dark_text_on_card(rgba, card_bg_rgb);
            (
                Color::from_argb_u8(rgba.3, rgba.0, rgba.1, rgba.2),
                dark_text,
            )
        }
        _ => (Color::from_argb_u8(0, 0, 0, 0), false),
    };

    let (source_name, source_monogram, (sr, sg, sb)) = source_badge_info(&item.origin);
    let source_glyph_id = source_glyph(&item.origin);
    let source_icon = item
        .origin
        .app
        .as_ref()
        .filter(|_| source_glyph_id.is_empty())
        .and_then(|a| a.icon_png.as_ref())
        .and_then(|bytes| thumbs.get_or_decode_icon(bytes));
    let has_source_icon = source_icon.is_some();

    let ttl_remaining = item
        .effective_expires_at()
        .filter(|_| item.lane == Lane::QuickSend)
        .map(|at| at.saturating_sub(now));
    let ttl_text = if item.lane == Lane::QuickSend {
        // Compact form for the card footer pill: "expires in 3h" -> "3h left".
        format_ttl_countdown(item, now)
            .map(|t| match t.strip_prefix("expires in ") {
                Some(rest) => format!("{rest} left"),
                None => t,
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    let compact_time = if item.lane == Lane::QuickSend {
        format_compact_ttl(item, now)
            .unwrap_or_else(|| format_compact_time(item.created_at, now))
    } else {
        format_compact_time(item.created_at, now)
    };
    let type_label: String = if item.secret_concealed {
        secret_label_str.to_owned()
    } else if is_svg {
        "SVG".to_owned()
    } else if is_code {
        if let Payload::Text(t) = &item.payload {
            detect_code_language(t).to_owned()
        } else {
            "Code".to_owned()
        }
    } else {
        match kind {
            CardKind::Link => "Link".to_owned(),
            CardKind::Image => "Image".to_owned(),
            CardKind::Video => "Video".to_owned(),
            CardKind::Color => "Color".to_owned(),
            CardKind::File => file_ext.clone(),
            CardKind::Text => {
                if item.has_rich {
                    "Rich text".to_owned()
                } else {
                    "Text".to_owned()
                }
            }
        }
    };

    CardData {
        pending_file: item.payload.is_pending(),
        download_progress: -1.0,
        download_hint: String::new().into(),
        model_index: model_index as i32,
        id: item.id.as_str().into(),
        kind,
        is_quick_send: item.lane == Lane::QuickSend,
        multiple_places: item.is_in_multiple_places(),
        in_all: item.lane == Lane::Clipboard && !item.hidden_from_history,
        in_locked: item.lane == Lane::Locked,
        can_save: false,
        has_library_copy: false,
        save_state: Default::default(),
        show_save_button: false,
        title: title.into(),
        custom_title: item.custom_title.as_deref().unwrap_or("").into(),
        subtitle: subtitle.into(),
        body_text: body_text.into(),
        thumbnail: thumbnail.unwrap_or_default(),
        swatch_color,
        swatch_dark_text,
        file_ext: file_ext.into(),
        file_family: file_family_id.into(),
        link_artwork,
        link_description: link.and_then(|m| m.description.as_deref()).unwrap_or("").into(),
        size_text: size_text.into(),
        relative_time: format_relative_time(item.created_at, now).into(),
        type_label: type_label.into(),
        compact_time: compact_time.into(),
        is_code,
        code_lines,
        is_svg,
        has_svg_artwork,
        svg_dark_canvas,
        ttl_urgent: !ttl_text.is_empty() && ttl_remaining.is_some_and(|rem| rem < 3600),
        ttl_text: ttl_text.into(),
        source_name: source_name.into(),
        source_monogram: source_monogram.into(),
        source_badge_color: Color::from_rgb_u8(sr, sg, sb),
        source_glyph: source_glyph_id.into(),
        has_source_icon,
        source_icon: source_icon.unwrap_or_default(),
        favorite: item.lane != Lane::QuickSend && item.favorite,
        has_rich: item.has_rich && item.kind != Kind::Link,
        has_rich_preview: false,
        rich_lines: ModelRc::default(),
        category_id: item
            .category
            .as_ref()
            .map(|c| c.as_str())
            .unwrap_or("")
            .into(),
        selected,
        focused,
        select_order: 0,
        stack_order: 0,
        secret_concealed: item.secret_concealed,
        protected_file: item.secret_concealed
            && item.secret_kind == Some(cloudwind_shelf_core::SecretKind::ProtectedFile),
        secret_label: secret_label_str.into(),
        secret_unlocked: false,
        secret_countdown: Default::default(),
    }
}

/// Tracks keyboard focus separately from Ctrl/Shift selection across the current list.
#[derive(Debug, Default)]
pub struct SelectionState {
    pub selected: HashSet<ItemId>,
    pub anchor_index: Option<usize>,
    pub focused_index: usize,
}

impl SelectionState {
    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor_index = None;
    }

    /// Clamp focus and anchor indices to `total` items (used by the windowed card model).
    pub fn clamp_to_len(&mut self, total: usize) {
        if self.selected.is_empty() {
            self.anchor_index = None;
        }
        if total == 0 {
            self.focused_index = 0;
            self.anchor_index = None;
        } else {
            self.focused_index = self.focused_index.min(total - 1);
            if let Some(a) = self.anchor_index {
                self.anchor_index = Some(a.min(total - 1));
            }
        }
    }

    pub fn click_with_range(
        &mut self,
        total: usize,
        index: usize,
        ctrl: bool,
        shift: bool,
        clicked_id: &ItemId,
        range_ids: impl FnOnce(usize, usize) -> Vec<ItemId>,
    ) {
        if index >= total {
            return;
        }
        if shift {
            let anchor = self.anchor_index.unwrap_or(index).min(total - 1);
            let (lo, hi) = if anchor <= index {
                (anchor, index)
            } else {
                (index, anchor)
            };
            if !ctrl {
                self.selected.clear();
            }
            for id in range_ids(lo, hi) {
                self.selected.insert(id);
            }
            self.anchor_index = Some(anchor);
        } else if ctrl {
            if !self.selected.remove(clicked_id) {
                self.selected.insert(clicked_id.clone());
            }
            self.anchor_index = (!self.selected.is_empty()).then_some(index);
        } else {
            self.select_only(index, clicked_id.clone());
        }
        self.focused_index = index;
    }

    /// A plain click (or arrow-key move): `id` at `index` becomes the whole selection.
    pub fn select_only(&mut self, index: usize, id: ItemId) {
        self.selected.clear();
        self.selected.insert(id);
        self.anchor_index = Some(index);
        self.focused_index = index;
    }

    pub fn move_focus_len(&mut self, total: usize, delta: i32) -> Option<usize> {
        if total == 0 {
            return None;
        }
        let next =
            (self.focused_index as i64 + delta as i64).clamp(0, (total - 1) as i64) as usize;
        self.focused_index = next;
        self.clear();
        Some(next)
    }

    pub fn jump_focus_len(&mut self, total: usize, to_end: bool) -> Option<usize> {
        if total == 0 {
            return None;
        }
        let next = if to_end { total - 1 } else { 0 };
        self.focused_index = next;
        self.clear();
        Some(next)
    }

    /// Prune selections that are no longer in `items` and clamp `focused_index`.
    pub fn sync_with_items(&mut self, items: &[Item]) {
        let valid: HashSet<&ItemId> = items.iter().map(|i| &i.id).collect();
        self.selected.retain(|id| valid.contains(id));
        if self.selected.is_empty() {
            self.anchor_index = None;
        }
        if items.is_empty() {
            self.focused_index = 0;
            self.anchor_index = None;
        } else {
            self.focused_index = self.focused_index.min(items.len() - 1);
            if let Some(a) = self.anchor_index {
                self.anchor_index = Some(a.min(items.len() - 1));
            }
        }
    }

    pub fn click(&mut self, items: &[Item], index: usize, ctrl: bool, shift: bool) {
        let Some(clicked) = items.get(index) else {
            return;
        };
        if shift {
            let anchor = self
                .anchor_index
                .unwrap_or(index)
                .min(items.len() - 1);
            let (lo, hi) = if anchor <= index {
                (anchor, index)
            } else {
                (index, anchor)
            };
            if !ctrl {
                self.selected.clear();
            }
            for item in &items[lo..=hi] {
                self.selected.insert(item.id.clone());
            }
            self.anchor_index = Some(anchor);
        } else if ctrl {
            if !self.selected.remove(&clicked.id) {
                self.selected.insert(clicked.id.clone());
            }
            self.anchor_index = (!self.selected.is_empty()).then_some(index);
        } else {
            self.select_only(index, clicked.id.clone());
        }
        self.focused_index = index;
    }

    pub fn move_focus(&mut self, items: &[Item], delta: i32) -> Option<usize> {
        if items.is_empty() {
            return None;
        }
        let next =
            (self.focused_index as i64 + delta as i64).clamp(0, (items.len() - 1) as i64) as usize;
        self.select_only(next, items[next].id.clone());
        Some(next)
    }

    pub fn jump_focus(&mut self, items: &[Item], to_end: bool) -> Option<usize> {
        if items.is_empty() {
            return None;
        }
        let next = if to_end { items.len() - 1 } else { 0 };
        self.focused_index = next;
        self.clear();
        Some(next)
    }

    /// Two or more cards are selected (Ctrl/Shift+click): copy and drag act on all of them.
    pub fn is_multi(&self) -> bool {
        self.selected.len() > 1
    }

    /// The multi-selection in on-screen order, or `None` for fewer than two selected cards.
    pub fn multi_ids(&self, items: &[Item]) -> Option<Vec<ItemId>> {
        self.is_multi()
            .then(|| self.ordered_selected_ids(items))
            .filter(|ids| ids.len() > 1)
    }

    /// Order badges (1, 2, 3…) for `items[start..end]`, numbered in on-screen order across the
    /// whole list; 0 for unselected cards.
    pub fn select_orders(&self, items: &[Item], start: usize, end: usize) -> Vec<i32> {
        let end = end.min(items.len());
        let start = start.min(end);
        // A single selected card carries no order badge; numbers appear from two upwards.
        if !self.is_multi() {
            return vec![0; end - start];
        }
        let mut order = items[..start]
            .iter()
            .filter(|it| self.selected.contains(&it.id))
            .count() as i32;
        items[start..end]
            .iter()
            .map(|it| {
                if self.selected.contains(&it.id) {
                    order += 1;
                    order
                } else {
                    0
                }
            })
            .collect()
    }

    /// Selected item IDs in list order, falling back to the focused item if none explicitly selected.
    pub fn ordered_selected_ids(&self, items: &[Item]) -> Vec<ItemId> {
        let mut out: Vec<ItemId> = items
            .iter()
            .filter(|i| self.selected.contains(&i.id))
            .map(|i| i.id.clone())
            .collect();
        if out.is_empty() {
            if let Some(focused) = items.get(self.focused_index) {
                out.push(focused.id.clone());
            }
        }
        out
    }
}

#[cfg(test)]
mod link_card_tests {
    use super::*;
    use cloudwind_shelf_core::{LinkMeta, NewItem, Origin};

    #[test]
    fn link_artwork_controls_which_text_lines_are_shown() {
        let dir = tempfile::tempdir().unwrap();
        let image_path = dir.path().join("link.png");
        let file = std::fs::File::create(&image_path).unwrap();
        let mut encoder = png::Encoder::new(file, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[40, 80, 255, 255, 0, 0, 0, 0])
            .unwrap();
        let mut item = Item::from_new(
            ItemId("link".into()),
            NewItem::from_text(Lane::Clipboard, "https://example.org/path", Origin::pc(None), 1),
        );
        let mut thumbs = ThumbnailCache::new();
        let plain = item_to_card_data(&item, 0, 1, false, false, (0, 0, 0), &mut thumbs);
        assert_eq!(plain.link_artwork, LinkArtwork::Globe);
        assert_eq!(plain.title.as_str(), "example.org");
        assert_eq!(plain.subtitle.as_str(), "path");
        assert_eq!(plain.thumbnail.size().width, 0);
        assert!(thumbs.is_empty());

        for (kind, image, artwork, title, subtitle) in [
            (LinkImageKind::Favicon, Some(image_path.clone()), LinkArtwork::Favicon, "example.org", "Page title"),
            (LinkImageKind::Preview, Some(image_path), LinkArtwork::Preview, "example.org", "Page title"),
            (LinkImageKind::Preview, None, LinkArtwork::Globe, "example.org", "Page title"),
            (
                LinkImageKind::Favicon,
                Some(dir.path().join("missing.png")),
                LinkArtwork::Globe,
                "example.org",
                "Page title",
            ),
        ] {
            item.link_meta = Some(LinkMeta {
                title: Some("Page title".into()),
                description: Some("Page summary".into()),
                image,
                image_kind: kind,
                favicon: None,
                fetched_at: 1,
            });
            let card = item_to_card_data(&item, 0, 1, false, false, (0, 0, 0), &mut thumbs);
            assert_eq!(card.link_artwork, artwork);
            assert_eq!(card.link_description.as_str(), "Page summary");
            assert_eq!(card.title.as_str(), title);
            assert_eq!(card.subtitle.as_str(), subtitle);
            if artwork == LinkArtwork::Globe {
                assert_eq!(card.thumbnail.size().width, 0);
            }
            let hidden = item_to_card_data_with_link_previews(
                &item,
                0,
                1,
                false,
                false,
                (0, 0, 0),
                &mut thumbs,
                false,
            );
            assert_eq!(hidden.link_artwork, LinkArtwork::Globe);
            assert_eq!(hidden.link_description.as_str(), "Page summary");
            assert_eq!(hidden.title.as_str(), "example.org");
            assert_eq!(hidden.subtitle.as_str(), "Page title");
            assert_eq!(hidden.thumbnail.size().width, 0);
        }
    }
}

#[cfg(test)]
mod multi_select_tests {
    use super::*;
    use cloudwind_shelf_core::{NewItem, Origin};

    fn items(n: usize) -> Vec<Item> {
        (0..n)
            .map(|i| {
                Item::from_new(
                    ItemId(format!("i{i}")),
                    NewItem::from_text(Lane::Clipboard, format!("t{i}"), Origin::pc(None), 1),
                )
            })
            .collect()
    }

    fn ids(v: &[&str]) -> Vec<ItemId> {
        v.iter().map(|s| ItemId((*s).into())).collect()
    }

    #[test]
    fn order_is_on_screen_order_not_click_order() {
        let items = items(6);
        let mut sel = SelectionState::default();
        sel.click(&items, 4, true, false);
        assert!(!sel.is_multi());
        assert_eq!(sel.multi_ids(&items), None, "one card is a normal pick");
        assert_eq!(sel.select_orders(&items, 0, 6), [0; 6], "no badge for a single card");

        sel.click(&items, 1, true, false);
        sel.click(&items, 3, true, false);
        assert_eq!(sel.multi_ids(&items), Some(ids(&["i1", "i3", "i4"])));
        assert_eq!(sel.select_orders(&items, 0, 6), [0, 1, 0, 2, 3, 0]);
        // Badges keep their numbers in a virtualized slice.
        assert_eq!(sel.select_orders(&items, 3, 5), [2, 3]);
        assert_eq!(sel.select_orders(&items, 5, 9), [0]);

        // Ctrl+click toggles one out; Shift+click adds a range.
        sel.click(&items, 3, true, false);
        assert_eq!(sel.multi_ids(&items), Some(ids(&["i1", "i4"])));
        sel.click(&items, 0, true, false);
        sel.click(&items, 2, false, true);
        assert_eq!(sel.multi_ids(&items), Some(ids(&["i0", "i1", "i2"])));

        // A plain click clears the selection.
        sel.click(&items, 5, false, false);
        assert_eq!(sel.multi_ids(&items), None);
        assert_eq!(sel.select_orders(&items, 0, 6), [0; 6]);
    }
}

#[cfg(test)]
mod send_status_tests {
    use super::*;

    fn progress(state: SendState) -> SendProgress {
        SendProgress {
            state,
            bytes_sent: 1_000,
            bytes_total: 4_000,
            items_done: 1,
            items_total: 3,
        }
    }

    #[test]
    fn success_is_just_sent_to_device_without_listing_items() {
        let s = build_send_status("Pixel 8", &progress(SendState::Done));
        assert_eq!(s.state_label.as_str(), "Sent to Pixel 8");
        assert_eq!(s.verb.as_str(), "Sent");
        assert!(s.is_done && s.finished && !s.is_error);
        assert_eq!(s.detail.as_str(), "", "no item or byte listing");
        let bare = build_send_status("  ", &progress(SendState::Done));
        assert_eq!(bare.state_label.as_str(), "Sent");
    }

    #[test]
    fn queued_send_uses_device_name_never_hardcoded_phone() {
        let q = SendProgress {
            state: SendState::Queued,
            bytes_sent: 0,
            bytes_total: 4_000,
            items_done: 0,
            items_total: 1,
        };
        let pc = build_send_status("Work Laptop", &q);
        assert_eq!(pc.state_label.as_str(), "Waiting for Work Laptop…");
        assert!(!pc.state_label.to_lowercase().contains("phone"));
        assert!(!pc.full_text.to_lowercase().contains("phone"));

        let mobile = build_send_status("Pixel 8", &q);
        assert_eq!(mobile.state_label.as_str(), "Waiting for Pixel 8…");

        let bare = build_send_status("   ", &q);
        assert_eq!(bare.state_label.as_str(), "Waiting…");
    }

    #[test]
    fn in_progress_is_compact() {
        let s = build_send_status("Pixel 8", &progress(SendState::Sending));
        assert_eq!(s.state_label.as_str(), "Dropping to Pixel 8…");
        assert_eq!(s.detail.as_str(), "");
        assert!((s.progress - 0.25).abs() < 1e-6);
    }

    #[test]
    fn waiting_and_non_sending_states_have_zero_progress() {
        // Queued with 0 bytes sent, 0 total bytes, or even partial bytes from an earlier item in
        // a batch must report 0.0 so the ring never draws a misleading progress arc while waiting.
        for p in [
            SendProgress {
                state: SendState::Queued,
                bytes_sent: 0,
                bytes_total: 4_000,
                items_done: 0,
                items_total: 1,
            },
            SendProgress {
                state: SendState::Queued,
                bytes_sent: 0,
                bytes_total: 0,
                items_done: 0,
                items_total: 1,
            },
            SendProgress {
                state: SendState::Queued,
                bytes_sent: 2_000,
                bytes_total: 4_000,
                items_done: 1,
                items_total: 2,
            },
            SendProgress {
                state: SendState::Sending,
                bytes_sent: 0,
                bytes_total: 4_000,
                items_done: 0,
                items_total: 1,
            },
            SendProgress {
                state: SendState::Sending,
                bytes_sent: 0,
                bytes_total: 0,
                items_done: 0,
                items_total: 1,
            },
            progress(SendState::Cancelled),
        ] {
            let s = build_send_status("Pixel 8", &p);
            assert_eq!(s.progress, 0.0, "expected zero progress for {p:?}");
            assert_eq!(s.queued, p.state == SendState::Queued);
        }
    }

    #[test]
    fn long_names_and_errors_are_capped_but_full_text_is_kept() {
        let name = "Living Room Samsung Galaxy S24 Ultra (Work Profile)";
        let sent = build_send_status(name, &progress(SendState::Done));
        assert!(sent.state_label.chars().count() <= "Sent to ".len() + 28);
        assert!(sent.state_label.ends_with('…'));

        let reason = "connection refused\n".repeat(20);
        let failed = build_send_status(name, &progress(SendState::Failed(reason.clone())));
        assert!(failed.is_error && failed.finished);
        assert!(failed.state_label.starts_with("Couldn't send to Living Room"));
        assert!(failed.detail.chars().count() <= 140);
        assert!(!failed.detail.contains('\n'));
        assert!(failed.full_text.contains(name), "tooltip names the device in full");
        assert!(failed.full_text.ends_with(reason.trim()));
    }

    #[test]
    fn lifetimes_auto_clear_success_and_keep_errors() {
        use SendStatusLifetime::*;
        assert_eq!(send_status_lifetime(&SendState::Done), AutoClear);
        assert_eq!(send_status_lifetime(&SendState::Cancelled), AutoClear);
        assert_eq!(send_status_lifetime(&SendState::Failed("x".into())), Sticky);
        assert_eq!(send_status_lifetime(&SendState::Expired), Sticky);
        for s in [SendState::Queued, SendState::Sending] {
            assert_eq!(send_status_lifetime(&s), InProgress);
        }
        assert!(SEND_SUCCESS_LINGER >= std::time::Duration::from_millis(1500));
        assert!(SEND_SUCCESS_LINGER <= std::time::Duration::from_millis(2000));
    }

    #[test]
    fn category_color_swatch_info_maps_presets_grain_slate_custom_and_none() {
        let none = category_color_swatch_info("");
        assert_eq!(none.hex.as_str(), "");
        assert_eq!(none.name.as_str(), "None");

        let invalid = category_color_swatch_info("not-a-color");
        assert_eq!(invalid.hex.as_str(), "");
        assert_eq!(invalid.name.as_str(), "None");

        for preset in CATEGORY_COLORS_MUTED.iter().chain(CATEGORY_COLORS_TONAL.iter()) {
            let info = category_color_swatch_info(preset.hex);
            assert_eq!(info.hex.as_str(), preset.hex);
            assert_eq!(info.name.as_str(), preset.name);
        }

        // Grain's default slate (#24323C) is outside the 12-swatch palette.
        let slate = category_color_swatch_info("#24323c");
        assert_eq!(slate.hex.as_str(), "#24323C");
        assert_eq!(slate.name.as_str(), "Slate");

        let custom = category_color_swatch_info("#4a5568");
        assert_eq!(custom.hex.as_str(), "#4A5568");
        assert_eq!(custom.name.as_str(), "#4A5568");
    }

    fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
        let la = relative_luminance_rgb(a.0, a.1, a.2);
        let lb = relative_luminance_rgb(b.0, b.1, b.2);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn light_theme_category_pills_and_grain_meet_wcag_aa() {
        let presets = CATEGORY_COLORS_MUTED
            .iter()
            .chain(CATEGORY_COLORS_TONAL.iter())
            .map(|p| p.hex)
            .chain(std::iter::once(GRAIN_DEFAULT_COLOR_HEX))
            .chain(std::iter::once("#0F1218"));

        for hex in presets {
            let (has, bg, hover, fg, count_fg) = category_pill_colors_for_theme(Some(hex), true);
            assert!(has);
            let bg_rgb = (bg.red(), bg.green(), bg.blue());
            let hover_rgb = (hover.red(), hover.green(), hover.blue());
            let fg_rgb = (fg.red(), fg.green(), fg.blue());
            let count_rgb = (count_fg.red(), count_fg.green(), count_fg.blue());
            let ratio_fg = contrast_ratio(fg_rgb, bg_rgb);
            let ratio_hover = contrast_ratio(fg_rgb, hover_rgb);
            assert!(
                ratio_fg >= 5.0,
                "light pill {hex} fg contrast {ratio_fg:.2} < 5.0 (fg={fg_rgb:?}, bg={bg_rgb:?})"
            );
            assert!(
                ratio_hover >= 4.5,
                "light pill {hex} hover contrast {ratio_hover:.2} < 4.5"
            );
            // Count colour may have alpha on tonal fills; composite over bg for effective contrast.
            let a = count_fg.alpha() as f32 / 255.0;
            let eff_count = (
                (count_rgb.0 as f32 * a + bg_rgb.0 as f32 * (1.0 - a)).round() as u8,
                (count_rgb.1 as f32 * a + bg_rgb.1 as f32 * (1.0 - a)).round() as u8,
                (count_rgb.2 as f32 * a + bg_rgb.2 as f32 * (1.0 - a)).round() as u8,
            );
            let ratio_count = contrast_ratio(eff_count, bg_rgb);
            assert!(
                ratio_count >= 4.5,
                "light pill {hex} count contrast {ratio_count:.2} < 4.5"
            );
        }
    }

    #[test]
    fn light_theme_core_palette_meets_wcag_aa_and_aaa_targets() {
        let panel = (0xF2, 0xF2, 0xF6);
        let card = (0xFF, 0xFF, 0xFF);
        let tab_bg = (0xE2, 0xE2, 0xE8);
        let active_bg = (0x18, 0x18, 0x1C);

        // AAA primary & secondary text
        assert!(contrast_ratio((0x14, 0x14, 0x18), card) >= 15.0);
        assert!(contrast_ratio((0x14, 0x14, 0x18), panel) >= 15.0);
        assert!(contrast_ratio((0x48, 0x48, 0x52), card) >= 8.5);
        assert!(contrast_ratio((0x48, 0x48, 0x52), panel) >= 7.5);
        // AA+ tertiary & metadata text
        assert!(contrast_ratio((0x63, 0x63, 0x6E), panel) >= 5.0);
        assert!(contrast_ratio((0x5A, 0x5A, 0x66), card) >= 6.5);
        assert!(contrast_ratio((0xA6, 0x4B, 0x00), card) >= 5.0);
        // Pills
        assert!(contrast_ratio((0x1C, 0x1C, 0x22), tab_bg) >= 10.0);
        assert!(contrast_ratio((0x52, 0x52, 0x5E), tab_bg) >= 5.5);
        assert!(contrast_ratio((0xFF, 0xFF, 0xFF), active_bg) >= 15.0);
        // Semantic accents on both panel and white card
        for accent in [
            (0x00, 0x66, 0xDC),
            (0x12, 0x76, 0x36),
            (0xA6, 0x4B, 0x00),
            (0xC8, 0x1E, 0x1E),
        ] {
            assert!(contrast_ratio(accent, panel) >= 4.5, "accent {accent:?} on panel");
            assert!(contrast_ratio(accent, card) >= 5.0, "accent {accent:?} on card");
        }
        // File family accents on white cards
        for fam in [
            (0xC8, 0x28, 0x1C),
            (0x17, 0x58, 0xC4),
            (0x13, 0x74, 0x43),
            (0xB8, 0x4A, 0x06),
            (0x4A, 0x52, 0x60),
            (0x78, 0x33, 0xB8),
            (0xB8, 0x1D, 0x66),
            (0x8C, 0x62, 0x00),
            (0x0C, 0x71, 0x6B),
            (0x44, 0x48, 0xC8),
            (0x3B, 0x59, 0x7D),
            (0x56, 0x56, 0x60),
        ] {
            assert!(contrast_ratio(fam, card) >= 5.0, "file accent {fam:?} on card");
        }
    }
}

#[cfg(test)]
mod suggestion_tests {
    use super::split_at_typed;

    #[test]
    fn typed_letters_are_found_at_the_start_of_a_word_first() {
        let split = |label, typed| {
            let (a, b, c) = split_at_typed(label, typed);
            format!("{a}|{b}|{c}")
        };
        assert_eq!(split("Visual Studio Code", "s"), "Visual |S|tudio Code");
        assert_eq!(split("Slack", "SLA "), "|Sla|ck");
        assert_eq!(split("Obsidian", "sid"), "Ob|sid|ian");
        // A typo or an alias matches nothing in the label.
        assert_eq!(split("Links", "url"), "||Links");
        assert_eq!(split("Links", ""), "||Links");
        assert_eq!(
            split("a-very-long-subdomain.example.com", "a"),
            "|a|-very-long-subdomain.exa…"
        );
        assert_eq!(split("Éditeur", "é"), "|É|diteur");
    }
}
