//! Tests for link previews. No test touches the public internet: the pipeline runs against a
//! fake [`HttpClient`] or a loopback `tiny_http` server.

use std::collections::HashMap;
use std::io::{self, Cursor};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::fetch::{fetch_link, Youtube};
use super::html::{decode_entities, extract, IconScheme, MAX_TITLE_CHARS};
use super::*;
use crate::LinkImageKind;

#[test]
fn youtube_ids_from_supported_urls() {
    let video = "dQw4w9WgXcQ";
    for url in [
        format!("https://youtube.com/watch?v={video}&list=PLtest&si=tracking"),
        format!("https://youtu.be/{video}?t=23"),
        format!("https://www.youtube.com/shorts/{video}"),
        format!("https://youtube.com/embed/{video}"),
        format!("https://m.youtube.com/watch?v={video}"),
    ] {
        assert_eq!(Youtube::from_url(&url::Url::parse(&url).unwrap()), Some(Youtube::Video(video.into())));
    }
    let classify = |s| Youtube::from_url(&url::Url::parse(s).unwrap());
    assert_eq!(
        classify("https://www.youtube.com/playlist?list=PL_test-123&si=tracking"),
        Some(Youtube::Playlist("PL_test-123".into()))
    );
    assert_eq!(classify("https://youtube.com.example/watch?v=dQw4w9WgXcQ"), None);
    assert_eq!(classify("https://youtube.com/playlist?list=bad%2Fid"), None);
    assert_eq!(classify("https://youtu.be/dQw4w9WgXcQ/extra"), None);
}

#[test]
fn descriptions_prefer_social_meta_and_are_capped() {
    let html = format!(
        "<meta name=description content='Plain'><meta name=twitter:description content='Twitter'>\
         <meta property=og:description content='  First  &amp;  {} '>",
        "é".repeat(350)
    );
    let meta = extract(html.as_bytes());
    let description = meta.best_description().unwrap();
    assert!(description.starts_with("First & é"));
    assert!(description.ends_with('…'));
    assert_eq!(description.chars().count(), MAX_TITLE_CHARS);
    assert_eq!(extract(b"<meta name=description content='Normal   description'>").best_description(),
        Some("Normal description"));
}

// ---------------------------------------------------------------- HTML extractor

#[test]
fn extracts_title_og_title_og_image() {
    let m = extract(
        br#"<!doctype html><html><head>
        <meta charset="utf-8">
        <title> Plain   title </title>
        <meta property="og:title" content="OG title">
        <meta property="og:image" content="/img/a.png">
        </head><body><title>not this</title></body></html>"#,
    );
    assert_eq!(m.title.as_deref(), Some("Plain title"));
    assert_eq!(m.og_title.as_deref(), Some("OG title"));
    assert_eq!(m.best_title(), Some("OG title"));
    assert_eq!(m.best_image(), Some("/img/a.png"));
}

#[test]
fn attribute_order_quotes_and_case() {
    let m = extract(
        b"<HEAD><META CONTENT='https://x.test/i.jpg' PROPERTY='OG:IMAGE'/>\
          <meta content=Unquoted name=og:title>\
          <TiTlE>Mixed</tItLe></HEAD>",
    );
    assert_eq!(m.og_image.as_deref(), Some("https://x.test/i.jpg"));
    assert_eq!(m.og_title.as_deref(), Some("Unquoted"));
    assert_eq!(m.title.as_deref(), Some("Mixed"));
}

#[test]
fn quotes_inside_values_and_gt_in_quoted_value() {
    let m = extract(
        br#"<meta content="He said 'hi' > there" property="og:title"><meta property="og:image" content='a "b".png'>"#,
    );
    assert_eq!(m.og_title.as_deref(), Some("He said 'hi' > there"));
    assert_eq!(m.og_image.as_deref(), Some("a \"b\".png"));
}

#[test]
fn entities_are_decoded() {
    let m = extract(
        b"<title>Tom &amp; Jerry &quot;Q&quot; &#39;s&#x27; &lt;b&gt; &apos;a&apos;&nbsp;z &unknown; &amp</title>\
          <meta property=\"og:image\" content=\"/i.png?a=1&amp;b=2\">",
    );
    assert_eq!(
        m.title.as_deref(),
        Some("Tom & Jerry \"Q\" 's' <b> 'a' z &unknown; &amp")
    );
    assert_eq!(m.og_image.as_deref(), Some("/i.png?a=1&b=2"));
    assert_eq!(
        decode_entities("&#0;&#xD800;&#128512;"),
        "\u{fffd}\u{fffd}😀"
    );
}

#[test]
fn skips_comments_scripts_and_styles() {
    let m = extract(
        br#"<head><!-- <title>commented</title> <meta property="og:image" content="c.png"> -->
        <script>var s = "<title>in script</title>"; if (a<b) {}</script>
        <style>p::before{content:"<title>x</title>"}</style>
        <title>Real</title></head>"#,
    );
    assert_eq!(m.title.as_deref(), Some("Real"));
    assert_eq!(m.og_image, None);
}

#[test]
fn stops_at_head_end_or_body() {
    let m = extract(b"<head></head><meta property=\"og:title\" content=\"late\">");
    assert_eq!(m.og_title, None);
    let m = extract(b"<html><body><meta property=\"og:title\" content=\"late\"><title>t</title>");
    assert_eq!(m.og_title, None);
    assert_eq!(m.title, None);
}

#[test]
fn first_occurrence_wins_and_fallbacks() {
    let m = extract(
        b"<meta property=og:image content=first.png><meta property=og:image content=second.png>\
          <meta name=twitter:title content=TT><meta name=\"twitter:image:src\" content=tw.png>",
    );
    assert_eq!(m.best_image(), Some("first.png"));
    assert_eq!(m.best_title(), Some("TT"));
    let m = extract(b"<meta name=twitter:image content=tw.png><meta property=og:image:secure_url content=s.png>");
    assert_eq!(m.best_image(), Some("s.png"));
    let m = extract(b"<meta name=twitter:image content=tw.png>");
    assert_eq!(m.best_image(), Some("tw.png"));
}

#[test]
fn base_href_and_empty_values() {
    let m = extract(b"<base href=\" https://cdn.test/x/ \"><title>   </title><meta property=og:image content=\"  \">");
    assert_eq!(m.base_href.as_deref(), Some("https://cdn.test/x/"));
    assert_eq!(m.title, None);
    assert_eq!(m.og_image, None);
}

