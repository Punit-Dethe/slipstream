//! What the agent says about an item, in the form the cards and the preview show it.

use slint::{Color, Image, Model, ModelRc, SharedString, VecModel};

use super::{
    Overview,
    backend::{CategoryDto, Detail, Summary},
    code_card,
    file_family::file_family,
    format, now_secs,
};
use crate::{LibCard, LibLine, LibPreview, LibSpan, LibSyncRow, LibTab, LibTag};

const CARD_TEXT_CHARS: usize = 420;
/// The preview shows at most this much text (copy still gets everything).
const PREVIEW_TEXT_CHARS: usize = 100_000;

pub(super) fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::from_rgb_u8(r, g, b)
}

fn export_state(exported: bool) -> &'static str {
    if exported { "saved" } else { "" }
}

/// Short text is set larger: 2 for a few words, 1 for a line or two.
fn text_size(text: &str) -> i32 {
    let long_word = text.split_whitespace().any(|word| word.chars().count() > 16);
    match (text.lines().count(), text.chars().count()) {
        (0..=1, 0..=44) if !long_word => 2,
        (0..=2, 0..=90) if !long_word => 1,
        _ => 0,
    }
}

fn source_name(s: &Summary) -> String {
    if s.source_device == "pc" {
        s.source_app.clone().unwrap_or_else(|| "Clipboard".into())
    } else if let Some(app) = computer_app(s) {
        format!("{app} · {}", s.source_device)
    } else {
        s.source_device.clone()
    }
}

/// The app an item synced from another computer was copied in (phone items have none).
fn computer_app(s: &Summary) -> Option<&str> {
    s.source_app.as_deref().filter(|app| s.source_device != "pc" && *app != "Clipboard")
}

pub(crate) fn item_card(s: &Summary, now: u64, thumb: Option<Image>) -> LibCard {
    let source = source_name(s);
    let (mono, badge_rgb) = format::badge(&source);
    let mut card = LibCard {
        pending_file: s.pending_file,
        id: s.id.clone().into(),
        kind: if s.secret_concealed {
            "secret".into()
        } else {
            s.kind.clone().into()
        },
        custom_title: s.custom_title.as_deref().unwrap_or("").into(),
        has_thumb: !s.secret_concealed && thumb.is_some(),
        thumb: if s.secret_concealed { Image::default() } else { thumb.unwrap_or_default() },
        time: format::relative_time(s.created_at, now).into(),
        ttl: match (s.secret_concealed, s.lane.as_str(), s.expires_at) {
            (false, "quick_send", Some(at)) => format::ttl_left(at, now).into(),
            _ => SharedString::new(),
        },
        source: source.into(),
        source_mono: mono.into(),
        source_color: rgb(badge_rgb),
        favorite: s.lane != "quick_send" && s.favorite,
        is_quick_send: s.lane == "quick_send",
        save_state: export_state(s.exported).into(),
        can_save: !s.secret_concealed && s.lane == "quick_send" && s.expires_at.is_some() && s.mime.is_some(),
        ..Default::default()
    };
    if s.secret_concealed {
        card.title = s.secret_label.clone().unwrap_or_else(|| "Secret".into()).into();
        return card;
    }
    match s.kind.as_str() {
        "text" | "code" => {
            let text = format::preview(&s.text, CARD_TEXT_CHARS);
            card.text_size = text_size(&text);
            card.title = text.into();
        }
        "link" => {
            let domain = format::domain(&s.text);
            match s.link_title.as_ref().filter(|t| !t.trim().is_empty()) {
                Some(t) => {
                    card.title = t.trim().into();
                    card.subtitle = domain.into();
                }
                None => {
                    card.title = domain.into();
                    card.subtitle = s.text.trim().into();
                }
            }
        }
        "color" => {
            let rgba = format::parse_hex(&s.text).unwrap_or((0, 0, 0, 255));
            card.title = s.text.clone().into();
            card.swatch = Color::from_argb_u8(rgba.3, rgba.0, rgba.1, rgba.2);
            card.swatch_dark_text = format::dark_text_on(rgba);
        }
        _ => {
            // image, video, file
            card.title = s.text.clone().into();
            card.file_family = file_family(&format::extension(&s.text)).into();
            card.size = format::size(s.size).into();
        }
    }
    card
}


