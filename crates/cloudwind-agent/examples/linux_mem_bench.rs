//! Linux shelf memory and idle-wakeup benchmark harness.
//!
//! Seeds synthetic scratch libraries (0, 500, 5,000 items) through `SqliteStore`, launches the
//! real `cloudwind-app` binary against an isolated scratch profile (never `~/.config/cloudwind`),
//! toggles the shelf via the local loopback API, and records `/proc/<pid>/smaps_rollup`,
//! categorized `/proc/<pid>/smaps` attribution, thread counts, and 60 s per-thread idle wakeups
//! (`/proc/<pid>/task/*/status`).
//!
//! Run on Linux inside an X11 or Wayland session:
//! ```sh
//! cargo build --release -p cloudwind-agent --features shelf --bins
//! cargo run --release -p cloudwind-agent --features shelf --example linux_mem_bench -- \
//!     --session x11 --out /tmp/linux-mem-x11
//! ```

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("linux_mem_bench runs on Linux only");
}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    harness::main()
}

#[cfg(target_os = "linux")]
mod harness {
    use std::{
        collections::BTreeMap,
        fmt::Write as _,
        fs,
        io::{BufWriter, Read, Write},
        net::TcpStream,
        path::{Path, PathBuf},
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use anyhow::{bail, ensure, Context, Result};
    use clap::Parser;
    use cloudwind_shelf_core::{
        sqlite::SqliteStore, Category, CategoryId, ItemStore, Kind, Lane, NewItem, Origin, Payload,
        SourceApp,
    };

    #[derive(Parser)]
    #[command(about = "Measure Slipstream Linux shelf memory and closed-state idle wakeups")]
    struct Args {
        /// Session label recorded in outputs (e.g. x11 or wayland).
        #[arg(long, default_value = "x11")]
        session: String,
        /// Comma-separated library sizes to benchmark.
        #[arg(long, default_value = "0,500,5000")]
        items: String,
        /// Number of open/close cycles to run for the post-cycle closed sample.
        #[arg(long, default_value_t = 20)]
        cycles: usize,
        /// Output directory for CSV, Markdown summary, and smaps attribution reports.
        #[arg(long)]
        out: PathBuf,
        /// Scratch root for generated profiles (must not be inside $HOME/.config).
        #[arg(long)]
        scratch: Option<PathBuf>,
        /// Path to `cloudwind-app` binary (defaults to sibling of this example in target/release).
        #[arg(long)]
        exe: Option<PathBuf>,
        /// Path to `cloudwind` CLI binary (defaults to sibling of this example in target/release).
        #[arg(long)]
        init_exe: Option<PathBuf>,
        /// Base loopback port pair for scratch profiles, below the ports Linux hands out by itself.
        #[arg(long, default_value_t = 28700)]
        port_base: u16,
        /// Duration (seconds) of the settled closed-state idle wakeup measurement.
        #[arg(long, default_value_t = 60)]
        idle_watch_secs: u64,
        /// Keep scratch profiles after the run finishes.
        #[arg(long)]
        keep: bool,
    }

    #[derive(Default, Clone, Debug)]
    struct Rollup {
        rss_kib: u64,
        pss_kib: u64,
        shared_clean_kib: u64,
        shared_dirty_kib: u64,
        private_clean_kib: u64,
        private_dirty_kib: u64,
        anonymous_kib: u64,
        swap_kib: u64,
    }

    impl Rollup {
        fn private_res_kib(&self) -> u64 {
            self.private_clean_kib + self.private_dirty_kib
        }
    }

    #[derive(Default, Clone, Debug)]
    struct ProcStatus {
        threads: u64,
        vm_size_kib: u64,
        vm_rss_kib: u64,
        vm_data_kib: u64,
        vol_ctxt: u64,
        nonvol_ctxt: u64,
    }

    #[derive(Clone, Debug)]
    struct Sample {
        session: String,
        items: usize,
        state: String,
        rollup: Rollup,
        status: ProcStatus,
        heap_rss_kib: u64,
        heap_priv_dirty_kib: u64,
        anon_rss_kib: u64,
        anon_priv_dirty_kib: u64,
        shm_rss_kib: u64,
    }

    #[derive(Clone, Debug)]
    struct ThreadSwitches {
        tid: u32,
        name: String,
        vol: u64,
        nonvol: u64,
    }

    #[derive(Default, Clone, Debug)]
    struct Bucket {
        vmas: usize,
        size_kib: u64,
        rss_kib: u64,
        pss_kib: u64,
        priv_clean_kib: u64,
        priv_dirty_kib: u64,
        shared_clean_kib: u64,
        shared_dirty_kib: u64,
        anon_kib: u64,
    }

    #[derive(Clone, Debug)]
    struct Vma {
        addr: String,
        start: u64,
        end: u64,
        perms: String,
        path: String,
        size_kib: u64,
        rss_kib: u64,
        pss_kib: u64,
        priv_clean_kib: u64,
        priv_dirty_kib: u64,
        shared_clean_kib: u64,
        shared_dirty_kib: u64,
        anon_kib: u64,
    }

    struct SmapsSummary {
        buckets: BTreeMap<&'static str, Bucket>,
        by_path: BTreeMap<String, Bucket>,
        anon_vmas: Vec<Vma>,
    }

    pub(super) fn main() -> Result<()> {
        let args = Args::parse();
        let item_counts: Vec<usize> = args
            .items
            .split(',')
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().parse::<usize>())
            .collect::<std::result::Result<_, _>>()
            .context("invalid --items list")?;
        ensure!(!item_counts.is_empty(), "--items must list at least one count");

        let release_dir = std::env::current_exe()?
            .parent()
            .and_then(Path::parent)
            .context("could not resolve target/release directory")?
            .to_path_buf();
        let exe = args
            .exe
            .clone()
            .unwrap_or_else(|| release_dir.join("cloudwind-app"));
        let init_exe = args
            .init_exe
            .clone()
            .unwrap_or_else(|| release_dir.join("cloudwind"));
        ensure!(exe.is_file(), "cloudwind-app missing at {}", exe.display());
        ensure!(init_exe.is_file(), "cloudwind missing at {}", init_exe.display());

        let scratch = args.scratch.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!("slipstream-linux-mem-{}", std::process::id()))
        });
        if let Some(home) = std::env::var_os("HOME") {
            let real_cfg = PathBuf::from(home).join(".config");
            ensure!(
                !scratch.starts_with(&real_cfg),
                "refusing to use scratch inside {}",
                real_cfg.display()
            );
        }
        if scratch.exists() {
            fs::remove_dir_all(&scratch)?;
        }
        fs::create_dir_all(&scratch)?;
        fs::create_dir_all(&args.out)?;

        let media = scratch.join("shared-media");
        fs::create_dir_all(&media)?;

        let mut samples = Vec::new();
        let mut wakeups_csv = String::from(
            "session,items,window,secs,tid,name,vol_delta,nonvol_delta,total_delta\n",
        );
        let mut wakeup_notes = Vec::new();

        for (idx, &n) in item_counts.iter().enumerate() {
            let profile = scratch.join(format!("profile-{n}"));
            let state_dir = profile.join("state");
            let xdg_dir = profile.join("xdg");
            let receive_dir = profile.join("receive");
            fs::create_dir_all(&state_dir)?;
            fs::create_dir_all(&xdg_dir)?;
            fs::create_dir_all(&receive_dir)?;

            let seed_start = Instant::now();
            let lan_port = args.port_base + (idx as u16) * 2;
            let ui_port = lan_port + 1;
            let cfg_path = write_config(&init_exe, &profile, &receive_dir, lan_port, ui_port)?;
            let token = cfg_path.with_file_name("api-token");
            seed_store(&state_dir, &media, n)?;
            eprintln!(
                "[{}] seeded {n} items in {:.2} s",
                args.session,
                seed_start.elapsed().as_secs_f64()
            );

            let log_path = args.out.join(format!("agent-{}-{n}.log", args.session));
            let log_file = fs::File::create(&log_path)?;
            let log_err = log_file.try_clone()?;

            let mut child = Command::new(&exe)
                .arg("--config")
                .arg(&cfg_path)
                .env("XDG_CONFIG_HOME", &xdg_dir)
                .stdout(Stdio::from(log_file))
                .stderr(Stdio::from(log_err))
                .spawn()
                .with_context(|| format!("failed to launch {}", exe.display()))?;
            let pid = child.id();
            eprintln!("[{}] items={n} launched pid={pid} ui_port={ui_port}", args.session);

            let run_res = (|| -> Result<()> {
                wait_for_api(ui_port, Duration::from_secs(20), &mut child)?;
                // Let startup background work and the 2.5 s idle release settle cleanly.
                thread::sleep(Duration::from_secs(10));
                ensure_alive(&mut child, "never_opened")?;
                let s = record_sample(
                    pid,
                    &args.session,
                    n,
                    "never_opened",
                    if n == 500 || n == 0 {
                        Some(&args.out)
                    } else {
                        None
                    },
                )?;
                samples.push(s);

                // First open.
                toggle_shelf(ui_port, &token)?;
                thread::sleep(Duration::from_secs(3));
                ensure_alive(&mut child, "first_open")?;
                let s = record_sample(
                    pid,
                    &args.session,
                    n,
                    "first_open",
                    if n == 500 || n == 5000 {
                        Some(&args.out)
                    } else {
                        None
                    },
                )?;
                samples.push(s);

                // Hide -> sample 10 s after hide.
                toggle_shelf(ui_port, &token)?;
                thread::sleep(Duration::from_secs(10));
                ensure_alive(&mut child, "closed_10s")?;
                let s = record_sample(
                    pid,
                    &args.session,
                    n,
                    "closed_10s",
                    if n == 500 || n == 5000 {
                        Some(&args.out)
                    } else {
                        None
                    },
                )?;
                samples.push(s);

                // Wait another 50 s -> 60 s after hide (recording wakeups during 10..60 s too).
                let tasks_10s = read_task_switches(pid)?;
                thread::sleep(Duration::from_secs(50));
                ensure_alive(&mut child, "closed_60s")?;
                let tasks_60s = read_task_switches(pid)?;
                let s = record_sample(
                    pid,
                    &args.session,
                    n,
                    "closed_60s",
                    if n == 500 { Some(&args.out) } else { None },
                )?;
                samples.push(s);
                append_wakeup_deltas(
                    &mut wakeups_csv,
                    &mut wakeup_notes,
                    &args.session,
                    n,
                    "closed_10s_to_60s",
                    50,
                    &tasks_10s,
                    &tasks_60s,
                );

                // On the 500-item library, also wait past the 65 s post-hide settle and measure
                // a full 60 s settled idle-wakeup window with zero HTTP or input activity.
                if n == 500 && args.idle_watch_secs > 0 {
                    thread::sleep(Duration::from_secs(15));
                    ensure_alive(&mut child, "closed_75s")?;
                    let s = record_sample(pid, &args.session, n, "closed_75s", Some(&args.out))?;
                    samples.push(s);

                    let before = read_task_switches(pid)?;
                    thread::sleep(Duration::from_secs(args.idle_watch_secs));
                    ensure_alive(&mut child, "closed_settled_watch")?;
                    let after = read_task_switches(pid)?;
                    let label = format!("closed_settled_{}s", args.idle_watch_secs);
                    let s = record_sample(pid, &args.session, n, &label, None)?;
                    samples.push(s);
                    append_wakeup_deltas(
                        &mut wakeups_csv,
                        &mut wakeup_notes,
                        &args.session,
                        n,
                        "settled_closed_idle",
                        args.idle_watch_secs,
                        &before,
                        &after,
                    );
                }

                // 20 open/close cycles.
                for cycle in 0..args.cycles {
                    toggle_shelf(ui_port, &token)
                        .with_context(|| format!("open failed on cycle {}", cycle + 1))?;
                    thread::sleep(Duration::from_millis(350));
                    toggle_shelf(ui_port, &token)
                        .with_context(|| format!("hide failed on cycle {}", cycle + 1))?;
                    thread::sleep(Duration::from_millis(250));
                }
                thread::sleep(Duration::from_secs(10));
                ensure_alive(&mut child, "closed_after_20_cycles")?;
                let s = record_sample(
                    pid,
                    &args.session,
                    n,
                    "closed_after_20_cycles",
                    Some(&args.out),
                )?;
                samples.push(s);

                // Capture final status JSON for diagnostics (after all measurements are done).
                if let Ok(status_json) = http_request(ui_port, &token, "GET", "/api/status") {
                    let _ = fs::write(
                        args.out.join(format!("status-{}-{n}.json", args.session)),
                        status_json,
                    );
                }
                Ok(())
            })();

            stop_child(&mut child, pid);
            run_res?;
        }

        // Write samples.csv
        let mut csv = String::from(
            "session,items,state,rss_kib,pss_kib,priv_res_kib,priv_clean_kib,priv_dirty_kib,shared_clean_kib,shared_dirty_kib,anon_kib,swap_kib,threads,vm_size_kib,heap_rss_kib,heap_priv_dirty_kib,anon_vma_rss_kib,anon_vma_priv_dirty_kib,shm_rss_kib\n",
        );
        for s in &samples {
            let _ = writeln!(
                csv,
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                s.session,
                s.items,
                s.state,
                s.rollup.rss_kib,
                s.rollup.pss_kib,
                s.rollup.private_res_kib(),
                s.rollup.private_clean_kib,
                s.rollup.private_dirty_kib,
                s.rollup.shared_clean_kib,
                s.rollup.shared_dirty_kib,
                s.rollup.anonymous_kib,
                s.rollup.swap_kib,
                s.status.threads,
                s.status.vm_size_kib,
                s.heap_rss_kib,
                s.heap_priv_dirty_kib,
                s.anon_rss_kib,
                s.anon_priv_dirty_kib,
                s.shm_rss_kib,
            );
        }
        fs::write(args.out.join("samples.csv"), &csv)?;
        fs::write(args.out.join("wakeups.csv"), &wakeups_csv)?;

        // Write human-readable summary.md
        let mut md = String::new();
        let _ = writeln!(md, "# Linux memory benchmark ({})\n", args.session);
        let _ = writeln!(
            md,
            "| Items | State | Priv Res (MiB) | Priv Dirty (MiB) | Priv Clean (MiB) | PSS (MiB) | RSS (MiB) | Heap PD (MiB) | Anon PD (MiB) | SHM RSS (MiB) | Threads |"
        );
        let _ = writeln!(
            md,
            "| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
        );
        for s in &samples {
            let mib = |kib: u64| kib as f64 / 1024.0;
            let _ = writeln!(
                md,
                "| {} | {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {} |",
                s.items,
                s.state,
                mib(s.rollup.private_res_kib()),
                mib(s.rollup.private_dirty_kib),
                mib(s.rollup.private_clean_kib),
                mib(s.rollup.pss_kib),
                mib(s.rollup.rss_kib),
                mib(s.heap_priv_dirty_kib),
                mib(s.anon_priv_dirty_kib),
                mib(s.shm_rss_kib),
                s.status.threads,
            );
        }
        let _ = writeln!(md, "\n## Closed-state idle wakeups\n");
        for note in &wakeup_notes {
            let _ = writeln!(md, "{note}");
        }
        fs::write(args.out.join("summary.md"), &md)?;
        print!("{md}");

        if !args.keep {
            let _ = fs::remove_dir_all(&scratch);
        }
        Ok(())
    }

    fn record_sample(
        pid: u32,
        session: &str,
        items: usize,
        state: &str,
        dump_dir: Option<&Path>,
    ) -> Result<Sample> {
        let rollup = read_smaps_rollup(pid)?;
        let status = read_proc_status(pid)?;
        let smaps = read_smaps(pid)?;
        let heap = smaps.buckets.get("heap").cloned().unwrap_or_default();
        let mut anon_rss = 0;
        let mut anon_pd = 0;
        for key in ["anon_stack", "anon_large", "anon_small", "main_stack"] {
            if let Some(b) = smaps.buckets.get(key) {
                anon_rss += b.rss_kib;
                anon_pd += b.priv_dirty_kib;
            }
        }
        let shm_rss = smaps
            .buckets
            .get("memfd_shm")
            .map_or(0, |b| b.rss_kib);
        if let Some(dir) = dump_dir {
            let report = format_smaps_report(session, items, state, &rollup, &status, &smaps);
            fs::write(
                dir.join(format!("smaps-{session}-{items}-{state}.txt")),
                report,
            )?;
        }
        eprintln!(
            "[{session}] items={items} state={state}: priv_res={:.2} MiB (dirty={:.2}, clean={:.2}) pss={:.2} rss={:.2} heap_pd={:.2} anon_pd={:.2} shm={:.2} thr={}",
            rollup.private_res_kib() as f64 / 1024.0,
            rollup.private_dirty_kib as f64 / 1024.0,
            rollup.private_clean_kib as f64 / 1024.0,
            rollup.pss_kib as f64 / 1024.0,
            rollup.rss_kib as f64 / 1024.0,
            heap.priv_dirty_kib as f64 / 1024.0,
            anon_pd as f64 / 1024.0,
            shm_rss as f64 / 1024.0,
            status.threads,
        );
        Ok(Sample {
            session: session.to_owned(),
            items,
            state: state.to_owned(),
            rollup,
            status,
            heap_rss_kib: heap.rss_kib,
            heap_priv_dirty_kib: heap.priv_dirty_kib,
            anon_rss_kib: anon_rss,
            anon_priv_dirty_kib: anon_pd,
            shm_rss_kib: shm_rss,
        })
    }

    fn append_wakeup_deltas(
        csv: &mut String,
        notes: &mut Vec<String>,
        session: &str,
        items: usize,
        window: &str,
        secs: u64,
        before: &[ThreadSwitches],
        after: &[ThreadSwitches],
    ) {
        let before_map: BTreeMap<u32, &ThreadSwitches> = before.iter().map(|t| (t.tid, t)).collect();
        let mut total_vol = 0u64;
        let mut total_nonvol = 0u64;
        let mut rows = Vec::new();
        for t in after {
            let (b_vol, b_nonvol) = before_map
                .get(&t.tid)
                .map_or((0, 0), |b| (b.vol, b.nonvol));
            let dv = t.vol.saturating_sub(b_vol);
            let dn = t.nonvol.saturating_sub(b_nonvol);
            total_vol += dv;
            total_nonvol += dn;
            let _ = writeln!(
                csv,
                "{session},{items},{window},{secs},{},{},{dv},{dn},{}",
                t.tid,
                t.name,
                dv + dn
            );
            rows.push((dv + dn, dv, dn, t.tid, t.name.clone()));
        }
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        let mut block = format!(
            "### {session} / {items} items / {window} ({secs} s): total vol={total_vol}, nonvol={total_nonvol} ({:.2} ctx/s)\n",
            (total_vol + total_nonvol) as f64 / secs.max(1) as f64
        );
        let _ = writeln!(block, "| TID | Thread | Voluntary Δ | Nonvoluntary Δ |");
        let _ = writeln!(block, "| ---: | --- | ---: | ---: |");
        for (_, dv, dn, tid, name) in rows {
            let _ = writeln!(block, "| {tid} | `{name}` | {dv} | {dn} |");
        }
        notes.push(block);
    }

    fn read_smaps_rollup(pid: u32) -> Result<Rollup> {
        let text = fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
            .with_context(|| format!("read /proc/{pid}/smaps_rollup"))?;
        let mut r = Rollup::default();
        for line in text.lines() {
            if let Some((k, v)) = parse_kib_line(line) {
                match k {
                    "Rss" => r.rss_kib = v,
                    "Pss" => r.pss_kib = v,
                    "Shared_Clean" => r.shared_clean_kib = v,
                    "Shared_Dirty" => r.shared_dirty_kib = v,
                    "Private_Clean" => r.private_clean_kib = v,
                    "Private_Dirty" => r.private_dirty_kib = v,
                    "Anonymous" => r.anonymous_kib = v,
                    "Swap" => r.swap_kib = v,
                    _ => {}
                }
            }
        }
        Ok(r)
    }

    fn read_proc_status(pid: u32) -> Result<ProcStatus> {
        let text = fs::read_to_string(format!("/proc/{pid}/status"))
            .with_context(|| format!("read /proc/{pid}/status"))?;
        let mut s = ProcStatus::default();
        for line in text.lines() {
            let Some((k, rest)) = line.split_once(':') else {
                continue;
            };
            let first = rest.split_whitespace().next().unwrap_or("");
            let val = first.parse::<u64>().unwrap_or(0);
            match k.trim() {
                "Threads" => s.threads = val,
                "VmSize" => s.vm_size_kib = val,
                "VmRSS" => s.vm_rss_kib = val,
                "VmData" => s.vm_data_kib = val,
                "voluntary_ctxt_switches" => s.vol_ctxt = val,
                "nonvoluntary_ctxt_switches" => s.nonvol_ctxt = val,
                _ => {}
            }
        }
        Ok(s)
    }

    fn read_task_switches(pid: u32) -> Result<Vec<ThreadSwitches>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(format!("/proc/{pid}/task"))? {
            let Ok(entry) = entry else { continue };
            let Some(tid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(text) = fs::read_to_string(entry.path().join("status")) else {
                continue;
            };
            let mut name = String::new();
            let mut vol = 0u64;
            let mut nonvol = 0u64;
            for line in text.lines() {
                let Some((k, rest)) = line.split_once(':') else {
                    continue;
                };
                match k.trim() {
                    "Name" => name = rest.trim().to_owned(),
                    "voluntary_ctxt_switches" => {
                        vol = rest.trim().parse::<u64>().unwrap_or(0);
                    }
                    "nonvoluntary_ctxt_switches" => {
                        nonvol = rest.trim().parse::<u64>().unwrap_or(0);
                    }
                    _ => {}
                }
            }
            out.push(ThreadSwitches {
                tid,
                name,
                vol,
                nonvol,
            });
        }
        out.sort_by_key(|t| t.tid);
        Ok(out)
    }

    fn read_smaps(pid: u32) -> Result<SmapsSummary> {
        let text = fs::read_to_string(format!("/proc/{pid}/smaps"))
            .with_context(|| format!("read /proc/{pid}/smaps"))?;
        let mut vmas: Vec<Vma> = Vec::new();
        let mut current: Option<Vma> = None;

        for line in text.lines() {
            if let Some(vma) = parse_vma_header(line) {
                if let Some(prev) = current.replace(vma) {
                    vmas.push(prev);
                }
            } else if let Some(cur) = current.as_mut() {
                if let Some((k, v)) = parse_kib_line(line) {
                    match k {
                        "Size" => cur.size_kib = v,
                        "Rss" => cur.rss_kib = v,
                        "Pss" => cur.pss_kib = v,
                        "Private_Clean" => cur.priv_clean_kib = v,
                        "Private_Dirty" => cur.priv_dirty_kib = v,
                        "Shared_Clean" => cur.shared_clean_kib = v,
                        "Shared_Dirty" => cur.shared_dirty_kib = v,
                        "Anonymous" => cur.anon_kib = v,
                        _ => {}
                    }
                }
            }
        }
        if let Some(prev) = current {
            vmas.push(prev);
        }

        let mut buckets: BTreeMap<&'static str, Bucket> = BTreeMap::new();
        let mut by_path: BTreeMap<String, Bucket> = BTreeMap::new();
        let mut anon_vmas: Vec<Vma> = Vec::new();

        for i in 0..vmas.len() {
            let v = &vmas[i];
            let preceded_by_guard = i > 0
                && vmas[i - 1].end == v.start
                && vmas[i - 1].perms.starts_with("---")
                && vmas[i - 1].size_kib <= 64;
            let cat = categorize_vma(v, preceded_by_guard);
            add_to_bucket(buckets.entry(cat).or_default(), v);
            let key = if v.path.is_empty() {
                format!("<{cat}>")
            } else {
                v.path.clone()
            };
            add_to_bucket(by_path.entry(key).or_default(), v);
            if v.path.is_empty() && v.rss_kib > 0 {
                anon_vmas.push(v.clone());
            }
        }

        Ok(SmapsSummary {
            buckets,
            by_path,
            anon_vmas,
        })
    }

    fn categorize_vma(v: &Vma, preceded_by_guard: bool) -> &'static str {
        let p = v.path.as_str();
        if p == "[heap]" {
            return "heap";
        }
        if p == "[stack]" {
            return "main_stack";
        }
        if p.starts_with("[v") {
            return "vdso_vvar";
        }
        if p.starts_with("/memfd:") || p.starts_with("/dev/shm") || p.starts_with("SYSV") {
            return "memfd_shm";
        }
        if p.is_empty() {
            if preceded_by_guard && v.perms.starts_with("rw-") && v.size_kib <= 16384 {
                return "anon_stack";
            }
            if v.size_kib >= 1024 {
                return "anon_large";
            }
            return "anon_small";
        }
        if p.contains("/fonts/")
            || p.contains("fontconfig")
            || p.ends_with(".ttf")
            || p.ends_with(".otf")
            || p.ends_with(".ttc")
            || p.contains(".cache-")
        {
            return "fonts_fontconfig";
        }
        if p.ends_with("/cloudwind-app") || p.ends_with("/cloudwind") {
            return "exe_binary";
        }
        if p.contains(".so") {
            return "shared_libs";
        }
        if p.contains("shelf.db") || p.contains(".db-") {
            return "sqlite_files";
        }
        "other_files"
    }

    fn add_to_bucket(b: &mut Bucket, v: &Vma) {
        b.vmas += 1;
        b.size_kib += v.size_kib;
        b.rss_kib += v.rss_kib;
        b.pss_kib += v.pss_kib;
        b.priv_clean_kib += v.priv_clean_kib;
        b.priv_dirty_kib += v.priv_dirty_kib;
        b.shared_clean_kib += v.shared_clean_kib;
        b.shared_dirty_kib += v.shared_dirty_kib;
        b.anon_kib += v.anon_kib;
    }

    fn format_smaps_report(
        session: &str,
        items: usize,
        state: &str,
        rollup: &Rollup,
        status: &ProcStatus,
        smaps: &SmapsSummary,
    ) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "=== smaps attribution: {session} / {items} items / {state} ===");
        let _ = writeln!(
            out,
            "Rollup: RSS={} KiB ({:.2} MiB)  PSS={} KiB ({:.2} MiB)  Priv_Res={} KiB ({:.2} MiB)  Priv_Clean={} KiB  Priv_Dirty={} KiB  Anonymous={} KiB  Swap={} KiB  Threads={}",
            rollup.rss_kib,
            rollup.rss_kib as f64 / 1024.0,
            rollup.pss_kib,
            rollup.pss_kib as f64 / 1024.0,
            rollup.private_res_kib(),
            rollup.private_res_kib() as f64 / 1024.0,
            rollup.private_clean_kib,
            rollup.private_dirty_kib,
            rollup.anonymous_kib,
            rollup.swap_kib,
            status.threads,
        );
        let _ = writeln!(out, "\n--- By category (KiB) ---");
        let _ = writeln!(
            out,
            "{:<18} {:>5} {:>10} {:>8} {:>8} {:>10} {:>10} {:>8}",
            "Category", "VMAs", "Size", "RSS", "PSS", "PrivClean", "PrivDirty", "Anon"
        );
        for (cat, b) in &smaps.buckets {
            let _ = writeln!(
                out,
                "{:<18} {:>5} {:>10} {:>8} {:>8} {:>10} {:>10} {:>8}",
                cat,
                b.vmas,
                b.size_kib,
                b.rss_kib,
                b.pss_kib,
                b.priv_clean_kib,
                b.priv_dirty_kib,
                b.anon_kib
            );
        }

        let mut by_pd: Vec<_> = smaps.by_path.iter().collect();
        by_pd.sort_by(|a, b| b.1.priv_dirty_kib.cmp(&a.1.priv_dirty_kib));
        let _ = writeln!(out, "\n--- Top 25 mappings by Private_Dirty (KiB) ---");
        for (path, b) in by_pd.into_iter().take(25) {
            if b.priv_dirty_kib == 0 {
                break;
            }
            let _ = writeln!(
                out,
                "PD={:>6}  PC={:>6}  RSS={:>6}  PSS={:>6}  Size={:>8}  VMAs={:>3}  {}",
                b.priv_dirty_kib, b.priv_clean_kib, b.rss_kib, b.pss_kib, b.size_kib, b.vmas, path
            );
        }

        let mut by_pc: Vec<_> = smaps.by_path.iter().collect();
        by_pc.sort_by(|a, b| b.1.priv_clean_kib.cmp(&a.1.priv_clean_kib));
        let _ = writeln!(out, "\n--- Top 25 mappings by Private_Clean (KiB) ---");
        for (path, b) in by_pc.into_iter().take(25) {
            if b.priv_clean_kib == 0 {
                break;
            }
            let _ = writeln!(
                out,
                "PC={:>6}  PD={:>6}  RSS={:>6}  PSS={:>6}  Size={:>8}  VMAs={:>3}  {}",
                b.priv_clean_kib, b.priv_dirty_kib, b.rss_kib, b.pss_kib, b.size_kib, b.vmas, path
            );
        }

        let mut anon = smaps.anon_vmas.clone();
        anon.sort_by(|a, b| b.priv_dirty_kib.cmp(&a.priv_dirty_kib));
        let _ = writeln!(out, "\n--- Top 25 individual anonymous VMAs by Private_Dirty (KiB) ---");
        for v in anon.into_iter().take(25) {
            let _ = writeln!(
                out,
                "PD={:>6}  RSS={:>6}  Size={:>8}  {}  {}",
                v.priv_dirty_kib, v.rss_kib, v.size_kib, v.perms, v.addr
            );
        }
        out
    }

    fn parse_vma_header(line: &str) -> Option<Vma> {
        let mut parts = line.split_whitespace();
        let addr = parts.next()?;
        let (s, e) = addr.split_once('-')?;
        let start = u64::from_str_radix(s, 16).ok()?;
        let end = u64::from_str_radix(e, 16).ok()?;
        let perms = parts.next()?.to_owned();
        let _offset = parts.next()?;
        let _dev = parts.next()?;
        let _inode = parts.next()?;
        let path = parts.collect::<Vec<_>>().join(" ");
        Some(Vma {
            addr: addr.to_owned(),
            start,
            end,
            perms,
            path,
            size_kib: 0,
            rss_kib: 0,
            pss_kib: 0,
            priv_clean_kib: 0,
            priv_dirty_kib: 0,
            shared_clean_kib: 0,
            shared_dirty_kib: 0,
            anon_kib: 0,
        })
    }

    fn parse_kib_line(line: &str) -> Option<(&str, u64)> {
        let (k, rest) = line.split_once(':')?;
        let mut it = rest.split_whitespace();
        let n = it.next()?.parse::<u64>().ok()?;
        Some((k.trim(), n))
    }

    fn wait_for_api(port: u16, timeout: Duration, child: &mut Child) -> Result<()> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            ensure_alive(child, "startup")?;
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!("timed out waiting for local API on 127.0.0.1:{port}");
    }

    fn ensure_alive(child: &mut Child, phase: &str) -> Result<()> {
        if let Some(status) = child.try_wait()? {
            bail!("cloudwind-app exited early during {phase}: {status}");
        }
        Ok(())
    }

    fn toggle_shelf(port: u16, token: &Path) -> Result<()> {
        let resp = http_request(port, token, "POST", "/api/shelf/toggle")?;
        let first = resp.lines().next().unwrap_or("");
        ensure!(
            first.contains(" 204 ") || first.contains(" 200 "),
            "unexpected /api/shelf/toggle response: {first}"
        );
        Ok(())
    }

    fn http_request(port: u16, token: &Path, method: &str, path: &str) -> Result<String> {
        let token = fs::read_to_string(token)?;
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .with_context(|| format!("connect 127.0.0.1:{port}"))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Slipstream-Token: {token}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
        stream.write_all(req.as_bytes())?;
        let mut buf = String::new();
        stream.read_to_string(&mut buf)?;
        Ok(buf)
    }

    fn stop_child(child: &mut Child, pid: u32) {
        let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn write_config(
        init_exe: &Path,
        profile: &Path,
        receive_dir: &Path,
        lan_port: u16,
        ui_port: u16,
    ) -> Result<PathBuf> {
        let cfg = profile.join("config.json");
        let out = Command::new(init_exe)
            .arg("--config")
            .arg(&cfg)
            .arg("init")
            .output()?;
        ensure!(
            out.status.success(),
            "cloudwind init failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&cfg)?)?;
        json["device_name"] = "Slipstream Linux Bench".into();
        json["receive_dir"] = receive_dir.to_string_lossy().as_ref().into();
        json["lan_port"] = lan_port.into();
        json["ui_port"] = ui_port.into();
        json["shelf"] = serde_json::json!({
            "enabled": true,
            "hotkey": "Ctrl+Alt+Shift+F11",
            "hover_open_enabled": true,
            "clipboard_capture": false,
            "link_preview_opt_in": false,
            "keep_grain_out_of_all": false,
            "retention": {
                "clipboard_max_items": 6000,
                "clipboard_max_age_secs": 3153600000_u64,
                "clipboard_max_bytes": 100_000_000_000_u64,
                "preview_max_bytes": 2_000_000_000_u64
            }
        });
        fs::write(&cfg, serde_json::to_vec_pretty(&json)?)?;
        Ok(cfg)
    }

    fn write_png(path: &Path, width: u32, height: u32, seed: u32) -> Result<()> {
        let file = BufWriter::new(fs::File::create(path)?);
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let mut data = vec![0u8; (width * height * 4) as usize];
        let (r0, g0, b0) = ((seed * 37) % 256, (seed * 91) % 256, (seed * 53) % 256);
        for y in 0..height {
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                data[i] = ((r0 + x * 255 / width) % 256) as u8;
                data[i + 1] = ((g0 + y * 255 / height) % 256) as u8;
                data[i + 2] = ((b0 + (x ^ y) % 64) % 256) as u8;
                data[i + 3] = 255;
            }
        }
        writer.write_image_data(&data)?;
        Ok(())
    }

    const WORDS: &[&str] = &[
        "meeting", "notes", "draft", "release", "invoice", "design", "shelf", "budget", "client",
        "sprint", "review", "quarterly", "follow", "up", "address", "phone", "recipe", "travel",
        "booking", "reference", "the", "and", "with", "for", "from", "about", "plan", "idea",
    ];

    fn make_text(i: usize, words: usize) -> String {
        let mut s = String::with_capacity(words * 8);
        let mut x = i.wrapping_mul(2_654_435_761) | 1;
        for w in 0..words {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if w > 0 {
                s.push(if w % 14 == 0 { '\n' } else { ' ' });
            }
            s.push_str(WORDS[x % WORDS.len()]);
        }
        let _ = write!(s, " #{i}");
        s
    }

    fn seed_store(state_dir: &Path, media: &Path, n: usize) -> Result<()> {
        let store = SqliteStore::open_in_state_dir(state_dir)?;
        let categories = [
            ("work", "Work", "#3B82F6"),
            ("ideas", "Ideas", "#F59E0B"),
            ("design", "Design", "#10B981"),
        ];
        for (position, (id, name, color)) in categories.iter().enumerate() {
            store.upsert_category(Category {
                id: CategoryId((*id).into()),
                name: (*name).into(),
                position: position as u32,
                color: Some((*color).into()),
            })?;
        }
        if n == 0 {
            return Ok(());
        }
        let mut icons = Vec::new();
        for (index, app) in ["Editor", "Browser", "Terminal"].iter().enumerate() {
            let path = media.join(format!("icon-{index}.png"));
            if !path.exists() {
                write_png(&path, 32, 32, 900 + index as u32)?;
            }
            icons.push(SourceApp {
                name: (*app).into(),
                key: Some(format!("x11:{}", app.to_ascii_lowercase())),
                icon_png: Some(fs::read(&path)?.into()),
            });
        }
        const IMAGE_POOL: usize = 32;
        let mut originals = Vec::with_capacity(IMAGE_POOL);
        let mut thumbs = Vec::with_capacity(IMAGE_POOL);
        for slot in 0..IMAGE_POOL {
            let orig = media.join(format!("img-{slot:02}.png"));
            let thumb = media.join(format!("thumb-{slot:02}.png"));
            if !orig.exists() {
                write_png(&orig, 640, 400, slot as u32 + 1)?;
            }
            if !thumb.exists() {
                write_png(&thumb, 256, 160, slot as u32 + 1)?;
            }
            let size = fs::metadata(&orig)?.len();
            originals.push((orig, size));
            thumbs.push(thumb);
        }

        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        for i in (0..n).rev() {
            let created_at = now.saturating_sub(30 + i as u64 * 45);
            let origin = Origin::pc(Some(icons[i % icons.len()].clone()));
            let category = if i < 400 {
                None
            } else {
                Some(CategoryId(categories[i % categories.len()].0.into()))
            };
            if i % 20 == 7 {
                let mut origin = Origin::pc(None);
                origin.grain_dictation_id = Some(format!("3f2b9c1e-1b14-4ccd-8d6f-{i:012x}"));
                store.insert_grain_dictation(NewItem::from_text(
                    Lane::Clipboard,
                    make_text(i, 40),
                    origin,
                    created_at,
                ))?;
                continue;
            }
            let mut item = match i % 10 {
                0 | 5 => {
                    let slot = i % IMAGE_POOL;
                    let (ref original, size) = originals[slot];
                    NewItem {
                        kind: Kind::Image,
                        lane: Lane::Clipboard,
                        payload: Payload::File {
                            path: original.clone(),
                            name: format!("Screenshot {i}.png"),
                            size,
                            mime: "image/png".into(),
                            sha256: Some(format!("{i:064x}")),
                        },
                        origin,
                        created_at,
                        expires_at: None,
                        favorite: false,
                        category: None,
                        thumb: Some(thumbs[slot].clone()),
                        custom_title: None,
                        secret_kind: None,
                        secret_concealed: false,
                    }
                }
                1 | 6 => NewItem::from_text(
                    Lane::Clipboard,
                    format!("https://example.com/articles/{i}/{}", WORDS[i % WORDS.len()]),
                    origin,
                    created_at,
                ),
                3 => NewItem::from_text(
                    Lane::Clipboard,
                    format!("#{:06X}", (i * 2_654_435_761) & 0xFF_FFFF),
                    origin,
                    created_at,
                ),
                _ => {
                    let words = if i % 10 == 9 { 1200 } else { 8 + (i * 7) % 60 };
                    NewItem::from_text(Lane::Clipboard, make_text(i, words), origin, created_at)
                }
            };
            item.category = category;
            store.insert(item)?;
        }
        Ok(())
    }
}
