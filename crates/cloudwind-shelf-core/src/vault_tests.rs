use std::io::Cursor;

use serde_json::{json, Value};

use super::*;

const FIXTURES: &str = "../../docs/fixtures/locked_collections.json";

fn pair(seed: u8) -> KeyPair {
    KeyPair::from_secret(&[seed; 32]).unwrap()
}

fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

fn from_b64(value: &Value) -> Vec<u8> {
    STANDARD.decode(value.as_str().unwrap()).unwrap()
}

/// Content of a test file: byte `i` is `i * 7 + i / 256`, cut to a byte.
fn content(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i * 7 + i / 256) as u8).collect()
}

fn fixtures() -> Value {
    let vault = pair(7);
    let envelope = Envelope {
        v: 1,
        kind: "text".into(),
        text: Some("sk-test-1234 grüße 👋".into()),
        title: Some("My key".into()),
        app: Some("Notes".into()),
        formats: [("html".to_owned(), b64(b"<b>sk</b>"))].into(),
        places: vec!["all".into(), "cd".repeat(16)],
        ..Envelope::default()
    };
    let secret = Envelope {
        v: 1,
        kind: "file".into(),
        name: Some("passport.pdf".into()),
        mime: Some("application/pdf".into()),
        size: Some(1),
        key: Some(b64(&[5; 32])),
        secret: Some("protected_file".into()),
        ..Envelope::default()
    };
    let sealed = |envelope: &Envelope, once: u8| {
        let mut item = vault.id_bytes().to_vec();
        item.extend(
            seal_with(
                &pair(once),
                vault.public(),
                ITEM_PURPOSE,
                &envelope.encode().unwrap(),
            )
            .unwrap(),
        );
        b64(&item)
    };
    let secret_file = {
        let mut out = Vec::new();
        FileKey(Zeroizing::new([5; 32]))
            .encrypt(content(1).as_slice(), &mut out)
            .unwrap()
    };
    let files: Vec<Value> = [0, 1, PIECE - 1, PIECE, PIECE + 1, 3 * PIECE]
        .into_iter()
        .map(|size| {
            let mut out = Vec::new();
            let key = FileKey(Zeroizing::new([5; 32]));
            let (_, sealed, sha) = key.encrypt(content(size).as_slice(), &mut out).unwrap();
            json!({"size": size, "sealed_size": sealed, "sha256": sha,
                   "sealed": (size < 2).then(|| b64(&out))})
        })
        .collect();
    json!({
        "about": "Shared cases for docs/LOCKED_COLLECTIONS.md. A key's private part is 32 times its seed byte. Regenerate with SLIPSTREAM_WRITE_LOCKED_FIXTURES=1.",
        "box": {
            "recipient_seed": 7, "purpose": "test", "plain": b64(b"only for you"),
            "sealed": b64(&seal_with(&pair(10), vault.public(), "test", b"only for you").unwrap()),
        },
        "vault": {"seed": 7, "public": b64(vault.public()), "id": vault.id(),
                  "record": {"uid": "vault", "vault": {format!("key:{}", vault.id()): {"v": b64(&vault.secret()), "t": format!("019438f2b400-0000-{}", "a".repeat(16))}}}},
        "item": {"sealed": sealed(&envelope, 11), "envelope": envelope},
        "secret": {
            "content": {"kind": "locked", "secret": "protected_file", "size": secret_file.1, "sha256": secret_file.2,
                        "formats": {"sealed": sealed(&secret, 12)}},
            "envelope": secret,
        },
        "file": {"key": b64(&[5; 32]), "piece": PIECE,
                 "plain": "byte i is (i * 7 + i / 256) mod 256", "cases": files},
    })
}

