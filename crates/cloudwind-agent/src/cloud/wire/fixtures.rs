use super::*;
use std::path::Path;

#[derive(Serialize, Deserialize)]
struct Fixture {
    key: String,
    gzip: String,
    fingerprint: String,
    swift_json: String,
}

#[test]
fn swift_cloud_state_fixtures() {
    let input = [
        r#"{"collection":{"uid":"00000000000000000000000000000001","name":{"v":"Ideas / 📝","t":"000000000001-0000-aaaaaaaaaaaaaaaa"},"color":{"v":null,"t":"000000000001-0000-aaaaaaaaaaaaaaaa"},"order":{"v":1000,"t":"000000000001-0000-aaaaaaaaaaaaaaaa"}}}"#,
        r#"{"item":{"uid":"00000000000000000000000000000002","content":{"v":{"kind":"text","text":"line one\nline two / 📝","formats":{"html":"PGI+eDwvYj4="}},"t":"000000000002-0000-bbbbbbbbbbbbbbbb"},"title":{"v":null,"t":"000000000002-0000-bbbbbbbbbbbbbbbb"},"in":{"00000000000000000000000000000001":{"v":true,"t":"000000000002-0000-bbbbbbbbbbbbbbbb"}},"origin":"Mac","created":2,"meta_t":"000000000002-0000-bbbbbbbbbbbbbbbb"}}"#,
        r#"{"item":{"uid":"00000000000000000000000000000003","in":{"00000000000000000000000000000001":{"v":false,"t":"000000000003-0000-cccccccccccccccc"}},"deleted":{"v":true,"t":"000000000003-0000-cccccccccccccccc"}}}"#,
        r#"{"collection":{"uid":"00000000000000000000000000000001","name":{"v":"Ideas / 📝","t":"000000000001-0000-aaaaaaaaaaaaaaaa"},"color":{"v":null,"t":"000000000001-0000-aaaaaaaaaaaaaaaa"},"order":{"v":1000,"t":"000000000001-0000-aaaaaaaaaaaaaaaa"},"cloud":{"v":false,"t":"000000000004-0000-dddddddddddddddd"}}}"#,
    ];
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/fixtures/cloud_state.json");
    if std::env::var_os("SLIPSTREAM_WRITE_CLOUD_STATE_FIXTURES").is_some() {
        let fixtures: Vec<_> = input
            .iter()
            .enumerate()
            .map(|(index, json)| {
                let record: CloudRecord = serde_json::from_str(json).unwrap();
                let writer = format!("{:032x}", index + 10);
                let key = StateKey::path(&writer, bucket(&record), &"7".repeat(32));
                let mut records = tempfile::tempfile().unwrap();
                serde_json::to_writer(&mut records, &record).unwrap();
                records.write_all(b"\n").unwrap();
                let parsed = StateKey::parse(&key).unwrap();
                let mut body = write_state(&parsed, &"a".repeat(64), &mut records).unwrap();
                let mut bytes = Vec::new();
                body.read_to_end(&mut bytes).unwrap();
                Fixture {
                    key,
                    gzip: bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
                    fingerprint: fingerprint(&record).unwrap(),
                    swift_json: serde_json::to_value(&record).unwrap().to_string(),
                }
            })
            .collect();
        let json = serde_json::to_string_pretty(&fixtures).unwrap() + "\n";
        std::fs::write(&path, json.replace('\n', "\r\n")).unwrap();
    }

    let fixtures: Vec<Fixture> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(fixtures.len(), input.len());
    for (fixture, expected) in fixtures.iter().zip(input) {
        let record: CloudRecord = serde_json::from_str(expected).unwrap();
        assert_eq!(fingerprint(&record).unwrap(), fixture.fingerprint);
        let key = StateKey::parse(&fixture.key).unwrap();
        let compressed: Vec<_> = fixture
            .gzip
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        let mut count = 0;
        read_state(&key, compressed.as_slice(), |row| {
            assert_eq!(fingerprint(&row)?, fixture.fingerprint);
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);

        // Swift's serializer emits alphabetically ordered fields. The Swift test checks these same bytes.
        let mut swift = GzEncoder::new(Vec::new(), Compression::fast());
        writeln!(
            swift,
            r#"{{"device":"{}","enc":null,"v":1,"write":"{}","writer":"{}"}}"#,
            "a".repeat(64),
            key.write,
            key.writer
        )
        .unwrap();
        writeln!(swift, "{}", fixture.swift_json).unwrap();
        let data = swift.finish().unwrap();
        let mut count = 0;
        read_state(&key, data.as_slice(), |row| {
            assert_eq!(fingerprint(&row)?, fixture.fingerprint);
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);
    }
}