/// The first lines of a piece of code, coloured, for a card `columns` letters wide.
pub(super) fn code_lines(text: &str, columns: usize) -> ModelRc<LibLine> {
    const LINES: usize = 9;
    let one_line = text.lines().filter(|line| !line.trim().is_empty()).take(2).count() <= 1;
    let lines = if one_line || code_card::detect_code_language(text) == "Shell" {
        code_card::tokenize_code_wrapped(text, LINES, columns)
    } else {
        code_card::tokenize_code_with_line_cap(text, LINES, columns + 12)
    };
    let lines: Vec<LibLine> = lines
        .into_iter()
        .map(|runs| LibLine {
            spans: ModelRc::new(VecModel::from(
                runs.into_iter()
                    .map(|run| LibSpan { text: run.text.into(), role: run.role as i32 })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect();
    ModelRc::new(VecModel::from(lines))
}

pub(super) fn place(id: &str, label: &str, count: u32, active: &str) -> LibTab {
    LibTab {
        id: id.into(),
        label: label.into(),
        count: count.min(i32::MAX as u32) as i32,
        active: id == active,
        lock: "none".into(),
        ..Default::default()
    }
}

fn mark(category: &CategoryDto) -> Option<Color> {
    category.color.as_deref().and_then(format::collection_mark).map(rgb)
}

pub(super) fn collection(category: &CategoryDto, active: &str) -> LibTab {
    let color = mark(category);
    let letter = category.name.chars().find(|c| c.is_alphanumeric()).unwrap_or('#');
    LibTab {
        letter: letter.to_uppercase().collect::<String>().into(),
        color: color.unwrap_or_default(),
        has_color: color.is_some(),
        lock: if category.locked() { category.lock.as_str() } else { "none" }.into(),
        ..place(&format!("cat:{}", category.id), &category.name, category.count, active)
    }
}

/// What syncs, line by line: All first, then the collections.
pub(super) fn sync_rows(overview: &Overview) -> Vec<LibSyncRow> {
    let all = overview.all.map(|all| LibSyncRow {
        id: "history".into(),
        label: "All".into(),
        shared: all.shared,
        cloud: all.cloud,
        ..Default::default()
    });
    let collections = overview.categories.iter().map(|category| LibSyncRow {
        id: format!("cat:{}", category.id).into(),
        label: category.name.clone().into(),
        color: mark(category).unwrap_or_default(),
        has_color: mark(category).is_some(),
        shared: category.shared,
        cloud: category.cloud,
        locked: category.locked(),
    });
    all.into_iter().chain(collections).collect()
}

/// The same in a few words.
pub(super) fn sync_summary(overview: &Overview) -> String {
    let count = overview.categories.len();
    let synced = overview.categories.iter().filter(|category| category.shared || category.locked()).count();
    match (overview.all.map(|all| all.shared), synced) {
        (Some(true), _) if synced == count => "Everything syncs with your devices".into(),
        (Some(true), 0) => "Only All syncs with your devices".into(),
        (Some(true), _) => format!("All and {synced} of {count} collections sync with your devices"),
        (_, 0) => "Nothing is chosen".into(),
        (Some(false), _) => format!("{synced} of {count} collections sync with your devices, without All"),
        (None, _) => format!("{synced} of {count} collections sync with your devices"),
    }
}

pub(super) fn is_in(item: &Summary, collection: &str) -> bool {
    item.categories.iter().any(|id| id == collection) || item.category.as_deref() == Some(collection)
}

pub(super) fn tags(item: &Summary, categories: &[CategoryDto]) -> ModelRc<LibTag> {
    let tags: Vec<LibTag> = categories
        .iter()
        .filter(|category| is_in(item, &category.id))
        .map(|category| {
            let color = mark(category);
            LibTag {
                id: category.id.clone().into(),
                label: category.name.clone().into(),
                color: color.unwrap_or_default(),
                has_color: color.is_some(),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(tags))
}

/// Everything of the preview but its picture, first from the card alone and then with the `detail`.
pub(super) fn preview(s: &Summary, detail: Option<&Detail>, downloading: bool, icon: Option<Image>) -> LibPreview {
    let concealed = s.secret_concealed;
    let file_like = matches!(s.kind.as_str(), "image" | "video" | "file");
    let full = detail.map_or(s.text.as_str(), |detail| detail.full_text.as_str());
    let missing = !s.pending_file && file_like && detail.is_some_and(|detail| !detail.file_exists);
    let custom = s.custom_title.as_deref().map(str::trim).filter(|title| !title.is_empty());
    let mut out = LibPreview {
        id: s.id.clone().into(),
        kind: if concealed { "secret" } else { s.kind.as_str() }.into(),
        loading: detail.is_none(),
        from: source_name(s).into(),
        has_icon: icon.is_some(),
        icon: icon.unwrap_or_default(),
        added: format::local_datetime(s.created_at).into(),
        expires: match (concealed, s.lane.as_str(), s.expires_at) {
            (false, "quick_send", Some(at)) => format!("in {}", format::ttl_left(at, now_secs()).trim_end_matches(" left")).into(),
            _ => SharedString::new(),
        },
        favorite: s.lane != "quick_send" && s.favorite,
        is_quick_send: s.lane == "quick_send",
        can_open: !concealed && (s.kind == "link" || (file_like && !s.pending_file && !missing)),
        can_save: !concealed && s.lane == "quick_send" && s.expires_at.is_some() && s.mime.is_some(),
        save_state: export_state(s.exported).into(),
        pending_file: s.pending_file,
        downloading,
        here: match (s.pending_file, missing) {
            (true, _) if downloading => "Downloading…",
            (true, _) => "Not yet",
            (_, true) => "The file is gone",
            _ => "Here",
        }
        .into(),
        drive: match detail.and_then(|detail| detail.drive.as_deref()) {
            Some("backed_up") => "Backed up",
            Some("waiting") => "Waiting",
            Some("over_limit") => "Too large for the limit",
            Some("error") => "Could not be saved",
            _ => "",
        }
        .into(),
        secret_concealed: concealed,
        ..Default::default()
    };
    if s.pending_file {
        out.note = if downloading {
            "Downloading from your other devices…"
        } else {
            "This file is on your other devices."
        }
        .into();
    } else if missing {
        out.note = "This file was moved or deleted outside Slipstream.".into();
    }
    if concealed {
        let what = s.secret_label.as_deref().unwrap_or("Secret");
        out.title = custom.unwrap_or(what).into();
        out.about = if custom.is_some() { format!("Protected · {what}").into() } else { "Protected".into() };
        return out;
    }
    let name = match s.kind.as_str() {
        "text" => "Text",
        "code" => code_card::detect_code_language(full),
        "link" => "Link",
        "image" => "Image",
        "video" => "Video",
        "color" => "Color",
        _ => "File",
    };
    match s.kind.as_str() {
        "text" | "code" => {
            let shown = match full.char_indices().nth(PREVIEW_TEXT_CHARS) {
                Some((end, _)) => &full[..end],
                None => full,
            };
            if shown.len() < full.len() || detail.is_some_and(|detail| detail.truncated) {
                out.note = "This is only the beginning. Copy gets the whole text.".into();
            }
            out.body = shown.into();
            let first = full.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
            out.title = custom.map_or_else(|| format::preview(first, 70), str::to_owned).into();
            let count = full.chars().count();
            out.about = if detail.is_some_and(|detail| detail.truncated) {
                format!("{name} · {}", format::size(s.size))
            } else {
                format!("{name} · {count} character{}", if count == 1 { "" } else { "s" })
            }
            .into();
        }
        "link" => {
            let title = s.link_title.as_deref().map(str::trim).filter(|title| !title.is_empty());
            out.url = full.trim().into();
            out.title = custom.or(title).map_or_else(|| format::domain(full), str::to_owned).into();
            out.about = format!("{name} · {}", format::domain(full)).into();
        }
        "color" => {
            let (r, g, b, a) = format::parse_hex(full).unwrap_or((0, 0, 0, 255));
            out.title = custom.unwrap_or(full.trim()).into();
            out.about = if custom.is_some() { format!("{name} · {}", full.trim()) } else { name.to_owned() }.into();
            out.rgb = if a == 255 { format!("{r}, {g}, {b}") } else { format!("{r}, {g}, {b}, {:.2}", f32::from(a) / 255.0) }.into();
            out.swatch = Color::from_argb_u8(a, r, g, b);
        }
        _ => {
            out.title = custom.unwrap_or(&s.text).into();
            out.file_family = file_family(&format::extension(&s.text)).into();
            out.about = match detail.and_then(|detail| detail.pixels) {
                Some((w, h)) => format!("{name} · {} · {w} × {h}", format::size(s.size)),
                None => format!("{name} · {}", format::size(s.size)),
            }
            .into();
        }
    }
    out
}

/// The same card but for its place, so that nothing has to be drawn again.
pub(super) fn set_card(cards: &VecModel<LibCard>, slot: usize, card: LibCard) {
    if cards.row_data(slot).as_ref() != Some(&card) {
        cards.set_row_data(slot, card);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(extra: serde_json::Value) -> Summary {
        let mut item = json!({
            "id": "a", "kind": "text", "lane": "clipboard", "created_at": 1, "expires_at": null, "favorite": false,
            "category": null, "text": "hello", "size": 5, "link_title": null, "link_description": null,
            "link_image_kind": null, "has_thumb": false, "mime": null, "source_app": "Notes", "has_icon": false,
            "source_device": "pc",
        });
        item.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(item).unwrap()
    }

    #[test]
    fn short_text_is_large() {
        assert_eq!(text_size("Make it feel inevitable."), 2);
        assert_eq!(text_size("East entrance, next to the bike racks. Bring the blue bag."), 1);
        assert_eq!(text_size("a\nb\nc"), 0);
        assert_eq!(text_size("averyveryverylongtokenwithoutspaces"), 0);
    }

    #[test]
    fn a_secret_shows_nothing_of_what_is_in_it() {
        let secret = item(json!({ "secret_concealed": true, "secret_label": "API key", "text": "sk-123" }));
        let card = item_card(&secret, 5, None);
        assert_eq!((card.kind.as_str(), card.title.as_str()), ("secret", "API key"));
        let shown = preview(&secret, None, false, None);
        assert_eq!((shown.title.as_str(), shown.body.as_str()), ("API key", ""));
        assert!(!shown.can_open);
    }

    #[test]
    fn a_file_says_where_it_is() {
        let away = item(json!({ "kind": "image", "text": "a.jpg", "pending_file": true, "size": 2048 }));
        assert_eq!(preview(&away, None, false, None).here, "Not yet");
        assert_eq!(preview(&away, None, true, None).here, "Downloading…");
        let detail: Detail = serde_json::from_value({
            let mut detail = json!({
                "full_text": "a.jpg", "truncated": false, "path": null, "file_exists": false,
                "file_provenance": null, "drive": "backed_up", "pixels": [1800, 1042],
            });
            detail.as_object_mut().unwrap().extend(json!({
                "id": "a", "kind": "image", "lane": "clipboard", "created_at": 1, "expires_at": null, "favorite": false,
                "category": null, "text": "a.jpg", "size": 2048, "link_title": null, "link_description": null,
                "link_image_kind": null, "has_thumb": true, "mime": "image/jpeg", "source_app": null, "has_icon": false,
                "source_device": "pc",
            }).as_object().unwrap().clone());
            detail
        })
        .unwrap();
        let gone = preview(&detail.summary, Some(&detail), false, None);
        assert_eq!((gone.here.as_str(), gone.drive.as_str(), gone.can_open), ("The file is gone", "Backed up", false));
        assert_eq!(gone.about, "Image · 2.0 KB · 1800 × 1042");
    }
}
