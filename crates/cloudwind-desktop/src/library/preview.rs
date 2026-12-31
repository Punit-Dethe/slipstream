//! One item, large: its picture or text, where it came from and where it is.

use std::time::Duration;

use serde_json::json;
use slint::{ComponentHandle, Image, Model, SharedString, TimerMode};

use super::{
    backend::{self, error_text, get_json, Detail, Summary},
    cards, pictures, sync_model, with_lib, Library,
};
use crate::{LibPreview, LibraryState};

/// A secret that is shown hides again after this time, as in the Shelf.
const SECRET_TIME: Duration = Duration::from_secs(60);
/// The small picture of a video may be shown this much larger than it is.
const VIDEO_GROWTH: f32 = 2.0;
const PICTURE_RADIUS: f32 = 12.0;

/// What a picture was made for: the item, whether its file is here, and the size.
type PictureKey = (String, bool, (u32, u32));

pub(super) struct Preview {
    pub item: Summary,
    detail: Option<Detail>,
    picture: Option<Image>,
    made_for: Option<PictureKey>,
    /// There is none, or it could not be read.
    no_picture: bool,
    secret: Option<String>,
}

impl Library {
    /// An empty `id`: the chosen card, or closes the preview that is open.
    pub(super) fn open_preview(&self, id: &str) {
        let item = {
            let st = self.st.borrow();
            let id = if id.is_empty() { st.cursor.as_deref().unwrap_or_default() } else { id };
            st.summary(id).cloned()
        };
        let Some(item) = item else { return };
        self.secret_timer.stop();
        let id = item.id.clone();
        self.request_icon(&item);
        {
            let mut st = self.st.borrow_mut();
            st.preview_index = None;
            // Back in the grid, the item that was looked at last is the chosen one.
            if st.selected.len() <= 1 {
                st.selected = [id.clone()].into();
                st.anchor = Some(id.clone());
            }
            st.cursor = Some(id.clone());
            st.preview = Some(Preview {
                item,
                detail: None,
                picture: None,
                made_for: None,
                no_picture: false,
                secret: None,
            });
        }
        self.update_selection();
        self.render();
        self.show_preview();
        self.update_tags();
        self.update_steps();
        if let Some(ui) = self.ui() {
            ui.global::<LibraryState>().set_preview_open(true);
        }
        self.load_detail();
        self.fetch_file(&id);
    }

