//! Shared wire vectors exercised by the Rust store and consumed by the phone merge engines.
use super::tests::{make, snap};
use super::*;
use serde_json::{json, Value};

const CAT: &str = "11111111111111111111111111111111";
const OTHER: &str = "22222222222222222222222222222222";
const ITEM_UID: &str = "33333333333333333333333333333333";
const ITEM_B: &str = "44444444444444444444444444444444";
const FUTURE: &str = "ffffffffff00-0000-0000000000000002";

fn stamp(n: u16) -> String {
    format!("018f00000000-{n:04x}-0000000000000002")
}

fn field(value: impl Serialize, n: u16) -> Value {
    json!({"v":value, "t":stamp(n)})
}

fn category(uid: &str, label: &str, n: u16) -> Value {
    json!({"uid":uid,"name":field(label, n),"color":field(None::<String>, n),
        "order":field(1000,n),"deleted":field(false,n)})
}

fn item(uid: &str, cat: &str, text: &str, n: u16) -> Value {
    json!({"uid":uid,"content":field(json!({"kind":"text","text":text}),n),
        "title":field(None::<String>,n),"favorite":field(false,n),"in":{cat:field(true,n)},
        "deleted":field(false,n),"origin":"Other PC","created":1000,"meta_t":stamp(n)})
}

fn page(collections: Vec<Value>, items: Vec<Value>) -> Value {
    json!({"v":1,"cursor":"015e.6","full":false,"more":false,"collections":collections,"items":items})
}

fn i(fields: Value) -> Value {
    page(vec![], vec![fields])
}

fn c(fields: Value) -> Value {
    page(vec![fields], vec![])
}

fn starting() -> Value {
    page(
        vec![category(CAT, "Ideas", 1), category(OTHER, "Other", 1)],
        vec![item(ITEM_UID, CAT, "body", 2)],
    )
}

fn run(name: &str, starting: Value, pages: Vec<Value>) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let store = make(dir.path(), 1);
    store
        .lock()
        .execute("UPDATE library_state SET millis = 0, counter = 0, replica = '01234567890123456789012345678901'", [])
        .unwrap();
    for value in std::iter::once(&starting).chain(pages.iter()) {
        let page = serde_json::from_value::<LibraryPage>(value.clone()).unwrap();
        store.apply_library_push("fixture", &page).unwrap();
    }
    let (ms, count): (i64, i64) = store
        .lock()
        .query_row("SELECT millis,counter FROM library_state", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    let projected = store.sync_changes(None, 500).unwrap();
    let outcome = snap(&store);
    json!({"name":name,"starting":starting,"pages":pages,
        "expected":{"clock":{"millis":ms,"counter":count},
                    "collection_count":projected.categories.len(),
                    "visible_item_count":projected.items.len(),
                    "history_item_count":store.len() - projected.items.len(),
                    "collections":outcome.collections,"items":outcome.items}})
}

fn deleted(uid: &str, n: u16) -> Value {
    i(json!({"uid":uid,"deleted":field(true,n)}))
}

fn offline_cases() -> Vec<Value> {
    vec![
        run(
            "one device deletes an item",
            starting(),
            vec![deleted(ITEM_UID, 3)],
        ),
        run(
            "both devices delete an item",
            starting(),
            vec![deleted(ITEM_UID, 5), deleted(ITEM_UID, 4)],
        ),
        run(
            "later edit, star and move revive a deleted item",
            starting(),
            vec![
                i(
                    json!({"uid":ITEM_UID,"title":field("edited",7),"favorite":field(true,6),
                "in":{CAT:field(false,5),OTHER:field(true,5)}}),
                ),
                deleted(ITEM_UID, 4),
            ],
        ),
        run(
            "later deletion wins over an edit",
            starting(),
            vec![
                deleted(ITEM_UID, 9),
                i(json!({"uid":ITEM_UID,"title":field("earlier",8)})),
            ],
        ),
        run(
            "add items on several devices",
            starting(),
            vec![
                i(item(ITEM_B, CAT, "second body", 3)),
                i(item(
                    "55555555555555555555555555555555",
                    CAT,
                    "third body",
                    4,
                )),
            ],
        ),
        run(
            "rename an item and move it independently",
            starting(),
            vec![
                i(json!({"uid":ITEM_UID,"in":{CAT:field(false,3),OTHER:field(true,3)}})),
                i(json!({"uid":ITEM_UID,"title":field("renamed",4)})),
            ],
        ),
        run(
            "later stamp wins for the same field",
            starting(),
            vec![
                i(json!({"uid":ITEM_UID,"title":field("winner",10)})),
                i(json!({"uid":ITEM_UID,"title":field("earlier",9)})),
            ],
        ),
        run(
            "add to a deleted collection",
            starting(),
            vec![
                c(json!({"uid":CAT,"deleted":field(true,3)})),
                i(item(ITEM_B, CAT, "added after delete", 4)),
                c(json!({"uid":CAT,"order":field(2000,5)})),
            ],
        ),
        run(
            "new device joins and contributes its own copy",
            page(
                vec![category(CAT, "Ideas", 1)],
                vec![item(ITEM_UID, CAT, "already saved", 2)],
            ),
            vec![page(
                vec![category(OTHER, "Other", 4)],
                vec![item(ITEM_B, OTHER, "from new member", 5)],
            )],
        ),
    ]
}

