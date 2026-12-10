//! The fetch pipeline: page (with manual, rule-checked redirects) -> metadata -> preview image.

use std::io::Read;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use url::{Host, Url};

use crate::LinkImageKind;

use super::html::{self, find_ci};
use super::net::{classify_io, is_blocked_host_name, is_public_ip, HttpClient, HttpRequest};
use super::{ImageWriter, LinkError, LinkPreviewConfig};

const ACCEPT_HTML: &str = "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1";
const ACCEPT_IMAGE: &str = "image/avif,image/webp,image/png,image/jpeg,image/gif,image/*;q=0.8";
const MAX_OEMBED_BYTES: usize = 16 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Youtube {
    Video(String),
    Playlist(String),
}

impl Youtube {
    pub(super) fn from_url(url: &Url) -> Option<Self> {
        if url.port().is_some() {
            return None;
        }
        let query = |key| url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
        let path = url.path().trim_end_matches('/');
        let id = match url.host_str()? {
            "youtu.be" => path.strip_prefix('/')?.to_owned(),
            "youtube.com" | "www.youtube.com" | "m.youtube.com" => match path {
                "/playlist" => {
                    let id = query("list")?;
                    return (id.len() <= 128 && valid_youtube_id(&id)).then_some(Self::Playlist(id));
                }
                "/watch" => query("v")?,
                _ => path.strip_prefix("/shorts/").or_else(|| path.strip_prefix("/embed/"))?.to_owned(),
            },
            _ => return None,
        };
        (id.len() == 11 && valid_youtube_id(&id)).then_some(Self::Video(id))
    }

    fn canonical_url(&self) -> Url {
        let (path, key, id) = match self {
            Self::Video(id) => ("watch", "v", id),
            Self::Playlist(id) => ("playlist", "list", id),
        };
        let mut url = Url::parse("https://www.youtube.com/").unwrap();
        url.set_path(path);
        url.query_pairs_mut().append_pair(key, id);
        url
    }

    fn static_thumbnail(&self) -> Option<String> {
        match self {
            Self::Video(id) => Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
            Self::Playlist(_) => None,
        }
    }
}

fn valid_youtube_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Default, serde::Deserialize)]
struct OEmbed {
    title: Option<String>,
    description: Option<String>,
    thumbnail_url: Option<String>,
}