#[test]
fn malformed_and_truncated_input_does_not_panic() {
    for s in [
        &b"<"[..],
        b"<meta",
        b"<meta property=\"og:title\" content=\"unterminated",
        b"<title>never closed",
        b"<!-- never closed",
        b"< title>x</title>",
        b"<meta =x property=og:title content=ok>",
        b"\xff\xfe<title>\xe2\x82</title>",
        b"<title>caf\xc3\xa9 \xe2\x80\x94 ok</title>",
        b"<<<>>></></head",
    ] {
        let _ = extract(s);
    }
    assert_eq!(
        extract(b"<title>never closed").title.as_deref(),
        Some("never closed")
    );
    assert_eq!(
        extract(b"<title>caf\xc3\xa9 \xe2\x80\x94 ok</title>")
            .title
            .as_deref(),
        Some("café — ok")
    );
    assert_eq!(
        extract(b"<title>a\xffb</title>").title.as_deref(),
        Some("a\u{fffd}b")
    );
    assert_eq!(
        extract(b"<meta =x property=og:title content=ok>")
            .og_title
            .as_deref(),
        Some("ok")
    );
}

#[test]
fn long_titles_are_capped() {
    let html = format!("<title>{}</title>", "é".repeat(1000));
    let t = extract(html.as_bytes()).title.unwrap();
    assert_eq!(t.chars().count(), MAX_TITLE_CHARS);
    assert!(t.ends_with('…'));
}

// ---------------------------------------------------------------- SSRF guard

#[test]
fn ipv4_ranges() {
    let blocked = [
        "0.0.0.0",
        "10.1.2.3",
        "127.0.0.1",
        "127.255.0.1",
        "100.64.0.1",
        "100.127.255.255",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "192.0.0.8",
        "192.0.2.1",
        "198.18.0.1",
        "198.51.100.7",
        "203.0.113.9",
        "224.0.0.1",
        "239.1.1.1",
        "240.0.0.1",
        "255.255.255.255",
    ];
    for ip in blocked {
        assert!(!is_public_ip(ip.parse().unwrap()), "{ip} should be blocked");
    }
    for ip in [
        "1.1.1.1",
        "8.8.8.8",
        "100.63.255.255",
        "100.128.0.1",
        "172.15.0.1",
        "172.32.0.1",
        "93.184.215.14",
    ] {
        assert!(is_public_ip(ip.parse().unwrap()), "{ip} should be public");
    }
}

#[test]
fn ipv6_ranges() {
    let blocked = [
        "::",
        "::1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "febf::1",
        "fec0::1",
        "ff02::1",
        "2001:db8::1",
        "2001:0::1",
        "100::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:169.254.169.254",
        "::127.0.0.1",
        "64:ff9b::10.0.0.1",
        "2002:c0a8:0101::1",
        "2002:7f00:0001::1",
    ];
    for ip in blocked {
        assert!(!is_public_ip(ip.parse().unwrap()), "{ip} should be blocked");
    }
    for ip in [
        "2606:4700:4700::1111",
        "2a00:1450::1",
        "::ffff:8.8.8.8",
        "64:ff9b::808:808",
        "2002:0808:0808::1",
    ] {
        assert!(is_public_ip(ip.parse().unwrap()), "{ip} should be public");
    }
}

#[test]
fn host_names() {
    for h in ["localhost", "LOCALHOST", "localhost.", "api.localhost", ""] {
        assert!(is_blocked_host_name(h), "{h:?}");
    }
    assert!(!is_blocked_host_name("example.com"));
    assert!(!is_blocked_host_name("localhost.example.com"));
}

#[test]
fn url_checks() {
    let cfg = LinkPreviewConfig::default();
    assert_eq!(
        check_url("ftp://x.test/", &cfg),
        Err(LinkError::UnsupportedScheme)
    );
    assert_eq!(
        check_url("file:///C:/Windows/win.ini", &cfg),
        Err(LinkError::UnsupportedScheme)
    );
    assert_eq!(
        check_url("javascript:alert(1)", &cfg),
        Err(LinkError::UnsupportedScheme)
    );
    assert_eq!(check_url("not a url", &cfg), Err(LinkError::InvalidUrl));
    assert_eq!(
        check_url("https://user:pw@x.test/", &cfg),
        Err(LinkError::InvalidUrl)
    );
    for u in [
        "http://127.0.0.1/",
        "http://localhost:8080/",
        "http://[::1]/",
        "http://10.0.0.1/",
        "http://169.254.169.254/latest/meta-data",
        "http://[fe80::1]/",
        "http://0x7f000001/",
        "http://2130706433/",
        "http://[::ffff:192.168.0.1]/",
    ] {
        assert_eq!(check_url(u, &cfg), Err(LinkError::BlockedTarget), "{u}");
    }
    assert!(check_url("https://example.com/a?b#c", &cfg).is_ok());
    let open = LinkPreviewConfig {
        allow_non_public_targets: true,
        ..Default::default()
    };
    assert!(check_url("http://127.0.0.1:1/", &open).is_ok());
}

fn fixed_lookup(addrs: Vec<IpAddr>) -> LookupFn {
    Arc::new(move |_netloc: &str| Ok(addrs.iter().map(|ip| SocketAddr::new(*ip, 80)).collect()))
}

#[test]
fn resolver_refuses_private_dns_answers() {
    let private = GuardedResolver::new(
        fixed_lookup(vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))]),
        true,
    );
    let e = private.resolve_checked("evil.test:80").unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    // Mixed answers: one bad address taints the whole name (rebinding/round-robin tricks).
    let mixed = GuardedResolver::new(
        fixed_lookup(vec![
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ]),
        true,
    );
    assert!(mixed.resolve_checked("mixed.test:443").is_err());
    let ok = GuardedResolver::new(
        fixed_lookup(vec![IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))]),
        true,
    );
    assert_eq!(ok.resolve_checked("good.test:443").unwrap().len(), 1);
    // Name check happens before any lookup.
    let never: LookupFn = Arc::new(|_| panic!("must not resolve"));
    assert!(GuardedResolver::new(never, true)
        .resolve_checked("[localhost]:80")
        .is_err());
    let off = GuardedResolver::new(fixed_lookup(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]), false);
    assert!(off.resolve_checked("localhost:80").is_ok());
}

#[test]
fn ureq_client_reports_blocked_dns_answer_without_connecting() {
    let cfg = LinkPreviewConfig::default();
    let client = UreqClient::with_lookup(
        &cfg,
        fixed_lookup(vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))]),
    );
    let url = url::Url::parse("http://intranet.test/").unwrap();
    let e = client
        .get(&HttpRequest {
            url: &url,
            accept: "*/*",
            timeout: Duration::from_secs(2),
        })
        .unwrap_err();
    assert_eq!(e, LinkError::BlockedTarget);
}

// ---------------------------------------------------------------- fake client pipeline

#[derive(Clone)]
struct FakeResp {
    status: u16,
    location: Option<&'static str>,
    content_type: Option<&'static str>,
    content_length: Option<u64>,
    body: Vec<u8>,
}

fn page(body: &str) -> FakeResp {
    FakeResp {
        status: 200,
        location: None,
        content_type: Some("text/html"),
        content_length: None,
        body: body.as_bytes().to_vec(),
    }
}

