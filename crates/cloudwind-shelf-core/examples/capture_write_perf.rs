//! Release-mode SQLite ablation on disposable databases. See docs/perf/G-capture-preview.md.
use std::{fs, hint::black_box, path::Path, time::Instant};

use anyhow::Result;
use cloudwind_shelf_core::{
    execute_capture, sqlite::SqliteStore, CaptureInput, CaptureOutcome, CapturePolicy, Category,
    CategoryId, ItemStore, Lane, LibraryFilter, LibraryTab, NewItem, Origin, TypeFilter,
};
use rusqlite::Connection;

const BATCH: usize = 200;

fn capture_input(i: usize) -> CaptureInput {
    let text = match i % 10 {
        0 => format!(
            "A long note {i} {}",
            "benchmark paragraph with varied prose. ".repeat(360)
        ),
        1 | 2 => format!("https://example.com/reference/{i}/algorithm"),
        3 => format!("#{:06x}", i * 313 % 0x1000000),
        4 => format!(
            "pub fn example_{i}() {{\n    let answer = 42;\n    println!(\"{{answer}}\");\n}}"
        ),
        _ => format!("A short note about the capture workload, sample {i}."),
    };
    CaptureInput {
        sequence: i as u32,
        text: Some(text),
        ..Default::default()
    }
}

fn seed(path: &Path, dir: &Path, items: usize, category: &CategoryId) -> Result<()> {
    let store = SqliteStore::open(path, dir)?;
    store.upsert_category(Category {
        id: category.clone(),
        name: "Reference".into(),
        position: 0,
        color: None,
    })?;
    for i in 0..items {
        let mut item = NewItem::from_text(
            Lane::Clipboard,
            capture_input(i).text.unwrap(),
            Origin::pc(None),
            i as u64,
        );
        item.favorite = i % 90 == 0;
        item.category = (i < items.saturating_sub(400)).then(|| category.clone());
        store.insert(item)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let items = std::env::args()
        .nth(1)
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(5000);
    let runs = std::env::args()
        .nth(2)
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(7);
    let scratch = tempfile::tempdir()?;
    let template = scratch.path().join("template.db");
    let category = CategoryId("reference".into());
    seed(&template, scratch.path(), items, &category)?;
    let schema = Connection::open(&template)?;
    let mut scan = schema.prepare(
        "SELECT type, name FROM sqlite_schema WHERE tbl_name = 'items' AND type IN ('index', 'trigger')
         AND sql IS NOT NULL ORDER BY name",
    )?;
    let mut ablations = vec![("".to_owned(), "baseline".to_owned())];
    ablations.extend(
        scan.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?,
    );
    ablations.push(("no_fts".into(), "scan_instead_of_fts".into()));
    ablations.push(("legacy".into(), "legacy_lane_and_category".into()));
    if let Some(selected) = std::env::args().nth(3) {
        ablations.retain(|(_, name)| name == "baseline" || selected.split(',').any(|s| s == name));
    }
    let policy = CapturePolicy {
        enabled: true,
        ..Default::default()
    };
    let inputs: Vec<_> = (items..items + BATCH).map(capture_input).collect();
    let filters = [
        LibraryFilter::default(),
        LibraryFilter {
            kind: Some(TypeFilter::Link),
            ..Default::default()
        },
        LibraryFilter {
            tab: LibraryTab::Category(category),
            ..Default::default()
        },
        LibraryFilter {
            tab: LibraryTab::Favorites,
            ..Default::default()
        },
        LibraryFilter {
            search: "al".into(),
            ..Default::default()
        },
        LibraryFilter {
            search: "algorithm".into(),
            ..Default::default()
        },
    ];
    println!("items,run,variant,single_p50_us,single_p95_us,batch_ms,counts_us,history_us,typed_us,category_us,favorites_us,short_us,fts_us");
    for run in 0..runs {
        for (kind, name) in ablations
            .iter()
            .cycle()
            .skip(run * 7 % ablations.len())
            .take(ablations.len())
        {
            let dir = tempfile::tempdir_in(scratch.path())?;
            let path = dir.path().join("trial.db");
            fs::copy(&template, &path)?;
            let schema = Connection::open(&path)?;
            if kind == "no_fts" {
                schema.execute_batch("UPDATE meta SET value = '0' WHERE key = 'fts5'")?;
            }
            let store = SqliteStore::open(&path, dir.path())?;
            // Drop objects after startup so the production store cannot recreate them.
            match kind.as_str() {
                "" => {}
                "no_fts" => schema.execute_batch("DROP TRIGGER items_fts_ai")?,
                "legacy" => schema.execute_batch(
                    "DROP INDEX IF EXISTS items_lane; DROP INDEX IF EXISTS items_category",
                )?,
                _ => schema
                    .execute_batch(&format!("DROP {kind} \"{}\"", name.replace('"', "\"\"")))?,
            }
            schema.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
            drop(schema);
            let mut times = Vec::with_capacity(BATCH);
            let start = Instant::now();
            for input in &inputs {
                let single = Instant::now();
                let outcome =
                    execute_capture(&store, &store, input, &policy, u64::from(input.sequence))?;
                times.push(single.elapsed().as_secs_f64() * 1e6);
                assert!(
                    matches!(outcome, CaptureOutcome::Stored(items) if items.len() == 1 && items[0].inserted)
                );
            }
            let batch = start.elapsed().as_secs_f64() * 1e3;
            times.sort_unstable_by(f64::total_cmp);
            store.release_memory();
            let read = Instant::now();
            black_box(store.try_counts_snapshot()?);
            let counts = read.elapsed().as_secs_f64() * 1e6;
            print!(
                "{items},{run},{name},{:.2},{:.2},{batch:.3},{counts:.2}",
                times[BATCH / 2],
                times[BATCH * 95 / 100 - 1]
            );
            for filter in &filters {
                store.release_memory();
                let read = Instant::now();
                black_box(store.try_list_cards_page(filter, 24, 0, &[])?);
                print!(",{:.2}", read.elapsed().as_secs_f64() * 1e6);
            }
            println!();
        }
    }
    Ok(())
}