fn youtube_oembed(client: &dyn HttpClient, cfg: &LinkPreviewConfig, page: &Url) -> Option<OEmbed> {
    let mut url = page.join("/oembed").ok()?;
    url.query_pairs_mut().append_pair("url", page.as_str()).append_pair("format", "json");
    let timeout = (cfg.page_timeout / 2).min(Duration::from_secs(2));
    let (_, mut resp) = get_following(client, cfg, url, "application/json", timeout).ok()?;
    let bytes = read_capped(&mut resp.body, MAX_OEMBED_BYTES.min(cfg.max_html_bytes)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// What one fetch produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fetched {
    pub title: Option<String>,
    pub description: Option<String>,
    pub image: Option<PathBuf>,
    pub image_kind: LinkImageKind,
    pub favicon: Option<PathBuf>,
    /// Why the preview image is missing although the page named one (debug logging only).
    pub image_error: Option<LinkError>,
}

/// Parse and validate a link: `http`/`https` only, a host, no embedded credentials, and (when
/// the guard is on) no `localhost`-like name or non-public IP literal.
pub fn check_url(raw: &str, cfg: &LinkPreviewConfig) -> Result<Url, LinkError> {
    let url = Url::parse(raw.trim()).map_err(|_| LinkError::InvalidUrl)?;
    check_parsed(&url, cfg)?;
    Ok(url)
}

fn check_parsed(url: &Url, cfg: &LinkPreviewConfig) -> Result<(), LinkError> {
    match url.scheme() {
        "http" | "https" => {}
        _ => return Err(LinkError::UnsupportedScheme),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(LinkError::InvalidUrl);
    }
    let host = url.host().ok_or(LinkError::InvalidUrl)?;
    if cfg.allow_non_public_targets {
        return Ok(());
    }
    let public = match host {
        Host::Domain(d) => !is_blocked_host_name(d),
        Host::Ipv4(ip) => is_public_ip(IpAddr::V4(ip)),
        Host::Ipv6(ip) => is_public_ip(IpAddr::V6(ip)),
    };
    if public {
        Ok(())
    } else {
        Err(LinkError::BlockedTarget)
    }
}

/// GET `start`, following at most `cfg.max_redirects` redirects. Every hop is re-checked with
/// [`check_parsed`] (the client re-checks resolved addresses), and an `https` -> `http` hop is
/// refused. Returns the final URL and its 2xx response.
fn get_following(
    client: &dyn HttpClient,
    cfg: &LinkPreviewConfig,
    start: Url,
    accept: &'static str,
    budget: Duration,
) -> Result<(Url, super::net::HttpResponse), LinkError> {
    let deadline = Instant::now() + budget;
    let mut url = start;
    let mut hops = 0u32;
    loop {
        check_parsed(&url, cfg)?;
        let timeout = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(LinkError::Timeout)?;
        let resp = client.get(&HttpRequest {
            url: &url,
            accept,
            timeout,
        })?;
        match resp.status {
            200..=299 => return Ok((url, resp)),
            300..=399 => {
                let Some(loc) = resp.location.as_deref() else {
                    return Err(LinkError::HttpStatus(resp.status));
                };
                hops += 1;
                if hops > cfg.max_redirects {
                    return Err(LinkError::TooManyRedirects);
                }
                let next = url.join(loc.trim()).map_err(|_| LinkError::BadRedirect)?;
                if url.scheme() == "https" && next.scheme() != "https" {
                    return Err(LinkError::InsecureRedirect);
                }
                url = next;
            }
            s => return Err(LinkError::HttpStatus(s)),
        }
    }
}

/// Read at most `cap` bytes of HTML, stopping early once `</head` has arrived.
fn read_html(body: &mut dyn Read, cap: usize) -> Result<Vec<u8>, LinkError> {
    let mut buf = Vec::with_capacity(16 * 1024);
    let mut chunk = [0u8; 8 * 1024];
    while buf.len() < cap {
        let want = chunk.len().min(cap - buf.len());
        let n = match body.read(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                // Whatever arrived before a timeout is still useful.
                if buf.is_empty() {
                    return Err(classify_io(&e));
                }
                break;
            }
        };
        let scan_from = buf.len().saturating_sub(6);
        buf.extend_from_slice(&chunk[..n]);
        if find_ci(&buf, scan_from, b"</head").is_some() {
            break;
        }
    }
    Ok(buf)
}

/// Read a whole body, failing with [`LinkError::TooLarge`] past `cap` bytes.
fn read_capped(body: &mut dyn Read, cap: usize) -> Result<Vec<u8>, LinkError> {
    let mut buf = Vec::new();
    body.take(cap as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| classify_io(&e))?;
    if buf.len() > cap {
        return Err(LinkError::TooLarge);
    }
    Ok(buf)
}

fn is_html_type(ct: Option<&str>) -> bool {
    // No Content-Type at all: assume HTML (common on small servers).
    ct.is_none_or(|t| t == "text/html" || t == "application/xhtml+xml")
}

/// File extension for a supported image, sniffed from its first bytes (the Content-Type alone
/// is not trusted). SVG is deliberately unsupported (it can carry scripts and external refs).
pub fn sniff_image_ext(data: &[u8]) -> Option<&'static str> {
    let starts = |p: &[u8]| data.starts_with(p);
    if starts(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if starts(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        Some("gif")
    } else if data.len() >= 12 && starts(b"RIFF") && &data[8..12] == b"WEBP" {
        Some("webp")
    } else if starts(b"BM") && data.len() > 14 {
        Some("bmp")
    } else if starts(&[0, 0, 1, 0]) {
        Some("ico")
    } else if data.len() >= 12
        && &data[4..8] == b"ftyp"
        && matches!(&data[8..12], b"avif" | b"avis")
    {
        Some("avif")
    } else {
        None
    }
}