fn redirect(status: u16, to: &'static str) -> FakeResp {
    FakeResp {
        status,
        location: Some(to),
        content_type: None,
        content_length: None,
        body: Vec::new(),
    }
}

fn image(ct: &'static str, body: Vec<u8>) -> FakeResp {
    FakeResp {
        status: 200,
        location: None,
        content_type: Some(ct),
        content_length: Some(body.len() as u64),
        body,
    }
}

const PNG: &[u8] =
    b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";

#[derive(Default)]
struct FakeClient {
    routes: HashMap<String, FakeResp>,
    log: Mutex<Vec<String>>,
}

impl FakeClient {
    fn new(routes: &[(&str, FakeResp)]) -> Self {
        Self {
            routes: routes
                .iter()
                .map(|(u, r)| (u.to_string(), r.clone()))
                .collect(),
            log: Mutex::default(),
        }
    }
    fn requested(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl HttpClient for FakeClient {
    fn get(&self, req: &HttpRequest<'_>) -> Result<HttpResponse, LinkError> {
        self.log.lock().unwrap().push(req.url.to_string());
        let r = self
            .routes
            .get(req.url.as_str())
            .cloned()
            .unwrap_or(FakeResp {
                status: 404,
                location: None,
                content_type: None,
                content_length: None,
                body: Vec::new(),
            });
        Ok(HttpResponse {
            status: r.status,
            location: r.location.map(str::to_owned),
            content_type: r.content_type.map(str::to_owned),
            content_length: r.content_length,
            body: Box::new(Cursor::new(r.body)),
        })
    }
}

type Written = Arc<Mutex<Vec<(String, usize)>>>;

fn memory_writer() -> (ImageWriter, Written) {
    let written: Written = Arc::default();
    let w = Arc::clone(&written);
    let writer: ImageWriter = Arc::new(move |name: &str, data: &[u8]| {
        w.lock().unwrap().push((name.to_owned(), data.len()));
        Ok(PathBuf::from("thumbs").join(name))
    });
    (writer, written)
}

fn run(
    client: &FakeClient,
    cfg: &LinkPreviewConfig,
    url: &str,
) -> Result<fetch::Fetched, LinkError> {
    let (writer, _) = memory_writer();
    fetch_link(client, cfg, &writer, "link-1", url, &|| false)
}

#[test]
fn pipeline_title_and_relative_image() {
    let client = FakeClient::new(&[
        (
            "https://site.test/post/1",
            page(
                r#"<head><title>T</title><meta property="og:image" content="../img/p.png"></head>"#,
            ),
        ),
        (
            "https://site.test/img/p.png",
            image("image/png", PNG.to_vec()),
        ),
    ]);
    let (writer, written) = memory_writer();
    let f = fetch_link(
        &client,
        &LinkPreviewConfig::default(),
        &writer,
        "link-1",
        "https://site.test/post/1",
        &|| false,
    )
    .unwrap();
    assert_eq!(f.title.as_deref(), Some("T"));
    assert_eq!(f.image, Some(PathBuf::from("thumbs").join("link-1.png")));
    assert_eq!(f.image_kind, LinkImageKind::Preview);
    assert_eq!(f.image_error, None);
    assert_eq!(
        written.lock().unwrap().as_slice(),
        &[("link-1.png".to_owned(), PNG.len())]
    );
}

#[test]
fn pipeline_honours_base_href() {
    let client = FakeClient::new(&[
        (
            "https://site.test/a",
            page(r#"<base href="https://cdn.test/s/"><meta property="og:image" content="i.png">"#),
        ),
        ("https://cdn.test/s/i.png", image("image/png", PNG.to_vec())),
    ]);
    assert!(run(
        &client,
        &LinkPreviewConfig::default(),
        "https://site.test/a"
    )
    .unwrap()
    .image
    .is_some());
}

#[test]
fn redirects_are_followed_up_to_the_limit() {
    let client = FakeClient::new(&[
        ("http://a.test/", redirect(301, "https://a.test/1")),
        ("https://a.test/1", redirect(302, "/2")),
        ("https://a.test/2", redirect(307, "https://b.test/3")),
        ("https://b.test/3", page("<title>end</title>")),
    ]);
    let f = run(&client, &LinkPreviewConfig::default(), "http://a.test/").unwrap();
    assert_eq!(f.title.as_deref(), Some("end"));
    // 4 page/redirect hops + 1 `/favicon.ico` fallback attempt (page had no og:image or icon).
    assert_eq!(client.requested().len(), 5);
    assert_eq!(client.requested().last().map(String::as_str), Some("https://b.test/favicon.ico"));

    let strict = LinkPreviewConfig {
        max_redirects: 2,
        ..Default::default()
    };
    assert_eq!(
        run(&client, &strict, "http://a.test/"),
        Err(LinkError::TooManyRedirects)
    );
}

#[test]
fn https_to_http_redirect_is_refused() {
    let client = FakeClient::new(&[
        ("https://a.test/", redirect(302, "http://a.test/plain")),
        ("http://a.test/plain", page("<title>x</title>")),
    ]);
    assert_eq!(
        run(&client, &LinkPreviewConfig::default(), "https://a.test/"),
        Err(LinkError::InsecureRedirect)
    );
    assert_eq!(client.requested(), vec!["https://a.test/".to_owned()]);
}

#[test]
fn redirect_to_non_public_host_or_odd_scheme_is_refused() {
    let client = FakeClient::new(&[
        ("https://a.test/", redirect(302, "https://127.0.0.1/admin")),
        ("https://b.test/", redirect(302, "https://localhost/")),
        ("https://c.test/", redirect(302, "file:///etc/passwd")),
        ("https://d.test/", redirect(302, "https://[fd00::1]/")),
        (
            "https://e.test/",
            FakeResp {
                location: None,
                ..redirect(302, "")
            },
        ),
    ]);
    let cfg = LinkPreviewConfig::default();
    assert_eq!(
        run(&client, &cfg, "https://a.test/"),
        Err(LinkError::BlockedTarget)
    );
    assert_eq!(
        run(&client, &cfg, "https://b.test/"),
        Err(LinkError::BlockedTarget)
    );
    assert_eq!(
        run(&client, &cfg, "https://c.test/"),
        Err(LinkError::InsecureRedirect)
    );
    assert_eq!(
        run(&client, &cfg, "https://d.test/"),
        Err(LinkError::BlockedTarget)
    );
    assert_eq!(
        run(&client, &cfg, "https://e.test/"),
        Err(LinkError::HttpStatus(302))
    );
    assert!(!client
        .requested()
        .iter()
        .any(|u| u.contains("127.0.0.1") || u.contains("localhost")));
}

#[test]
fn page_status_and_content_type() {
    let client = FakeClient::new(&[
        (
            "https://a.test/json",
            FakeResp {
                content_type: Some("application/json"),
                ..page("{}")
            },
        ),
        (
            "https://a.test/xhtml",
            FakeResp {
                content_type: Some("application/xhtml+xml"),
                ..page("<title>x</title>")
            },
        ),
        (
            "https://a.test/none",
            FakeResp {
                content_type: None,
                ..page("<title>n</title>")
            },
        ),
        (
            "https://a.test/500",
            FakeResp {
                status: 500,
                ..page("")
            },
        ),
    ]);
    let cfg = LinkPreviewConfig::default();
    assert_eq!(
        run(&client, &cfg, "https://a.test/json"),
        Err(LinkError::UnsupportedContentType("application/json".into()))
    );
    assert_eq!(
        run(&client, &cfg, "https://a.test/xhtml")
            .unwrap()
            .title
            .as_deref(),
        Some("x")
    );
    assert_eq!(
        run(&client, &cfg, "https://a.test/none")
            .unwrap()
            .title
            .as_deref(),
        Some("n")
    );
    assert_eq!(
        run(&client, &cfg, "https://a.test/500"),
        Err(LinkError::HttpStatus(500))
    );
    assert_eq!(
        run(&client, &cfg, "https://a.test/missing"),
        Err(LinkError::HttpStatus(404))
    );
}

#[test]
fn html_is_capped_and_stops_after_head() {
    // The title sits past the cap: not found, but no error either.
    let mut body = "x".repeat(600 * 1024);
    body.push_str("<title>late</title>");
    let client = FakeClient::new(&[("https://a.test/", page(&body))]);
    let f = run(&client, &LinkPreviewConfig::default(), "https://a.test/").unwrap();
    assert_eq!(f.title, None);

    // A reader that would fail if read past </head>.
    struct HeadThenBoom(Cursor<Vec<u8>>);
    impl io::Read for HeadThenBoom {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            if n == 0 {
                panic!("read past </head>");
            }
            Ok(n)
        }
    }
    struct OneShot;
    impl HttpClient for OneShot {
        fn get(&self, _: &HttpRequest<'_>) -> Result<HttpResponse, LinkError> {
            Ok(HttpResponse {
                status: 200,
                location: None,
                content_type: Some("text/html".into()),
                content_length: None,
                body: Box::new(HeadThenBoom(Cursor::new(
                    b"<title>early</title></HEAD>".to_vec(),
                ))),
            })
        }
    }
    let (writer, _) = memory_writer();
    let f = fetch_link(
        &OneShot,
        &LinkPreviewConfig::default(),
        &writer,
        "s",
        "https://a.test/",
        &|| false,
    )
    .unwrap();
    assert_eq!(f.title.as_deref(), Some("early"));
}

#[test]
fn image_caps_and_types() {
    let big = {
        let mut v = PNG.to_vec();
        v.resize(2 * 1024 * 1024 + 1, 0);
        v
    };
    let lying_length = FakeResp {
        content_length: None,
        ..image("image/png", big.clone())
    };
    let html = |img: &str| {
        page(&format!(
            r#"<title>t</title><meta property="og:image" content="{img}">"#
        ))
    };
    let client = FakeClient::new(&[
        ("https://a.test/big", html("/big.png")),
        ("https://a.test/big.png", image("image/png", big)),
        ("https://a.test/chunked", html("/chunked.png")),
        ("https://a.test/chunked.png", lying_length),
        ("https://a.test/svg", html("/i.svg")),
        (
            "https://a.test/i.svg",
            image("image/svg+xml", b"<svg/>".to_vec()),
        ),
        ("https://a.test/html", html("/i.png")),
        ("https://a.test/i.png", image("text/html", PNG.to_vec())),
        ("https://a.test/fake", html("/fake.png")),
        (
            "https://a.test/fake.png",
            image("image/png", b"<html>not an image</html>".to_vec()),
        ),
        ("https://a.test/plain", html("http://a.test/p.png")),
        ("https://a.test/data", html("data:image/png;base64,AAAA")),
        ("https://a.test/ok", html("/ok.png")),
        ("https://a.test/ok.png", image("image/png", PNG.to_vec())),
    ]);
    let cfg = LinkPreviewConfig::default();
    let img_err = |u: &str| {
        let f = run(&client, &cfg, u).unwrap();
        assert_eq!(
            f.title.as_deref(),
            Some("t"),
            "title survives image failure"
        );
        assert_eq!(f.image, None);
        f.image_error
    };
    assert_eq!(img_err("https://a.test/big"), Some(LinkError::TooLarge));
    assert_eq!(img_err("https://a.test/chunked"), Some(LinkError::TooLarge));
    assert_eq!(
        img_err("https://a.test/svg"),
        Some(LinkError::UnsupportedContentType("image/svg+xml".into()))
    );
    assert_eq!(
        img_err("https://a.test/html"),
        Some(LinkError::UnsupportedContentType("text/html".into()))
    );
    assert_eq!(
        img_err("https://a.test/fake"),
        Some(LinkError::UnsupportedContentType("image/png".into()))
    );
    assert_eq!(
        img_err("https://a.test/plain"),
        Some(LinkError::InsecureRedirect)
    );
    assert_eq!(
        img_err("https://a.test/data"),
        Some(LinkError::UnsupportedScheme)
    );
    assert!(run(&client, &cfg, "https://a.test/ok")
        .unwrap()
        .image
        .is_some());

    let no_images = LinkPreviewConfig {
        fetch_images: false,
        ..Default::default()
    };
    let before = client.requested().len();
    assert_eq!(
        run(&client, &no_images, "https://a.test/ok").unwrap().image,
        None
    );
    assert_eq!(client.requested().len(), before + 1, "no image request");
}

#[test]
fn sniffing() {
    assert_eq!(sniff_image_ext(PNG), Some("png"));
    assert_eq!(sniff_image_ext(b"\xff\xd8\xff\xe0...."), Some("jpg"));
    assert_eq!(sniff_image_ext(b"GIF89a...."), Some("gif"));
    assert_eq!(sniff_image_ext(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
    assert_eq!(sniff_image_ext(b"\0\0\0\x1cftypavif"), Some("avif"));
    assert_eq!(sniff_image_ext(b"<svg xmlns="), None);
    assert_eq!(sniff_image_ext(b""), None);
}

#[test]
fn error_display_never_contains_the_url() {
    let all = [
        LinkError::Cancelled,
        LinkError::InvalidUrl,
        LinkError::UnsupportedScheme,
        LinkError::BlockedTarget,
        LinkError::TooManyRedirects,
        LinkError::InsecureRedirect,
        LinkError::BadRedirect,
        LinkError::HttpStatus(404),
        LinkError::TooLarge,
        LinkError::Timeout,
    ];
    for e in all {
        assert!(!e.to_string().contains("://"), "{e}");
    }
    assert_eq!(
        log_host("https://Secret.Example.com/private/path?token=1"),
        "secret.example.com"
    );
    assert_eq!(log_host("nonsense"), "?");
}

// ---------------------------------------------------------------- worker

/// A client whose every request blocks until the test releases it.
struct GatedClient {
    inner: FakeClient,
    gate: Mutex<mpsc::Receiver<()>>,
    started: mpsc::SyncSender<String>,
}

impl HttpClient for GatedClient {
    fn get(&self, req: &HttpRequest<'_>) -> Result<HttpResponse, LinkError> {
        let _ = self.started.try_send(req.url.to_string());
        let _ = self
            .gate
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10));
        self.inner.get(req)
    }
}

struct Harness {
    previewer: LinkPreviewer,
    events: mpsc::Receiver<LinkEvent>,
    release: mpsc::Sender<()>,
    started: mpsc::Receiver<String>,
    written: Written,
}

fn harness(enabled: bool, cfg: LinkPreviewConfig) -> Harness {
    let inner = FakeClient::new(&[
        (
            "https://a.test/",
            page(r#"<title>A</title><meta property="og:image" content="/a.png">"#),
        ),
        ("https://a.test/a.png", image("image/png", PNG.to_vec())),
        ("https://b.test/", page("<title>B</title>")),
    ]);
    let (release, gate) = mpsc::channel();
    let (started_tx, started) = mpsc::sync_channel(64);
    let client = Arc::new(GatedClient {
        inner,
        gate: Mutex::new(gate),
        started: started_tx,
    });
    let (ev_tx, events) = mpsc::channel();
    let ev_tx = Mutex::new(ev_tx);
    let on_event: EventFn = Arc::new(move |e| {
        let _ = ev_tx.lock().unwrap().send(e);
    });
    let (writer, written) = memory_writer();
    Harness {
        previewer: LinkPreviewer::with_client(enabled, cfg, client, writer, on_event),
        events,
        release,
        started,
        written,
    }
}

const WAIT: Duration = Duration::from_secs(10);

fn id(s: &str) -> ItemId {
    ItemId(s.to_owned())
}

#[test]
fn worker_fetches_and_reports() {
    let h = harness(true, LinkPreviewConfig::default());
    assert!(h.previewer.request(id("1"), "https://a.test/"));
    assert_eq!(
        h.events.recv_timeout(WAIT).unwrap(),
        LinkEvent::Fetching(id("1"))
    );
    assert!(h.previewer.is_fetching(&id("1")));
    h.release.send(()).unwrap();
    h.release.send(()).unwrap();
    match h.events.recv_timeout(WAIT).unwrap() {
        LinkEvent::Done {
            item,
            result: Ok(meta),
            image_error: None,
        } => {
            assert_eq!(item, id("1"));
            assert_eq!(meta.title.as_deref(), Some("A"));
            assert_eq!(meta.image, Some(PathBuf::from("thumbs").join("link-1.png")));
            assert!(meta.fetched_at > 0);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(!h.previewer.is_fetching(&id("1")));
}

#[test]
fn disabled_previewer_and_bad_urls_are_no_ops() {
    let h = harness(false, LinkPreviewConfig::default());
    assert!(!h.previewer.request(id("1"), "https://a.test/"));
    assert!(!h.previewer.is_fetching(&id("1")));
    h.previewer.set_enabled(true);
    assert!(!h.previewer.request(id("2"), "file:///C:/secret.txt"));
    assert!(!h.previewer.request(id("3"), "http://192.168.0.1/"));
    assert!(h.events.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(h.started.try_recv().is_err(), "no request was made");
}

#[test]
fn duplicate_requests_are_ignored() {
    let h = harness(true, LinkPreviewConfig::default());
    assert!(h.previewer.request(id("1"), "https://b.test/"));
    assert!(!h.previewer.request(id("1"), "https://b.test/"));
    assert!(!h.previewer.request(id("1"), "https://a.test/"));
    h.release.send(()).unwrap();
    h.release.send(()).unwrap(); // `/favicon.ico` fallback for page without og:image
    assert_eq!(
        h.events.recv_timeout(WAIT).unwrap(),
        LinkEvent::Fetching(id("1"))
    );
    assert!(matches!(
        h.events.recv_timeout(WAIT).unwrap(),
        LinkEvent::Done { .. }
    ));
    assert!(h.events.recv_timeout(Duration::from_millis(200)).is_err());
    // Done: the same item may be requested again.
    assert!(h.previewer.request(id("1"), "https://b.test/"));
}

#[test]
fn queue_is_bounded() {
    let cfg = LinkPreviewConfig {
        queue_capacity: 2,
        ..Default::default()
    };
    let h = harness(true, cfg);
    assert!(h.previewer.request(id("0"), "https://b.test/"));
    h.started.recv_timeout(WAIT).unwrap(); // worker holds job 0; queue is empty again
    assert!(h.previewer.request(id("1"), "https://b.test/"));
    assert!(h.previewer.request(id("2"), "https://b.test/"));
    assert!(
        !h.previewer.request(id("3"), "https://b.test/"),
        "queue full"
    );
    assert!(!h.previewer.is_fetching(&id("3")));
}

#[test]
fn kill_switch_cancels_queued_and_in_flight_work() {
    let h = harness(true, LinkPreviewConfig::default());
    assert!(h.previewer.request(id("1"), "https://a.test/"));
    assert!(h.previewer.request(id("2"), "https://b.test/"));
    h.started.recv_timeout(WAIT).unwrap(); // item 1 is in flight (blocked on the gate)
    h.previewer.set_enabled(false);
    assert!(!h.previewer.is_fetching(&id("1")));
    assert!(!h.previewer.is_fetching(&id("2")));
    assert!(!h.previewer.request(id("3"), "https://b.test/"));

    let mut cancelled = Vec::new();
    for _ in 0..4 {
        match h.events.recv_timeout(WAIT).unwrap() {
            LinkEvent::Cancelled(i) => cancelled.push(i),
            LinkEvent::Fetching(_) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    cancelled.sort();
    assert_eq!(cancelled, vec![id("1"), id("2")]);

    // Let the in-flight page request finish: no image request, no write, no Done.
    for _ in 0..3 {
        let _ = h.release.send(());
    }
    assert!(h.events.recv_timeout(Duration::from_millis(500)).is_err());
    assert!(h.written.lock().unwrap().is_empty());
    let urls: Vec<String> = h.started.try_iter().collect();
    assert!(!urls.iter().any(|u| u.ends_with(".png")), "{urls:?}");

    // Re-enabling works for new requests.
    h.previewer.set_enabled(true);
    assert!(h.previewer.request(id("1"), "https://b.test/"));
    let _ = h.release.send(());
    let _ = h.release.send(()); // `/favicon.ico` fallback for page without og:image
    assert_eq!(
        h.events.recv_timeout(WAIT).unwrap(),
        LinkEvent::Fetching(id("1"))
    );
    assert!(matches!(
        h.events.recv_timeout(WAIT).unwrap(),
        LinkEvent::Done { result: Ok(_), .. }
    ));
}

#[test]
fn fetching_event_always_precedes_done_when_worker_is_fast() {
    let client = Arc::new(FakeClient::new(&[("https://b.test/", page("<title>B</title>"))]));
    let (ev_tx, events) = mpsc::channel();
    let ev_tx = Mutex::new(ev_tx);
    let on_event: EventFn = Arc::new(move |e| {
        let _ = ev_tx.lock().unwrap().send(e);
    });
    let (writer, _written) = memory_writer();
    let previewer = LinkPreviewer::with_client(
        true,
        LinkPreviewConfig::default(),
        client,
        writer,
        on_event,
    );
    for i in 0..200 {
        let item = id(&format!("fast-{i}"));
        assert!(previewer.request(item.clone(), "https://b.test/"));
        assert_eq!(
            events.recv_timeout(WAIT).unwrap(),
            LinkEvent::Fetching(item.clone()),
            "Fetching must arrive before Done (iteration {i})"
        );
        assert!(matches!(
            events.recv_timeout(WAIT).unwrap(),
            LinkEvent::Done { item: done, result: Ok(_), .. } if done == item
        ));
    }
}

#[test]
fn concurrent_request_and_kill_switch_never_leaves_stuck_fetching_state() {
    let client = Arc::new(FakeClient::new(&[("https://b.test/", page("<title>B</title>"))]));
    let (ev_tx, _events) = mpsc::channel();
    let ev_tx = Mutex::new(ev_tx);
    let on_event: EventFn = Arc::new(move |e| {
        let _ = ev_tx.lock().unwrap().send(e);
    });
    let (writer, _written) = memory_writer();
    let previewer = Arc::new(LinkPreviewer::with_client(
        true,
        LinkPreviewConfig::default(),
        client,
        writer,
        on_event,
    ));
    let p1 = Arc::clone(&previewer);
    let requester = std::thread::spawn(move || {
        for i in 0..500 {
            let _ = p1.request(id(&format!("race-{}", i % 16)), "https://b.test/");
        }
    });
    let p2 = Arc::clone(&previewer);
    let toggler = std::thread::spawn(move || {
        for i in 0..500 {
            p2.set_enabled(i % 2 == 0);
        }
    });
    requester.join().unwrap();
    toggler.join().unwrap();
    previewer.set_enabled(false);
    for i in 0..16 {
        assert!(
            !previewer.is_fetching(&id(&format!("race-{i}"))),
            "item race-{i} stuck in fetching set after kill switch"
        );
    }
}

// ---------------------------------------------------------------- loopback end-to-end

struct Server {
    base: String,
    hits: Arc<Mutex<Vec<String>>>,
    _thread: std::thread::JoinHandle<()>,
}

/// Loopback server: `/` (HTML with a relative og:image), `/img.png`, `/r` (302 to `/`),
/// `/big.png` (3 MB "PNG"), `/slow` (never answers within the test timeouts).
fn serve() -> Server {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let hits: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&hits);
    let thread = std::thread::spawn(move || {
        for req in server.incoming_requests() {
            let path = req.url().to_owned();
            log.lock().unwrap().push(format!(
                "{path} ua={} cookie={}",
                header(&req, "User-Agent"),
                header(&req, "Cookie")
            ));
            let hdr = |k: &str, v: &str| tiny_http::Header::from_bytes(k, v).unwrap();
            let _ = match path.as_str() {
                "/" => req.respond(
                    tiny_http::Response::from_string(
                        "<!doctype html><html><head><title>Loopback &amp; Co</title>\
                         <meta content=\"img.png\" property=\"og:image\"></head><body>hi</body></html>",
                    )
                    .with_header(hdr("Content-Type", "text/html; charset=utf-8"))
                    .with_header(hdr("Set-Cookie", "track=1")),
                ),
                "/img.png" => req.respond(
                    tiny_http::Response::from_data(PNG.to_vec()).with_header(hdr("Content-Type", "image/png")),
                ),
                "/oembed-video" => req.respond(
                    tiny_http::Response::from_string(
                        r#"{"title":"  Sample   video  ","thumbnail_url":"https://i.ytimg.com/sample.png"}"#,
                    ).with_header(hdr("Content-Type", "application/json")),
                ),
                "/oembed-playlist" => req.respond(
                    tiny_http::Response::from_string(
                        r#"{"title":"Sample playlist","thumbnail_url":"https://i.ytimg.com/sample.png"}"#,
                    ).with_header(hdr("Content-Type", "application/json")),
                ),
                "/playlist" => req.respond(
                    tiny_http::Response::from_string(
                        "<title>Playlist from HTML</title><meta property=og:image content=/img.png>\
                         <meta property=og:description content='First  video in the playlist'>",
                    ).with_header(hdr("Content-Type", "text/html")),
                ),
                "/icon" => req.respond(
                    tiny_http::Response::from_string(
                        "<title>Icon Only</title><link rel='shortcut icon' href='/img.png'>",
                    ).with_header(hdr("Content-Type", "text/html")),
                ),
                "/bad-artwork" => req.respond(
                    tiny_http::Response::from_string(
                        "<title>Icon Only</title><meta name=twitter:image content=/missing.png>\
                         <link rel=icon href=/img.png>",
                    ).with_header(hdr("Content-Type", "text/html")),
                ),
                "/r" => req.respond(
                    tiny_http::Response::empty(302).with_header(hdr("Location", "/")),
                ),
                "/big" => req.respond(
                    tiny_http::Response::from_string("<title>big</title><meta property=og:image content=/big.png>")
                        .with_header(hdr("Content-Type", "text/html")),
                ),
                "/big.png" => {
                    let mut v = PNG.to_vec();
                    v.resize(3 * 1024 * 1024, 7);
                    req.respond(tiny_http::Response::from_data(v).with_header(hdr("Content-Type", "image/png")))
                }
                "/slow" => {
                    std::thread::sleep(Duration::from_secs(3));
                    req.respond(tiny_http::Response::from_string("late"))
                }
                _ => req.respond(tiny_http::Response::empty(404)),
            };
        }
    });
    Server {
        base: format!("http://127.0.0.1:{port}"),
        hits,
        _thread: thread,
    }
}

// Keep production routing intact and send its requests to a loopback fixture.
struct YoutubeLoopback {
    client: UreqClient,
    base: url::Url,
}

impl HttpClient for YoutubeLoopback {
    fn get(&self, req: &HttpRequest<'_>) -> Result<HttpResponse, LinkError> {
        let path = match req.url.path() {
            "/oembed" => {
                let source = req.url.query_pairs().find(|(key, _)| key == "url").unwrap().1;
                assert!(!source.contains("si="), "oEmbed must receive only the canonical URL");
                match source.as_ref() {
                    "https://www.youtube.com/watch?v=dQw4w9WgXcQ" => "/oembed-video",
                    "https://www.youtube.com/playlist?list=PLsample" => "/oembed-playlist",
                    _ => "/missing",
                }
            }
            "/sample.png" | "/vi/AAAAAAAAAAA/hqdefault.jpg" => "/img.png",
            path => path,
        };
        self.client.get(&HttpRequest {
            url: &self.base.join(path).unwrap(),
            ..*req
        })
    }
}

#[test]
fn youtube_thumbnails_and_fallbacks_over_loopback() {
    let server = serve();
    let cfg = loopback_cfg();
    let client = YoutubeLoopback {
        client: UreqClient::new(&cfg),
        base: url::Url::parse(&server.base).unwrap(),
    };
    for (url, title, description, kind, expect_image, requests) in [
        ("https://youtu.be/dQw4w9WgXcQ?si=tracking", Some("Sample video"), None,
            LinkImageKind::Preview, true, &["/oembed-video", "/img.png"][..]),
        ("https://youtube.com/playlist?list=PLsample", Some("Sample playlist"), None,
            LinkImageKind::Preview, true, &["/oembed-playlist", "/img.png"][..]),
        ("https://youtube.com/shorts/AAAAAAAAAAA", None, None,
            LinkImageKind::Preview, true, &["/missing", "/img.png"][..]),
        ("https://m.youtube.com/playlist?list=PLfallback", Some("Playlist from HTML"),
            Some("First video in the playlist"), LinkImageKind::Preview, true,
            &["/missing", "/playlist", "/img.png"][..]),
        // Pages with only a favicon (or a broken social image + favicon) fall back to the
        // declared favicon with `LinkImageKind::Favicon`.
        ("https://example.org/icon", Some("Icon Only"), None, LinkImageKind::Favicon, true,
            &["/icon", "/img.png"][..]),
        ("https://example.org/bad-artwork", Some("Icon Only"), None, LinkImageKind::Favicon, true,
            &["/bad-artwork", "/missing.png", "/img.png"][..]),
    ] {
        let (writer, writes) = memory_writer();
        let result = fetch_link(&client, &cfg, &writer, "fixture", url, &|| false).unwrap();
        assert_eq!(result.title.as_deref(), title);
        assert_eq!(result.description.as_deref(), description);
        assert_eq!(result.image_kind, kind);
        assert_eq!(result.image.is_some(), expect_image);
        if expect_image {
            assert!(result.image_error.is_none());
            assert_eq!(writes.lock().unwrap().len(), 1);
        } else {
            assert_eq!(writes.lock().unwrap().len(), 0);
        }
        assert!(result.favicon.is_none());
        let mut hits = server.hits.lock().unwrap();
        assert_eq!(hits.iter().map(|s| s.split_whitespace().next().unwrap()).collect::<Vec<_>>(), requests);
        hits.clear();
    }
}

#[test]
#[ignore = "optional loopback load for sampling process memory"]
fn youtube_preview_worker_memory_probe() {
    let server = serve();
    let cfg = loopback_cfg();
    let client = Arc::new(YoutubeLoopback {
        client: UreqClient::new(&cfg),
        base: url::Url::parse(&server.base).unwrap(),
    });
    let writer: ImageWriter = Arc::new(|name, _| Ok(PathBuf::from(name)));
    let (tx, rx) = mpsc::channel();
    let worker = LinkPreviewer::with_client(true, cfg, client, writer, Arc::new(move |event| {
        let _ = tx.send(event);
    }));
    let urls = [
        "https://example.org/",
        "https://youtu.be/dQw4w9WgXcQ",
        "https://youtube.com/playlist?list=PLfallback",
    ];
    for (phase, count) in [("warm", 50), ("baseline", 500), ("youtube", 1500), ("youtube again", 1500)] {
        for n in 0..count {
            let url = if phase == "baseline" { urls[0] } else { urls[n % urls.len()] };
            assert!(worker.request(id("memory-probe"), url));
            let (result, image_error) = next_done(&rx);
            assert!(result.unwrap().image.is_some());
            assert!(image_error.is_none());
            server.hits.lock().unwrap().clear();
        }
        println!("Completed {phase}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn header(req: &tiny_http::Request, name: &'static str) -> String {
    req.headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.to_string())
        .unwrap_or_default()
}

fn loopback_cfg() -> LinkPreviewConfig {
    LinkPreviewConfig {
        // Explicitly disables the SSRF guard: the test server is on 127.0.0.1.
        allow_non_public_targets: true,
        ..Default::default()
    }
}

fn real_previewer(
    cfg: LinkPreviewConfig,
    writer: ImageWriter,
) -> (LinkPreviewer, mpsc::Receiver<LinkEvent>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let on_event: EventFn = Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    (LinkPreviewer::new(true, cfg, writer, on_event), rx)
}

fn next_done(rx: &mpsc::Receiver<LinkEvent>) -> (Result<LinkMeta, LinkError>, Option<LinkError>) {
    loop {
        match rx.recv_timeout(Duration::from_secs(20)).expect("event") {
            LinkEvent::Done {
                result,
                image_error,
                ..
            } => return (result, image_error),
            LinkEvent::Fetching(_) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}

fn dir_writer(dir: PathBuf) -> ImageWriter {
    Arc::new(move |name: &str, data: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, data).map_err(|e| crate::ShelfError::Other(e.into()))?;
        Ok(path)
    })
}

#[test]
fn end_to_end_over_loopback() {
    let srv = serve();
    let tmp = tempfile::tempdir().unwrap();
    let (p, rx) = real_previewer(loopback_cfg(), dir_writer(tmp.path().to_path_buf()));

    assert!(p.request(id("e2e"), &format!("{}/r", srv.base)));
    let (result, image_error) = next_done(&rx);
    let meta = result.unwrap();
    assert_eq!(image_error, None);
    assert_eq!(meta.title.as_deref(), Some("Loopback & Co"));
    let img = meta.image.expect("image stored");
    assert_eq!(img, tmp.path().join("link-e2e.png"));
    assert_eq!(std::fs::read(&img).unwrap(), PNG);

    // Big image: title kept, image refused.
    assert!(p.request(id("big"), &format!("{}/big", srv.base)));
    let (result, image_error) = next_done(&rx);
    assert_eq!(result.unwrap().title.as_deref(), Some("big"));
    assert_eq!(image_error, Some(LinkError::TooLarge));

    let hits = srv.hits.lock().unwrap().clone();
    let paths: Vec<&str> = hits.iter().map(|h| h.split(' ').next().unwrap()).collect();
    assert_eq!(&paths[..3], &["/r", "/", "/img.png"]);
    for h in &hits {
        assert!(h.contains(&format!("ua={USER_AGENT}")), "{h}");
        assert!(h.ends_with("cookie="), "no cookies sent: {h}");
    }
}

#[test]
fn loopback_is_refused_with_the_guard_on() {
    let srv = serve();
    let (writer, _) = memory_writer();
    let cfg = LinkPreviewConfig::default();
    // `request` refuses the IP literal up front...
    let (p, _rx) = real_previewer(cfg.clone(), writer.clone());
    assert!(!p.request(id("x"), &format!("{}/", srv.base)));
    // ...and the client's resolver refuses a name that resolves to loopback.
    let port = srv.base.rsplit(':').next().unwrap().to_owned();
    let client = UreqClient::with_lookup(&cfg, fixed_lookup(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]));
    let res = fetch_link(
        &client,
        &cfg,
        &writer,
        "s",
        &format!("http://rebind.test:{port}/"),
        &|| false,
    );
    assert_eq!(res, Err(LinkError::BlockedTarget));
    assert!(
        srv.hits.lock().unwrap().is_empty(),
        "server never contacted"
    );
}

#[test]
fn loopback_timeout() {
    let srv = serve();
    let cfg = LinkPreviewConfig {
        page_timeout: Duration::from_millis(700),
        ..loopback_cfg()
    };
    let client = UreqClient::new(&cfg);
    let (writer, _) = memory_writer();
    let res = fetch_link(
        &client,
        &cfg,
        &writer,
        "s",
        &format!("{}/slow", srv.base),
        &|| false,
    );
    assert_eq!(res, Err(LinkError::Timeout));
}

#[cfg(feature = "sqlite")]
#[test]
fn end_to_end_into_sqlite_store() {
    use crate::sqlite::SqliteStore;
    use crate::{ItemStore, Lane, NewItem, Origin};

    let srv = serve();
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open_in_memory(&tmp.path().join("shelf")).unwrap());
    let url = format!("{}/", srv.base);
    let item = store
        .insert(NewItem::from_text(
            Lane::QuickSend,
            url.clone(),
            Origin::pc(None),
            1,
        ))
        .unwrap();
    let (p, rx) = real_previewer(loopback_cfg(), sqlite_image_writer(Arc::clone(&store)));
    assert!(p.request(item.id.clone(), &url));
    let (result, _) = next_done(&rx);
    let meta = result.unwrap();
    let img = meta.image.clone().unwrap();
    assert!(img.starts_with(store.thumbs_dir()), "{img:?}");
    store.set_link_meta(&item.id, Some(meta.clone())).unwrap();
    assert_eq!(store.get(&item.id).unwrap().link_meta, Some(meta));
}

#[test]
fn html_favicon_ranking_skips_svg_and_splits_dark_light_schemes() {
    let m = extract(
        br#"<head>
            <link rel="icon" type="image/svg+xml" href="/logo.svg">
            <link rel="icon" href="data:image/svg+xml,<svg/>">
            <link rel="icon" sizes="16x16" href="/small-16.png">
            <link rel="alternate icon" type="image/png" sizes="96x96" href="/crisp-96.png">
            <link rel="apple-touch-icon" sizes="180x180" href="/apple-180.png">
            <link rel="icon" media="(prefers-color-scheme: light)" sizes="64x64" href="/light-64.png">
            <link rel="icon" media="(prefers-color-scheme: dark)" sizes="64x64" href="/dark-64.png">
            <link rel="icon" media="(prefers-color-scheme: dark)" type="image/svg+xml" href="/dark.svg">
        </head>"#,
    );
    let light = m.ranked_icons(IconScheme::Light);
    assert_eq!(light[0], "/light-64.png", "explicit light scheme wins first: {light:?}");
    assert_eq!(light[1], "/crisp-96.png", "high-res 96px beats apple-touch and 16px: {light:?}");
    assert!(!light.contains(&"/logo.svg"), "SVGs are skipped");
    assert!(!light.contains(&"/dark-64.png"), "dark-only icons excluded from light list");

    let dark = m.ranked_icons(IconScheme::Dark);
    assert_eq!(dark, vec!["/dark-64.png"], "only raster dark-scheme icons returned: {dark:?}");
}

#[test]
fn pipeline_fetches_dark_and_light_favicons_and_falls_back_to_favicon_ico() {
    let ico: Vec<u8> = vec![0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0, 0, 0];
    let client = FakeClient::new(&[
        // 1. Page with explicit dark + light favicons (and an SVG icon declared first).
        (
            "https://themed.test/",
            page(
                r#"<head><title>Themed</title>
                <link rel="icon" type="image/svg+xml" href="/icon.svg">
                <link rel="icon" media="(prefers-color-scheme: light)" href="/light.png">
                <link rel="icon" media="(prefers-color-scheme: dark)" href="/dark.png">
                </head>"#,
            ),
        ),
        ("https://themed.test/light.png", image("image/png", PNG.to_vec())),
        ("https://themed.test/dark.png", image("image/png", PNG.to_vec())),
        // 2. Page with NO `<link rel="icon">` -> falls back to `/favicon.ico` (even with octet-stream).
        ("https://plain.test/docs/page", page("<head><title>Plain</title></head>")),
        (
            "https://plain.test/favicon.ico",
            image("application/octet-stream", ico),
        ),
        // 3. Page with og:image AND `<link rel="icon">` -> stores preview + favicon side-by-side.
        (
            "https://rich.test/",
            page(
                r#"<head><title>Rich</title>
                <meta property="og:image" content="/og.png">
                <link rel="icon" sizes="64x64" href="/fav.png">
                </head>"#,
            ),
        ),
        ("https://rich.test/og.png", image("image/png", PNG.to_vec())),
        ("https://rich.test/fav.png", image("image/png", PNG.to_vec())),
    ]);
    let cfg = LinkPreviewConfig::default();

    let themed = run(&client, &cfg, "https://themed.test/").unwrap();
    assert_eq!(themed.image_kind, LinkImageKind::Favicon);
    assert_eq!(themed.image, Some(PathBuf::from("thumbs").join("link-1.png")));
    assert_eq!(themed.favicon, Some(PathBuf::from("thumbs").join("link-1-dark.png")));

    let plain = run(&client, &cfg, "https://plain.test/docs/page").unwrap();
    assert_eq!(plain.image_kind, LinkImageKind::Favicon);
    assert_eq!(plain.image, Some(PathBuf::from("thumbs").join("link-1.ico")));
    assert_eq!(plain.favicon, None);

    let rich = run(&client, &cfg, "https://rich.test/").unwrap();
    assert_eq!(rich.image_kind, LinkImageKind::Preview);
    assert_eq!(rich.image, Some(PathBuf::from("thumbs").join("link-1.png")));
    assert_eq!(rich.favicon, Some(PathBuf::from("thumbs").join("link-1-favicon.png")));
}