    pub(super) fn close_preview(&self) {
        let Some(preview) = self.st.borrow_mut().preview.take() else { return };
        self.secret_timer.stop();
        if preview.secret.is_some() {
            self.lock_secret(&preview.item.id);
        }
        self.st.borrow_mut().preview_index = None;
        let index = self.st.borrow().index_of(&preview.item.id);
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            state.set_preview_open(false);
            state.set_preview(LibPreview::default());
        }
        if let Some(index) = index {
            self.scroll_into_view(index);
        }
        self.focus_page();
    }

    pub(super) fn preview_at(&self, index: usize) {
        let id = self.st.borrow().at_index(index).map(|item| item.id.clone());
        match id {
            Some(id) => self.open_preview(&id),
            None => {
                let page = {
                    let mut st = self.st.borrow_mut();
                    st.preview_index = Some(index);
                    super::row_at(&st.gaps(), index) / super::PAGE
                };
                self.request_page(page);
            }
        }
    }

    pub(super) fn step_preview(&self, by: i32) {
        let to = {
            let st = self.st.borrow();
            let Some(at) = st.preview.as_ref().and_then(|preview| st.index_of(&preview.item.id)) else { return };
            let to = at as i64 + i64::from(by);
            if to < 0 || to >= st.shown_total() as i64 {
                return;
            }
            to as usize
        };
        self.preview_at(to);
    }

    pub(super) fn update_steps(&self) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        let at = st.preview.as_ref().and_then(|preview| st.index_of(&preview.item.id));
        let state = ui.global::<LibraryState>();
        state.set_has_previous(at.is_some_and(|at| at > 0));
        state.set_has_next(at.is_some_and(|at| at + 1 < st.shown_total()));
    }

    /// The item that is shown was deleted: the next one takes its place.
    pub(super) fn after_delete(&self, index: Option<usize>) {
        let total = self.st.borrow().shown_total();
        match index {
            Some(index) if total > 0 => self.preview_at(index.min(total - 1)),
            _ => self.close_preview(),
        }
    }

    pub(super) fn load_detail(&self) {
        let Some(id) = self.st.borrow().preview.as_ref().map(|preview| preview.item.id.clone()) else { return };
        let path = format!("/api/shelf/items/{}", backend::encode(&id));
        self.spawn(
            true,
            move |b| get_json::<Detail>(b, &path),
            move |l, res| {
                let mut guard = l.st.borrow_mut();
                let Some(preview) = guard.preview.as_mut().filter(|preview| preview.item.id == id) else { return };
                match res {
                    Ok(detail) => {
                        preview.item = detail.summary.clone();
                        preview.detail = Some(detail);
                        drop(guard);
                        l.load_picture();
                        l.show_preview();
                        l.update_tags();
                    }
                    Err(e) if e.downcast_ref::<backend::ApiError>().is_some_and(|e| e.status == 404) => {
                        drop(guard);
                        l.close_preview();
                    }
                    Err(_) => {}
                }
            },
        );
    }

    pub(super) fn preview_room(&self, w: f32, h: f32) {
        self.st.borrow_mut().room = (w, h);
        self.load_picture();
    }

    /// The picture of the item, at the size of the room there is for it.
    pub(super) fn load_picture(&self) {
        let (key, path, size, grow, radius, link) = {
            let mut guard = self.st.borrow_mut();
            let st = &mut *guard;
            let (room, scale) = (st.room, st.scale);
            let Some(preview) = st.preview.as_mut().filter(|preview| preview.detail.is_some()) else { return };
            let item = &preview.item;
            let source = match item.kind.as_str() {
                _ if item.secret_concealed => None,
                "image" => Some("preview"),
                "video" if item.has_thumb => Some("thumb"),
                "link" if item.has_thumb => Some("preview"),
                _ => None,
            };
            let Some(source) = source else {
                preview.no_picture = true;
                return;
            };
            if room.0 < 1.0 || room.1 < 1.0 {
                return;
            }
            let room = if item.kind == "link" { (room.0.min(520.0), (room.1 - 150.0).clamp(1.0, 320.0)) } else { room };
            let size = ((room.0 * scale) as u32, (room.1 * scale) as u32);
            let key = (item.id.clone(), item.pending_file, size);
            if preview.made_for.as_ref() == Some(&key) {
                return;
            }
            preview.made_for = Some(key.clone());
            let grow = if item.kind == "video" { VIDEO_GROWTH } else { 1.0 };
            let path = format!("/api/shelf/items/{}/{source}", backend::encode(&item.id));
            (key, path, size, grow, PICTURE_RADIUS * scale, item.kind == "link")
        };
        self.spawn(
            true,
            move |b| b.get(&path).and_then(|bytes| pictures::decode_grown(&bytes, size, grow, radius, link)),
            move |l, res| {
                {
                    let mut st = l.st.borrow_mut();
                    // The room may have changed again while this one was made.
                    let Some(preview) = st.preview.as_mut().filter(|p| p.made_for.as_ref() == Some(&key)) else { return };
                    match res {
                        Ok(picture) => preview.picture = Some(Image::from_rgba8(picture)),
                        Err(_) if preview.picture.is_none() => preview.no_picture = true,
                        Err(_) => {}
                    }
                }
                l.show_preview();
            },
        );
    }

    pub(super) fn show_preview(&self) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        let Some(preview) = st.preview.as_ref() else { return };
        let item = &preview.item;
        let mut shown = cards::preview(item, preview.detail.as_ref(), st.downloading.contains(&item.id), st.icon(item));
        shown.loading |= !item.secret_concealed && item.is_file() && item.kind != "file" && !preview.no_picture;
        if let Some(picture) = &preview.picture {
            let size = picture.size();
            shown.loading = false;
            shown.has_picture = true;
            shown.picture_w = (size.width as f32 / st.scale).into();
            shown.picture_h = (size.height as f32 / st.scale).into();
            shown.picture = picture.clone();
        }
        if st.saving.contains(&item.id) {
            shown.save_state = "saving".into();
        }
        if st.backed_up && shown.drive.is_empty() && preview.detail.is_some() && item.lane != "quick_send" {
            shown.drive = "Not backed up".into();
            shown.drive_off = true;
        } else if !st.backed_up {
            shown.drive = SharedString::new();
        }
        if let Some(secret) = preview.secret.as_ref().filter(|_| item.secret_concealed) {
            shown.body = secret.into();
            shown.secret_revealed = true;
        }
        let state = ui.global::<LibraryState>();
        if state.get_preview() != shown {
            state.set_preview(shown);
        }
    }

    pub(super) fn update_tags(&self) {
        let st = self.st.borrow();
        if let Some(preview) = &st.preview {
            let rows = cards::tags(&preview.item, &st.overview.categories);
            sync_model(&self.tags, rows.iter().collect());
        }
    }

    // ---- protected items ----------------------------------------------------------------

    pub(super) fn show_secret(&self, id: &str) {
        let shown = self.st.borrow().preview.as_ref().is_some_and(|preview| preview.item.id == id);
        if !shown {
            self.open_preview(id);
        }
        let id = id.to_owned();
        let path = format!("/api/shelf/items/{}/reveal-secret", backend::encode(&id));
        self.spawn(
            true,
            move |b| {
                #[derive(serde::Deserialize)]
                struct Shown {
                    text: String,
                }
                Ok::<String, anyhow::Error>(serde_json::from_slice::<Shown>(&b.post_export(&path, &json!({}))?)?.text)
            },
            move |l, res| match res {
                Ok(text) => {
                    {
                        let mut st = l.st.borrow_mut();
                        let Some(preview) = st.preview.as_mut().filter(|preview| preview.item.id == id) else { return };
                        preview.secret = Some(text);
                    }
                    l.show_preview();
                    l.secret_timer.start(TimerMode::SingleShot, SECRET_TIME, || with_lib(|l| l.hide_secret()));
                }
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    pub(super) fn hide_secret(&self) {
        self.secret_timer.stop();
        let id = {
            let mut st = self.st.borrow_mut();
            let Some(preview) = st.preview.as_mut().filter(|preview| preview.secret.is_some()) else { return };
            preview.secret = None;
            preview.item.id.clone()
        };
        self.lock_secret(&id);
        self.show_preview();
    }

    fn lock_secret(&self, id: &str) {
        let path = format!("/api/shelf/items/{}/lock", backend::encode(id));
        self.spawn(true, move |b| b.post(&path, &json!({})), |_, _| {});
    }
}