/// Run the whole pipeline for one link. `cancelled` is polled between steps so a kill switch
/// stops work (and, importantly, the image write) promptly.
pub(crate) fn fetch_link(
    client: &dyn HttpClient,
    cfg: &LinkPreviewConfig,
    writer: &ImageWriter,
    file_stem: &str,
    raw_url: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<Fetched, LinkError> {
    let start = check_url(raw_url, cfg)?;
    if let Some(youtube) = Youtube::from_url(&start) {
        return fetch_youtube(client, cfg, writer, file_stem, youtube, cancelled);
    }
    fetch_page(client, cfg, writer, file_stem, start, cancelled)
}

fn fetch_youtube(
    client: &dyn HttpClient,
    cfg: &LinkPreviewConfig,
    writer: &ImageWriter,
    file_stem: &str,
    youtube: Youtube,
    cancelled: &dyn Fn() -> bool,
) -> Result<Fetched, LinkError> {
    if cancelled() {
        return Err(LinkError::Cancelled);
    }
    let page = youtube.canonical_url();
    let mut remaining = cfg.clone();
    let started = Instant::now();
    let meta = youtube_oembed(client, cfg, &page).unwrap_or_default();
    if cancelled() {
        return Err(LinkError::Cancelled);
    }
    remaining.page_timeout = remaining.page_timeout.saturating_sub(started.elapsed());
    let mut out = Fetched {
        title: meta.title.as_deref().and_then(html::clean_text),
        description: meta.description.as_deref().and_then(html::clean_text),
        image: None,
        image_kind: LinkImageKind::Preview,
        favicon: None,
        image_error: None,
    };
    let static_thumb = youtube.static_thumbnail();
    if cfg.fetch_images {
        let oembed_thumb = meta.thumbnail_url.as_deref().filter(|s| !s.trim().is_empty());
        let static_thumb = static_thumb.as_deref().filter(|s| Some(*s) != oembed_thumb);
        for img_ref in oembed_thumb.into_iter().chain(static_thumb) {
            let started = Instant::now();
            let attempt = LinkPreviewConfig {
                image_timeout: remaining.image_timeout / 2,
                ..remaining.clone()
            };
            match fetch_image(client, &attempt, writer, file_stem, &page, &page, img_ref, cancelled) {
                Ok(image) => {
                    out.image = Some(image);
                    return Ok(out);
                }
                Err(LinkError::Cancelled) => return Err(LinkError::Cancelled),
                Err(e) => out.image_error = Some(e),
            }
            remaining.image_timeout = remaining.image_timeout.saturating_sub(started.elapsed());
        }
    } else if out.title.is_some() {
        return Ok(out);
    }
    match fetch_page(client, &remaining, writer, file_stem, page, cancelled) {
        Ok(mut page) => {
            page.title = out.title.or(page.title);
            page.description = out.description.or(page.description);
            if page.image.is_none() {
                page.image_error = page.image_error.or(out.image_error);
            }
            Ok(page)
        }
        Err(LinkError::Cancelled) => Err(LinkError::Cancelled),
        Err(_) if out.title.is_some() => Ok(out),
        Err(error) => Err(error),
    }
}

fn fetch_page(
    client: &dyn HttpClient,
    cfg: &LinkPreviewConfig,
    writer: &ImageWriter,
    file_stem: &str,
    start: Url,
    cancelled: &dyn Fn() -> bool,
) -> Result<Fetched, LinkError> {
    if cancelled() {
        return Err(LinkError::Cancelled);
    }
    let (page_url, mut resp) = get_following(client, cfg, start, ACCEPT_HTML, cfg.page_timeout)?;
    if !is_html_type(resp.content_type.as_deref()) {
        return Err(LinkError::UnsupportedContentType(
            resp.content_type.clone().unwrap_or_default(),
        ));
    }
    let bytes = read_html(&mut resp.body, cfg.max_html_bytes)?;
    drop(resp);
    if cancelled() {
        return Err(LinkError::Cancelled);
    }
    let meta = html::extract(&bytes);
    drop(bytes);
    let title = meta.best_title().map(str::to_owned);

    let mut out = Fetched {
        title,
        description: meta.best_description().map(str::to_owned),
        image: None,
        image_kind: LinkImageKind::Preview,
        favicon: None,
        image_error: None,
    };
    if !cfg.fetch_images {
        return Ok(out);
    }
    let preview = meta.best_image();
    let icon = meta.icon.as_deref().filter(|icon| Some(*icon) != preview);
    if preview.is_none() && icon.is_none() {
        return Ok(out);
    }
    let base = meta
        .base_href
        .as_deref()
        .and_then(|b| page_url.join(b).ok())
        .filter(|b| matches!(b.scheme(), "http" | "https"))
        .unwrap_or_else(|| page_url.clone());
    let mut remaining = cfg.clone();
    if let Some(preview_ref) = preview {
        let started = Instant::now();
        let attempt = LinkPreviewConfig {
            image_timeout: if icon.is_some() {
                remaining.image_timeout / 2
            } else {
                remaining.image_timeout
            },
            ..remaining.clone()
        };
        match fetch_image(client, &attempt, writer, file_stem, &base, &page_url, preview_ref, cancelled) {
            Ok(image) => {
                out.image = Some(image);
                out.image_kind = LinkImageKind::Preview;
                out.image_error = None;
            }
            Err(LinkError::Cancelled) => return Err(LinkError::Cancelled),
            Err(error) => out.image_error = Some(error),
        }
        remaining.image_timeout = remaining.image_timeout.saturating_sub(started.elapsed());
    }
    if let Some(icon_ref) = icon {
        if out.image.is_some() {
            // Preview succeeded: also fetch the website favicon for the preview card title row.
            if !remaining.image_timeout.is_zero() {
                let fav_stem = format!("{file_stem}-favicon");
                match fetch_image(client, &remaining, writer, &fav_stem, &base, &page_url, icon_ref, cancelled) {
                    Ok(fav) => out.favicon = Some(fav),
                    Err(LinkError::Cancelled) => return Err(LinkError::Cancelled),
                    Err(_) => {}
                }
            }
        } else {
            // No preview image (or preview failed): fall back to using the favicon as the main image.
            match fetch_image(client, &remaining, writer, file_stem, &base, &page_url, icon_ref, cancelled) {
                Ok(image) => {
                    out.image = Some(image);
                    out.image_kind = LinkImageKind::Favicon;
                    out.image_error = None;
                }
                Err(LinkError::Cancelled) => return Err(LinkError::Cancelled),
                Err(error) => out.image_error = Some(error),
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn fetch_image(
    client: &dyn HttpClient,
    cfg: &LinkPreviewConfig,
    writer: &ImageWriter,
    file_stem: &str,
    base: &Url,
    page_url: &Url,
    img_ref: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf, LinkError> {
    if cancelled() {
        return Err(LinkError::Cancelled);
    }
    let img_url = base.join(img_ref).map_err(|_| LinkError::InvalidUrl)?;
    // Same rule as redirects: an https page never leads to a plain-http fetch.
    if page_url.scheme() == "https" && img_url.scheme() == "http" {
        return Err(LinkError::InsecureRedirect);
    }
    let (_, mut resp) = get_following(client, cfg, img_url, ACCEPT_IMAGE, cfg.image_timeout)?;
    let ct = resp.content_type.clone().unwrap_or_default();
    if !ct.starts_with("image/") || ct.starts_with("image/svg") {
        return Err(LinkError::UnsupportedContentType(ct));
    }
    if resp
        .content_length
        .is_some_and(|n| n > cfg.max_image_bytes as u64)
    {
        return Err(LinkError::TooLarge);
    }
    let data = read_capped(&mut resp.body, cfg.max_image_bytes)?;
    drop(resp);
    let ext = sniff_image_ext(&data).ok_or(LinkError::UnsupportedContentType(ct))?;
    if cancelled() {
        return Err(LinkError::Cancelled);
    }
    writer(&format!("{file_stem}.{ext}"), &data).map_err(|e| LinkError::Write(e.to_string()))
}
