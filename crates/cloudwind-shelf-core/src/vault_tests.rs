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
    let (vault, member) = (pair(7), pair(9));
    let purpose = vault_purpose(&vault.id(), &"ab".repeat(32));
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
    let mut item = vault.id_bytes().to_vec();
    item.extend(
        seal_with(
            &pair(11),
            vault.public(),
            ITEM_PURPOSE,
            &envelope.encode().unwrap(),
        )
        .unwrap(),
    );
    let code = "K7MPQ-4XQ2R-0A1B2-C3D4E-ZYXWV";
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
            "recipient_seed": 9, "recipient_public": b64(member.public()), "purpose": purpose,
            "plain": b64(&vault.secret()),
            "sealed": b64(&seal_with(&pair(10), member.public(), &purpose, &vault.secret()).unwrap()),
        },
        "vault": {"seed": 7, "public": b64(vault.public()), "id": vault.id()},
        "code": {
            "code": code, "sealed": b64(&seal_with_code(&vault, code).unwrap()),
            "typed_ok": ["k7mpq4xq2r0a1b2c3d4ezyxwv", " K7MPQ 4XQ2R OAIB2 C3D4E ZYXWV "],
            "typed_bad": ["", "K7MPQ", "K7MPQ-4XQ2R-0A1B2-C3D4E-ZYXWU", "K7MPQ-4XQ2R-0A1B2-C3D4E-ZYXWVV"],
            "typed_wrong": ["K7MPQ-4XQ2R-0A1B2-C3D4E-ZYXWT"],
        },
        "item": {"sealed": b64(&item), "envelope": envelope},
        "file": {"key": b64(&[5; 32]), "piece": PIECE,
                 "plain": "byte i is (i * 7 + i / 256) mod 256", "cases": files},
        "member_signature": {"member": "ab".repeat(32), "public": b64(member.public()),
                             "text": format!("slipstream-box-key/1\n{}\n{}", "ab".repeat(32), b64(member.public()))},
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

    let opened = pair(9)
        .open(
            stored["box"]["purpose"].as_str().unwrap(),
            &from_b64(&stored["box"]["sealed"]),
        )
        .unwrap();
    assert_eq!(*opened, from_b64(&stored["box"]["plain"]));
    let envelope = Envelope::open(&from_b64(&stored["item"]["sealed"]), [&pair(7)])
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(&*envelope).unwrap(),
        stored["item"]["envelope"]
    );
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
fn recovery_codes_are_forgiving_and_exact() {
    let vault = KeyPair::generate();
    let code = new_code();
    assert_eq!(code.len(), 29);
    let sealed = seal_with_code(&vault, &code).unwrap();
    let typed = code.replace('-', " ").to_lowercase().replace('0', "o");
    for typed in [code.as_str(), typed.as_str()] {
        let opened = open_with_code(&vault.id(), &sealed, typed).unwrap();
        assert_eq!(opened.public(), vault.public());
    }
    assert!(open_with_code(&vault.id(), &sealed, &new_code()).is_none());
    assert!(open_with_code(&KeyPair::generate().id(), &sealed, &code).is_none());
    let cases = &fixtures()["code"];
    for typed in cases["typed_ok"].as_array().unwrap() {
        assert!(normalize_code(typed.as_str().unwrap()).is_some());
    }
    for typed in cases["typed_bad"].as_array().unwrap() {
        assert!(normalize_code(typed.as_str().unwrap()).is_none());
    }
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
