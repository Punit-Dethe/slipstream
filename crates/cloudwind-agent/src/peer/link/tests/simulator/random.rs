use super::*;
use rand::{rngs::StdRng, Rng, SeedableRng};

struct Expected {
    title: Option<String>,
    favorite: bool,
    collection: &'static str,
}

fn seed(seed: u64, steps: usize) {
    eprintln!("simulator seed {seed}, {steps} steps");
    let mut rng = StdRng::seed_from_u64(seed);
    let [a, b] = pair();
    let c = Node::new("Simulator C");
    b.pair(&c);
    a.pc().create_category("Inbox");
    a.pc().create_category("Filed");
    let nodes = [a, b, c];
    wait("random run initial collections", SYNC_LIMIT, || {
        nodes.iter().all(|node| {
            node.pc().category("Inbox").is_some() && node.pc().category("Filed").is_some()
        })
    });
    let mut trace = Vec::new();
    let mut owned: [Vec<(String, cloudwind_shelf_core::ItemId)>; 3] = Default::default();
    let mut expected = BTreeMap::new();
    let mut files = Vec::new();
    for step in 0..steps {
        let index = rng.gen_range(0..nodes.len());
        let operation = rng.gen_range(0..12);
        let node = &nodes[index];
        let pc = node.pc();
        let name = format!("seed {seed} item {step}");
        let action = match operation {
            0..=2 => {
                let item = pc.note("Inbox", &name);
                owned[index].push((name.clone(), item.id));
                expected.insert(
                    name.clone(),
                    Expected {
                        title: None,
                        favorite: false,
                        collection: "Inbox",
                    },
                );
                format!("pc {index} creates {name}")
            }
            3..=5 if !owned[index].is_empty() => {
                let nth = rng.gen_range(0..owned[index].len());
                let (text, id) = &owned[index][nth];
                let value = expected.get_mut(text).unwrap();
                match operation {
                    3 => {
                        let title = format!("title at {step}");
                        pc.store
                            .update_item(id, None, Some(Some(title.clone())))
                            .unwrap();
                        value.title = Some(title);
                        format!("pc {index} edits {text}")
                    }
                    4 => {
                        value.favorite = !value.favorite;
                        pc.store.set_favorite(id, value.favorite).unwrap();
                        format!("pc {index} toggles star on {text}")
                    }
                    _ if !value.favorite && step % 2 == 0 => {
                        pc.store.delete(id).unwrap();
                        expected.remove(text);
                        let (text, _) = owned[index].swap_remove(nth);
                        format!("pc {index} deletes {text}")
                    }
                    _ => {
                        value.collection = if value.collection == "Inbox" {
                            "Filed"
                        } else {
                            "Inbox"
                        };
                        pc.store
                            .set_category(id, pc.category(value.collection))
                            .unwrap();
                        format!("pc {index} moves {text} to {}", value.collection)
                    }
                }
            }
            6 => {
                let name = format!("seed-{seed}-{step}.bin");
                let bytes = file_bytes(rng.gen(), rng.gen_range(8_192..100_000));
                pc.file("Filed", &name, &bytes);
                files.push((name.clone(), bytes));
                format!("pc {index} files {name}")
            }
            7 => {
                // Multiple independent insertions of the same content should collapse.
                let text = "shared random copy";
                pc.note("Inbox", text);
                expected.entry(text.to_owned()).or_insert(Expected {
                    title: None,
                    favorite: false,
                    collection: "Inbox",
                });
                format!("pc {index} copies {text}")
            }
            8 | 9 => {
                let fault = match rng.gen_range(0..6) {
                    0 => Fault::Cut,
                    1 => Fault::BlackHole,
                    2 => Fault::Refuse,
                    3 => Fault::Delay(Duration::from_millis(9)),
                    4 => Fault::Throttle(384 * 1024),
                    _ => Fault::CutAfter(24 * 1024),
                };
                node.proxy.set(fault);
                format!("pc {index} endpoint {fault:?}")
            }
            10 => {
                node.proxy.set(Fault::Healthy);
                format!("pc {index} endpoint heals")
            }
            _ => {
                let millis = rng.gen_range(-180_000..=180_000);
                pc.store.set_library_clock_offset(millis).unwrap();
                format!("pc {index} clock {millis} ms")
            }
        };
        trace.push(action);
        thread::sleep(Duration::from_millis(rng.gen_range(3..=20)));
    }
    fault_all(&nodes, Fault::Healthy);
    let start = Instant::now();
    let mut matching_since = None;
    loop {
        let snapshots = nodes.each_ref().map(|node| snapshot(node.pc()));
        let matches = snapshots.iter().all(|(collections, visible)| {
            collections.len() == 2
                && visible.len() == expected.len() + files.len()
                && expected.iter().all(|(text, value)| {
                    visible
                        .iter()
                        .filter(|item| {
                            item.value == format!("text:{text}")
                                && item.title == value.title
                                && item.favorite == value.favorite
                                && item.collections == [value.collection]
                        })
                        .count()
                        == 1
                })
        }) && snapshots.windows(2).all(|pair| pair[0] == pair[1])
            && nodes.iter().all(|node| {
                files
                    .iter()
                    .all(|(name, bytes)| has_file(&node.pc().store, name, bytes))
            })
            && drained(&nodes);
        if matches {
            if matching_since.get_or_insert_with(Instant::now).elapsed()
                >= Duration::from_millis(100)
            {
                break;
            }
        } else {
            matching_since = None;
        }
        if start.elapsed() >= SYNC_LIMIT {
            for node in &nodes {
                eprintln!(
                    "{} has live library transfers: {}",
                    node.name,
                    !node.pc().library.transfers_idle()
                );
                for other in &nodes {
                    if !std::ptr::eq(node, other) {
                        eprintln!(
                            "{} from {} pending files {:?}, pending clips {}, queued outbox {}",
                            node.name,
                            other.name,
                            node.pc()
                                .store
                                .library_pending(other.pc().id(), "", 500)
                                .unwrap(),
                            node.pc().store.peer_pending(other.pc().id()).unwrap().len(),
                            node.pc()
                                .agent
                                .outbox
                                .has_pending_for(&format!("peer:{}", other.pc().id()))
                        );
                    }
                }
            }
            panic!("seed {seed} failed after {steps} steps\n{}\nfiles: {:?}\nvisible: {snapshots:#?}\npartials: {:?}",
                trace.join("\n"), files.iter().map(|(name, _)| name).collect::<Vec<_>>(),
                nodes.each_ref().map(|node| partials(node.dir.path())));
        }
        thread::sleep(Duration::from_millis(20));
    }
    eprintln!(
        "simulator seed {seed} healed in {} ms",
        start.elapsed().as_millis()
    );
    fault_all(&nodes, Fault::Cut);
    // Keep all proxy listeners alive until every sender has tried its final goodbye. On
    // Windows a dial to a closed loopback port can spend the entire connect timeout.
    thread::scope(|scope| {
        for node in &nodes {
            scope.spawn(|| node.pc().agent.manager.shutdown());
        }
    });
}

#[test]
fn seeded_default() {
    for n in [0, 17, 91, 199] {
        seed(n, 20);
    }
}

#[test]
#[ignore = "200 three-PC runs; CLOUDWIND_SIM_SEED and CLOUDWIND_SIM_STEPS replay one run"]
fn seeded_long_run() {
    let steps =
        std::env::var("CLOUDWIND_SIM_STEPS").map_or(24, |value| value.parse::<usize>().unwrap());
    if let Ok(value) = std::env::var("CLOUDWIND_SIM_SEED") {
        seed(value.parse().unwrap(), steps);
        return;
    }
    // Run every seed even when one fails, while retaining each panic's trace.
    let failures = thread::scope(|scope| {
        let run = |start| {
            (start..start + 100)
                .filter(|&n| {
                    let failed = std::panic::catch_unwind(|| seed(n, steps)).is_err();
                    if failed {
                        eprintln!("simulator run failed for seed {n}");
                    }
                    failed
                })
                .collect::<Vec<_>>()
        };
        [0, 100]
            .map(|start| scope.spawn(move || run(start)))
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(failures.is_empty(), "failed seeds: {failures:?}");
}