#[test]
fn shared_fixtures_match() {
    let made = fixtures();
    if std::env::var_os("SLIPSTREAM_WRITE_LOCKED_FIXTURES").is_some() {
        let text = serde_json::to_string_pretty(&made).unwrap() + "\n";
        std::fs::write(FIXTURES, text).unwrap();
    }
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(FIXTURES).unwrap()).unwrap();
    assert_eq!(stored, made);

    let opened = pair(7)
        .open(
            stored["box"]["purpose"].as_str().unwrap(),
            &from_b64(&stored["box"]["sealed"]),
        )
        .unwrap();
    assert_eq!(*opened, from_b64(&stored["box"]["plain"]));
    for (sealed, envelope) in [
        (&stored["item"]["sealed"], &stored["item"]["envelope"]),
        (
            &stored["secret"]["content"]["formats"]["sealed"],
            &stored["secret"]["envelope"],
        ),
    ] {
        let opened = Envelope::open(&from_b64(sealed), [&pair(7)])
            .unwrap()
            .unwrap();
        assert_eq!(&serde_json::to_value(&*opened).unwrap(), envelope);
    }
}

#[test]
fn a_box_opens_only_with_its_key_and_purpose() {
    let (key, other) = (KeyPair::generate(), KeyPair::generate());
    let sealed = seal_for(key.public(), "a", b"secret").unwrap();
    assert_eq!(*key.open("a", &sealed).unwrap(), b"secret");
    assert!(key.open("b", &sealed).is_err());
    assert!(other.open("a", &sealed).is_err());
    for i in [0, 5, 70, sealed.len() - 1] {
        let mut changed = sealed.clone();
        changed[i] ^= 1;
        assert!(key.open("a", &changed).is_err());
    }
    for cut in [0, 1, 66, sealed.len() - 1] {
        assert!(key.open("a", &sealed[..cut]).is_err());
    }
    assert_ne!(sealed, seal_for(key.public(), "a", b"secret").unwrap());
}

#[test]
fn an_envelope_of_an_unknown_vault_is_not_an_error() {
    let (vault, other) = (KeyPair::generate(), KeyPair::generate());
    let envelope = Envelope {
        v: 1,
        kind: "text".into(),
        text: Some("hidden".into()),
        ..Envelope::default()
    };
    let sealed = envelope.seal(&vault).unwrap();
    assert!(Envelope::open(&sealed, [&other]).unwrap().is_none());
    assert_eq!(
        *Envelope::open(&sealed, [&other, &vault]).unwrap().unwrap(),
        envelope
    );
    assert!(!format!("{envelope:?}").contains("hidden"));
}

#[test]
fn encrypted_files_read_from_anywhere_and_notice_changes() {
    for size in [0, 1, PIECE - 1, PIECE, PIECE + 1, 2 * PIECE + 77] {
        let plain = content(size);
        let key = FileKey::from_base64(&FileKey::generate().to_base64()).unwrap();
        let mut sealed = Vec::new();
        let (read, written, _) = key.encrypt(plain.as_slice(), &mut sealed).unwrap();
        assert_eq!((read, written), (size as u64, sealed.len() as u64));
        let mut out = Vec::new();
        key.decrypt(Cursor::new(&sealed), &mut out).unwrap();
        assert!(out == plain);

        let mut reader = FileReader::new(&key, Cursor::new(&sealed)).unwrap();
        assert_eq!(reader.size(), size as u64);
        for at in [size / 2, 0, size.saturating_sub(3)] {
            reader.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut rest = Vec::new();
            reader.read_to_end(&mut rest).unwrap();
            assert!(rest == plain[at..]);
        }

        let fails = |bytes: &[u8]| key.decrypt(Cursor::new(bytes), io::sink()).is_err();
        let mut changed = sealed.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(fails(&changed));
        assert!(fails(&sealed[..sealed.len() - 1]));
        if size > PIECE {
            // A file cut at a piece is not mistaken for a shorter one.
            assert!(fails(&sealed[..PIECE + TAG]));
            let mut swapped = sealed[PIECE + TAG..].to_vec();
            swapped.extend_from_slice(&sealed[..PIECE + TAG]);
            assert!(fails(&swapped));
        }
        assert!(FileKey::generate()
            .decrypt(Cursor::new(&sealed), io::sink())
            .is_err());
    }
}