fn extra_cases() -> Vec<Value> {
    let mut cases = vec![
        run(
            "same name and content, minimum canonical uid",
            page(
                vec![category(OTHER, " Ideas ", 1)],
                vec![item(ITEM_B, OTHER, "body", 2)],
            ),
            vec![
                i(item(ITEM_UID, CAT, "body", 4)),
                c(category(CAT, "ideas", 3)),
                i(item(ITEM_UID, CAT, "body", 4)),
            ],
        ),
        run(
            "two collection fields merge and the clock rejects a future timestamp",
            starting(),
            vec![
                c(json!({"uid":CAT,"name":{"v":"Future","t":FUTURE},"ignored":"added in v2"})),
                c(
                    json!({"uid":CAT,"color":field("#334455",9),"future_field":{"v":true,"t":FUTURE}}),
                ),
            ],
        ),
        run(
            "unknown fields, duplicate and withdrawal",
            starting(),
            vec![
                i(
                    json!({"uid":ITEM_UID,"withdrawn":field(true,6),"unknown_field":field("ignored",7)}),
                ),
                i(item(ITEM_UID, CAT, "body", 2)),
                i(json!({"uid":ITEM_UID,"withdrawn":field(true,6)})),
            ],
        ),
        run(
            "a later collection color revives it",
            starting(),
            vec![
                c(json!({"uid":CAT,"deleted":field(true,5)})),
                c(json!({"uid":CAT,"color":field("#334455",6)})),
            ],
        ),
    ];
    let source = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let mut renamed = category(CAT, "Work", 5);
    renamed["sources"] = json!({source:CAT});
    renamed["keys"] = json!(["work"]);
    let mut new_ideas = category(OTHER, "Ideas", 7);
    new_ideas["sources"] = json!({source:OTHER});
    new_ideas["keys"] = json!(["ideas"]);
    let mut side_by_side = renamed.clone();
    side_by_side["name"] = field("Ideas", 8);
    side_by_side["keys"] = json!([]);
    let mut side_other = new_ideas.clone();
    side_other["keys"] = json!([]);
    let mut joined_elsewhere = category(CAT, "Ideas", 8);
    joined_elsewhere["aliases"] = json!([OTHER]);
    joined_elsewhere["sources"] = json!({source:OTHER, "cccccccccccccccccccccccccccccccc":CAT});
    cases.extend([
        run(
            "rename before first group contact matches current name",
            page(vec![renamed.clone()], vec![]),
            vec![c(category(OTHER, "Work", 6))],
        ),
        run(
            "renamed Ideas and a new Ideas stay separate",
            page(vec![renamed, new_ideas], vec![]),
            vec![c(category("55555555555555555555555555555555", "Ideas", 9))],
        ),
        run(
            "ambiguous side by side collections stay separate",
            page(vec![side_by_side.clone(), side_other.clone()], vec![]),
            vec![c(category("55555555555555555555555555555555", "Ideas", 9))],
        ),
        run(
            "a received alias joins collections kept side by side",
            page(
                vec![side_by_side, side_other],
                vec![
                    item(ITEM_UID, CAT, "body", 10),
                    item(ITEM_B, OTHER, "third body", 11),
                    item("55555555555555555555555555555555", OTHER, "second body", 12),
                ],
            ),
            vec![c(joined_elsewhere)],
        ),
        run(
            "text saved again after an edit is an item of its own",
            starting(),
            vec![
                i(json!({"uid":ITEM_UID,"content":field(json!({"kind":"text","text":"edited"}),4)})),
                i(item(ITEM_B, CAT, "body", 5)),
            ],
        ),
        run(
            "items wait for a collection that joins a local one",
            page(vec![category(OTHER, "Ideas", 1)], vec![]),
            vec![
                i(item(ITEM_UID, CAT, "body", 4)),
                c(category(CAT, "ideas", 3)),
            ],
        ),
    ]);
    for seed in [17u32, 319, 8044] {
        let mut s = seed;
        let mut pages = Vec::new();
        for n in 3..9 {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let edit = match s % 4 {
                0 => deleted(ITEM_UID, n),
                1 => i(json!({"uid":ITEM_UID,"title":field(format!("title-{n}"),n)})),
                2 => i(json!({"uid":ITEM_UID,"favorite":field(true,n)})),
                _ => i(json!({"uid":ITEM_UID,"in":{OTHER:field(true,n)}})),
            };
            pages.insert(s as usize % (pages.len() + 1), edit);
        }
        cases.push(run(&format!("seed {seed}"), starting(), pages));
    }
    cases
}

macro_rules! offline_case {
    ($name:ident, $index:literal, $visible:literal, $history:literal) => {
        #[test]
        fn $name() {
            let input = &offline_cases()[$index]["expected"];
            assert_eq!(input["visible_item_count"], $visible);
            assert_eq!(input["history_item_count"], $history);
        }
    };
}

offline_case!(delete_on_one_device, 0, 0, 0);
offline_case!(delete_on_both_devices, 1, 0, 0);
offline_case!(later_edit_star_or_move_revives, 2, 1, 0);
offline_case!(edit_then_later_delete, 3, 0, 0);
offline_case!(added_independently_all_kept, 4, 3, 0);
offline_case!(rename_and_move_both_kept, 5, 1, 0);
offline_case!(latest_change_to_same_field_wins, 6, 1, 0);
offline_case!(
    concurrent_add_to_deleted_collection_goes_to_history,
    7,
    0,
    2
);
offline_case!(new_or_absent_member_merges_both_copies, 8, 2, 0);

#[test]
fn collection_merge_fixtures() {
    let mut cases: Vec<_> = offline_cases().into_iter().chain(extra_cases()).collect();
    cases.extend([
        run(
            "cloud off survives stale and legacy collection records",
            starting(),
            vec![
                c(json!({"uid": CAT, "cloud": field(false, 4)})),
                c(json!({"uid": CAT, "cloud": field(true, 3)})),
                c(json!({"uid": CAT, "order": field(1000, 5)})),
            ],
        ),
        run(
            "newer cloud on wins even when cloud off arrives later",
            starting(),
            vec![
                c(json!({"uid": CAT, "cloud": field(true, 5)})),
                c(json!({"uid": CAT, "cloud": field(false, 4)})),
            ],
        ),
    ]);
    assert_eq!(
        cases[9]["expected"]["collections"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(cases[9]["expected"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(cases[10]["expected"]["clock"]["counter"], 9);
    assert_eq!(cases[11]["expected"]["visible_item_count"], 0);
    assert_eq!(cases[13]["expected"]["collection_count"], 1);
    assert_eq!(cases[14]["expected"]["collection_count"], 2);
    assert_eq!(cases[15]["expected"]["collection_count"], 3);
    assert_eq!(cases[16]["expected"]["collection_count"], 1);
    assert_eq!(cases[16]["expected"]["visible_item_count"], 3);
    assert_eq!(cases[17]["expected"]["visible_item_count"], 2);
    assert_eq!(cases[18]["expected"]["visible_item_count"], 1);
    let fixture = json!({"v":1,"writer":"0000000000000001","cases":cases});
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/fixtures/collection_merge.json");
    if std::env::var_os("CLOUDWIND_UPDATE_COLLECTION_FIXTURES").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_string_pretty(&fixture).unwrap() + "\n").unwrap();
    } else {
        let checked_in: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(checked_in, fixture);
    }
}
