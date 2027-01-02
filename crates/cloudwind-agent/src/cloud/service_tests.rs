use std::{io::Cursor, time::Instant};

use serde_json::{json, Value};

use super::*;
use crate::cloud::{
    fake::{Fake, Fault},
    Upload,
};

#[derive(Clone)]
struct FakeLogin {
    store: Fake,
    account: Arc<Mutex<Account>>,
    stops: Arc<Mutex<Vec<Shutdown>>>,
    scope: Arc<Mutex<String>>,
}

impl FakeLogin {
    fn new(account: Account) -> Self {
        Self {
            store: Fake::default(),
            account: Arc::new(Mutex::new(account)),
            stops: Arc::default(),
            scope: Arc::new(Mutex::new("fake-account".into())),
        }
    }
}

impl Login for FakeLogin {
    type Store = Fake;

    fn state(&self) -> SignInState {
        match *self.account.lock().unwrap() {
            Account::SignedIn => SignInState::SignedIn {
                email: "test@example.invalid".into(),
            },
            Account::SignInAgain => SignInState::NeedsSignInAgain,
            Account::WaitingForBrowser => SignInState::WaitingForBrowser,
            _ => SignInState::SignedOut,
        }
    }

    fn start(&self, done: SignInDone) -> io::Result<()> {
        *self.account.lock().unwrap() = Account::SignedIn;
        thread::spawn(move || done(&Ok(())));
        Ok(())
    }

    fn cancel(&self) {}

    fn sign_out(&self) -> io::Result<()> {
        *self.account.lock().unwrap() = Account::SignedOut;
        Ok(())
    }

    fn sign_in_again(&self) {
        *self.account.lock().unwrap() = Account::SignInAgain;
    }

    fn scope(&self) -> io::Result<String> {
        if matches!(self.state(), SignInState::SignedIn { .. }) {
            Ok(self.scope.lock().unwrap().clone())
        } else {
            Err(io::ErrorKind::NotConnected.into())
        }
    }

    fn connect(&self, _: Arc<SqliteStore>) -> io::Result<(Fake, Shutdown)> {
        let stop = Shutdown::default();
        self.stops.lock().unwrap().push(stop.clone());
        Ok((self.store.clone(), stop))
    }

    fn delete_backup(store: &Fake) -> io::Result<()> {
        for object in store.list(BACKUP_PREFIX)? {
            store.delete(&object?.key)?;
        }
        Ok(())
    }
}

fn local_group_device(
    url: &url::Url,
    auth: FakeLogin,
) -> (
    tempfile::TempDir,
    Arc<Runtime>,
    Arc<Service<FakeLogin>>,
    Arc<crate::peer::PeerManager>,
) {
    let (dir, runtime, mut service) = setup(Some(auth));
    let identity = crate::lan::load_or_create_identity(dir.path()).unwrap();
    Arc::get_mut(&mut service).unwrap().device = identity.fingerprint.clone();
    service.hub_url.set(url.clone()).unwrap();
    let peers = crate::peer::PeerManager::new(
        dir.path(),
        &identity,
        "Test computer".into(),
        49731,
        Default::default(),
        Arc::new(crate::peer::NoopFeed),
        false,
        Box::new(Vec::new),
    )
    .unwrap();
    let weak = Arc::downgrade(&service);
    peers.set_changed_hook(move || {
        if let Some(service) = weak.upgrade() {
            service.reconcile();
        }
    });
    let weak = Arc::downgrade(&service);
    peers.set_cloud_hooks(
        move || {
            if let Some(service) = weak.upgrade() {
                service.rotate_hub();
            }
        },
        || {},
    );
    assert!(runtime.peers.set(peers.clone()).is_ok());
    service.reconcile();
    (dir, runtime, service, peers)
}

#[test]
fn signed_out_groups_converge_keep_their_key_at_sign_in_and_send_no_library_to_signed_out_devices()
{
    let server = hub::tests::FakeHub::start();
    let auth = FakeLogin::new(Account::SignedOut);
    let (_a_dir, _a_rt, a, a_peers) = local_group_device(&server.url, auth.clone());
    let (_b_dir, _b_rt, b, b_peers) =
        local_group_device(&server.url, FakeLogin::new(Account::SignedOut));
    let (_c_dir, _c_rt, c, c_peers) =
        local_group_device(&server.url, FakeLogin::new(Account::SignedOut));
    let join = |ours: &Arc<crate::peer::PeerManager>, theirs: &Arc<crate::peer::PeerManager>| {
        ours.members
            .join_computer(
                &theirs.members.own(),
                &theirs.members.list(),
                std::net::Ipv4Addr::LOCALHOST,
                49731,
            )
            .unwrap();
        ours.membership_changed(None).unwrap();
    };
    let share = |ours: &Service<FakeLogin>,
                 ours_peers: &Arc<crate::peer::PeerManager>,
                 theirs: &Service<FakeLogin>,
                 theirs_peers: &Arc<crate::peer::PeerManager>| {
        ours_peers
            .members
            .merge(&theirs.device, &theirs_peers.members.list())
            .unwrap();
        ours_peers
            .members
            .merge_accounts(theirs_peers.members.accounts())
            .unwrap();
        ours_peers
            .members
            .accept_hub(&theirs.device, theirs_peers.members.hub_for(&ours.device))
            .unwrap();
        ours_peers.membership_changed(None).unwrap();
    };

    join(&a_peers, &b_peers);
    join(&b_peers, &a_peers);
    let first = a_peers.members.hub_name().unwrap();
    let second = b_peers.members.hub_name().unwrap();
    assert_ne!(first, second);
    let winning = first.max(second);
    share(&a, &a_peers, &b, &b_peers);
    share(&b, &b_peers, &a, &a_peers);
    wait_for(|| a.hub_online(&b.device) && b.hub_online(&a.device));

    join(&a_peers, &c_peers);
    join(&c_peers, &a_peers);
    share(&a, &a_peers, &c, &c_peers);
    share(&b, &b_peers, &a, &a_peers);
    share(&c, &c_peers, &a, &a_peers);
    share(&a, &a_peers, &b, &b_peers);
    share(&c, &c_peers, &a, &a_peers);
    share(&b, &b_peers, &a, &a_peers);
    wait_for(|| a.hub_online(&c.device) && c.hub_online(&b.device));
    let final_key = a_peers.members.hub_name().unwrap();
    assert!(final_key >= winning);
    assert_eq!(b_peers.members.hub_name().as_ref(), Some(&final_key));
    assert_eq!(c_peers.members.hub_name().as_ref(), Some(&final_key));

    let room_key = a_peers.members.hub_for(&a.device).unwrap().open().unwrap();
    let room = hub::Room::new(&room_key, &a.device);
    let names = [a.device.as_str(), b.device.as_str(), c.device.as_str()];
    let only_members = || {
        assert!(!server.frames().is_empty());
        for frame in server.frames() {
            let frame: Value = serde_json::from_str(&frame).unwrap();
            let Some(plain) = names.iter().find_map(|id| {
                room.open(
                    &room.address_of(id),
                    frame["to"].as_str(),
                    frame["b"].as_str().unwrap(),
                )
            }) else {
                continue; // Simultaneous first keys can leave earlier frames in a room that lost.
            };
            let note: Value = serde_json::from_slice(&plain).unwrap();
            assert_eq!(note["k"], "members");
            assert!(
                note.get("items").is_none()
                    && note.get("collections").is_none()
                    && note.get("keys").is_none()
            );
        }
    };

    let category = super::super::tests::cat(&a.shelf, "Paired-only collection");
    super::super::tests::note(&a.shelf, &category, "Paired-only text");
    wait_for(|| !server.frames().is_empty());
    only_members();
    let connections = server.connects();
    a.action(Action::SignIn).unwrap();
    let path = format!("{}{final_key}.json", hub::KEY_PREFIX);
    wait_for(|| auth.store.keys().contains(&path));
    assert_eq!(server.connects(), connections);
    only_members();
    a.action(Action::SignOut).unwrap();
    wait_for(|| a.snapshot().account == Account::SignedOut);
    assert_eq!(a_peers.members.hub_name().as_ref(), Some(&final_key));
    assert_eq!(server.connects(), connections);

    c.hub.get().unwrap().socket().stop();
    wait_for(|| !a.hub_online(&c.device));
    a_peers.remove_member(&c.device).unwrap();
    let rotated = a_peers.members.hub_name().unwrap();
    assert!(rotated.starts_with("00000002-") && rotated > final_key);
    assert!(a_peers.members.hub_for(&c.device).is_none());
    share(&b, &b_peers, &a, &a_peers);
    wait_for(|| a.hub_online(&b.device) && b.hub_online(&a.device));
    join(&a_peers, &c_peers);
    join(&c_peers, &a_peers);
    share(&c, &c_peers, &a, &a_peers);
    assert_eq!(c_peers.members.hub_name().as_ref(), Some(&rotated));

    for (service, peers) in [(&a, &a_peers), (&b, &b_peers), (&c, &c_peers)] {
        service.shutdown();
        peers.shutdown();
    }
}

#[test]
fn first_sign_in_to_a_conflicting_group_account_waits_for_the_switch_warning() {
    let server = hub::tests::FakeHub::start();
    let group_auth = FakeLogin::new(Account::SignedIn);
    *group_auth.scope.lock().unwrap() = "group account".into();
    let local_auth = FakeLogin::new(Account::SignedOut);
    let (_group_dir, _group_rt, group, group_peers) = local_group_device(&server.url, group_auth);
    let (_local_dir, _local_rt, local, local_peers) =
        local_group_device(&server.url, local_auth.clone());
    local_peers
        .members
        .join_computer(
            &group_peers.members.own(),
            &group_peers.members.list(),
            std::net::Ipv4Addr::LOCALHOST,
            49731,
        )
        .unwrap();
    local_peers
        .members
        .merge_accounts(group_peers.members.accounts())
        .unwrap();
    local_peers.membership_changed(None).unwrap();
    local.action(Action::SignIn).unwrap();
    wait_for(|| {
        local
            .snapshot()
            .switch
            .is_some_and(|warning| warning.group_conflict)
    });
    assert!(local_auth.store.keys().is_empty());
    assert!(local_peers.members.own_account().is_none());
    local.action(Action::CancelSwitch).unwrap();
    assert_eq!(local.snapshot().account, Account::SignedOut);
    assert!(local_peers
        .members
        .get(&group.device)
        .is_some_and(|member| member.live()));
    local.shutdown();
    group.shutdown();
    local_peers.shutdown();
    group_peers.shutdown();
}

struct NoLan;

impl LanFiles for NoLan {
    fn fetch(&self, _: &LibraryPending, _: &dyn Fn() -> bool) -> io::Result<bool> {
        Ok(false)
    }
}

fn setup(auth: Option<FakeLogin>) -> (tempfile::TempDir, Arc<Runtime>, Arc<Service<FakeLogin>>) {
    let dir = tempfile::tempdir().unwrap();
    let rt = Arc::new(Runtime::new(
        None,
        dir.path().join("received"),
        3600,
        0,
        0,
        String::new(),
        None,
        String::new(),
    ));
    let shelf = Arc::new(
        SqliteStore::open_in_state_dir(dir.path())
            .unwrap()
            .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default())),
    );
    let clock = auth
        .as_ref()
        .map(|auth| auth.store.clone())
        .unwrap_or_default();
    clock.advance(1_000);
    let service = Service::new(
        &rt,
        shelf,
        "computer".into(),
        auth,
        Arc::new(NoLan),
        move || clock.now(),
    )
    .unwrap();
    (dir, rt, service)
}

#[track_caller]
fn wait_for(mut condition: impl FnMut() -> bool) {
    // Only a failing test waits this long; a busy machine needs the room.
    let until = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(
            Instant::now() < until,
            "cloud worker did not reach the expected state"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn deadlines_back_off_and_only_explicit_sync_flushes() {
    let mut schedule = Schedule::default();
    assert_eq!(schedule.tick(30, 60, 0), None);
    assert_eq!(schedule.tick(60, 60, 0), Some(false));
    for (failure, delay) in [5, 10, 20, 40, 80, 160, 320, 640, 900, 900]
        .into_iter()
        .enumerate()
    {
        let now = 120 + 1000 * failure as i64;
        schedule.fail(now, false);
        assert_eq!(schedule.deadline(now), now + delay);
        assert_eq!(schedule.tick(now + delay - 1, now, FILES), None);
    }
    schedule.fail(20_000, true);
    assert_eq!(schedule.deadline(20_000), 20_060);
    assert_eq!(schedule.tick(99, 100, RESET), Some(false));
    assert_eq!(schedule.tick(100, 200, RESET | FLUSH), Some(true));
    assert_eq!(schedule.tick(101, 200, FILES), Some(false));
    assert_eq!(schedule.tick(102, 200, 0), None);
}

#[test]
fn idle_and_signed_out_do_no_cloud_work() {
    let auth = FakeLogin::new(Account::SignedOut);
    let (_dir, rt, service) = setup(Some(auth.clone()));
    service.reconcile();
    assert!(service.state.lock().unwrap().job.is_none());
    assert!(auth.stops.lock().unwrap().is_empty());
    assert!(Arc::ptr_eq(
        rt.item_files.read().unwrap().as_ref().unwrap(),
        &service.lan_only
    ));

    service.action(Action::SignIn).unwrap();
    wait_for(|| service.snapshot().activity == Activity::UpToDate);
    assert_eq!(auth.stops.lock().unwrap().len(), 1);
    let before = auth.store.operations();
    service.wake(false);
    assert_eq!(auth.store.operations(), before);
    auth.store.advance(4);
    service.wake(false);
    assert_eq!(auth.store.operations(), before);
    auth.store.advance(1);
    service.wake(false);
    wait_for(|| service.snapshot().last_sync == Some(1005));

    service.action(Action::SignOut).unwrap();
    wait_for(|| service.state.lock().unwrap().job.is_none());
    assert!(Arc::ptr_eq(
        rt.item_files.read().unwrap().as_ref().unwrap(),
        &service.lan_only
    ));
    let before = auth.store.operations();
    auth.store.advance(900);
    service.wake(true);
    assert_eq!(auth.store.operations(), before);
    assert_eq!(service.snapshot().account, Account::SignedOut);

    let (_dir, _rt, service) = setup(None);
    service.reconcile();
    assert_eq!(service.snapshot().account, Account::NotAvailable);
    assert!(service.state.lock().unwrap().job.is_none());
}

#[test]
fn network_failure_waits_and_resume_resets_backoff() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, _rt, service) = setup(Some(auth.clone()));
    auth.store.fault(1, Fault::NetworkDown);
    service.reconcile();
    wait_for(|| service.snapshot().activity == Activity::Offline);
    let before = auth.store.operations();
    auth.store.advance(4);
    service.wake(false);
    assert_eq!(auth.store.operations(), before);
    service.wake(true);
    wait_for(|| service.snapshot().activity == Activity::UpToDate);

    let started = Instant::now();
    service.shutdown();
    wait_for(|| service.state.lock().unwrap().job.is_none());
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn sync_now_still_flushes_pending_edits_after_a_network_failure() {
    use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin};

    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, _rt, service) = setup(Some(auth.clone()));
    service.shelf.library_set_device(&"a".repeat(64)).unwrap();
    service.reconcile();
    wait_for(|| service.snapshot().activity == Activity::UpToDate);
    let category = service
        .shelf
        .sync_create_category("shared", "Shared", None)
        .unwrap()
        .category
        .id;
    service
        .shelf
        .insert_with_status(
            NewItem::from_text(Lane::Clipboard, "save now", Origin::pc(None), 1000)
                .in_category(Some(category)),
            false,
        )
        .unwrap();
    wait_for(|| service.snapshot().waiting == 1);
    auth.store.fault(1, Fault::NetworkDown);
    service.action(Action::SyncNow).unwrap();
    wait_for(|| service.snapshot().activity == Activity::Offline);
    auth.store.advance(5);
    service.wake(false);
    wait_for(|| service.snapshot().backed_up == 1);
    service.shutdown();
    wait_for(|| service.state.lock().unwrap().job.is_none());
}

#[test]
fn an_unreadable_backup_is_reported_while_other_edits_are_waiting() {
    use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin};

    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, _rt, service) = setup(Some(auth.clone()));
    service.shelf.library_set_device(&"a".repeat(64)).unwrap();
    let key = crate::cloud::wire::StateKey::path(&"b".repeat(32), 4, &"c".repeat(32));
    auth.store
        .put(
            &key,
            Upload {
                bytes: 3,
                reader: &mut Cursor::new(b"bad"),
            },
        )
        .unwrap();
    let category = service
        .shelf
        .sync_create_category("shared", "Shared", None)
        .unwrap()
        .category
        .id;
    service
        .shelf
        .insert_with_status(
            NewItem::from_text(Lane::Clipboard, "new note", Origin::pc(None), 1000)
                .in_category(Some(category)),
            false,
        )
        .unwrap();
    service.reconcile();
    wait_for(|| service.snapshot().waiting == 1);
    assert_eq!(service.snapshot().activity, Activity::Error);
    service.shutdown();
    wait_for(|| service.state.lock().unwrap().job.is_none());
}

#[test]
fn delete_failure_stays_pending_across_restart_and_retries_only_this_namespace() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, rt, service) = setup(Some(auth.clone()));
    for key in [
        "slipstream/v1/blob/one",
        "slipstream/v1/blob/two",
        "unrelated",
    ] {
        auth.store
            .put(
                key,
                Upload {
                    bytes: 1,
                    reader: &mut Cursor::new(b"x"),
                },
            )
            .unwrap();
    }
    auth.store.fault(3, Fault::NetworkDown);
    service.action(Action::DeleteBackup).unwrap();
    wait_for(|| service.snapshot().activity == Activity::DeleteFailed);
    assert!(service.snapshot().deletion_pending);
    assert_eq!(service.snapshot().account, Account::SignedIn);
    assert_eq!(
        service.snapshot().message,
        Some("Offline. Reconnect and retry backup deletion.")
    );
    assert_eq!(auth.store.keys(), ["slipstream/v1/blob/two", "unrelated"]);

    let resumed = Service::new(
        &rt,
        service.shelf.clone(),
        "computer".into(),
        Some(auth.clone()),
        Arc::new(NoLan),
        unix_time,
    )
    .unwrap();
    assert!(resumed.snapshot().deletion_pending);
    resumed.reconcile();
    wait_for(|| {
        resumed.snapshot().account == Account::SignedOut && !resumed.snapshot().deletion_pending
    });
    assert_eq!(auth.store.keys(), ["unrelated"]);
}

#[test]
fn signing_out_gives_up_a_deletion_that_cannot_finish() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, _rt, service) = setup(Some(auth.clone()));
    let key = "slipstream/v1/blob/one";
    auth.store
        .put(
            key,
            Upload {
                bytes: 1,
                reader: &mut Cursor::new(b"x"),
            },
        )
        .unwrap();
    auth.store.fault(1, Fault::NetworkDown);
    service.action(Action::DeleteBackup).unwrap();
    wait_for(|| service.snapshot().activity == Activity::DeleteFailed);
    wait_for(|| service.action(Action::SignOut).is_ok());
    assert!(!service.snapshot().deletion_pending);
    assert_eq!(service.snapshot().account, Account::SignedOut);
    assert_eq!(auth.store.keys(), [key]);
}

#[test]
fn delete_only_preserves_the_sign_in_and_pauses_until_backup_is_enabled() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, _rt, service) = setup(Some(auth.clone()));
    let key = "slipstream/v1/blob/one";
    auth.store
        .put(
            key,
            Upload {
                bytes: 1,
                reader: &mut Cursor::new(b"x"),
            },
        )
        .unwrap();
    service.action(Action::DeleteBackupOnly).unwrap();
    wait_for(|| !service.snapshot().deletion_pending);
    assert_eq!(service.snapshot().account, Account::SignedIn);
    assert!(!service.snapshot().enabled);
    assert!(auth.store.keys().is_empty());
    assert!(service.action(Action::SyncNow).is_err());
    service
        .action(Action::SetEnabled { enabled: true })
        .unwrap();
    assert!(service.snapshot().enabled);
}

#[test]
fn completed_deletion_after_a_restart_does_not_require_a_new_google_sign_in() {
    let auth = FakeLogin::new(Account::SignedOut);
    let (_dir, _rt, service) = setup(Some(auth));
    {
        let mut state = service.state.lock().unwrap();
        let mut prefs = state.prefs.clone();
        prefs.deleting = Some("fake-account".into());
        prefs.deletion_complete = true;
        prefs.enabled = false;
        service.save(&mut state, prefs).unwrap();
    }
    service.reconcile();
    assert!(!service.snapshot().deletion_pending);
    assert_eq!(service.snapshot().account, Account::SignedOut);
}

#[test]
fn local_database_errors_keep_their_cause_out_of_the_user_message() {
    let failure = anyhow::Error::from(cloudwind_shelf_core::ShelfError::Other(anyhow::anyhow!(
        "query returned no rows"
    )));
    assert!(backup_error_detail(&failure).contains("query returned no rows"));
    assert_eq!(
        backup_problem(&failure, false),
        "Couldn't read or save backup data on this computer. Try Sync now."
    );
}

#[test]
fn local_api_round_trips_limits_and_account() {
    use std::net::TcpListener;

    let auth = FakeLogin::new(Account::SignedOut);
    let (_dir, _rt, service) = setup(Some(auth));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/api/cloud-backup", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        use std::io::{BufRead, BufReader, Read};
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(&mut stream);
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            let method = line.split_ascii_whitespace().next().unwrap().to_owned();
            let mut len = 0;
            loop {
                line.clear();
                input.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            input.read_exact(&mut body).unwrap();
            handle_service(&mut stream, Some(&service), &method, &body);
        }
    });
    let response: Value = ureq::post(&endpoint)
        .send_json(json!({
            "action":"set_limits", "file_bytes":12, "total_bytes":42, "reserve_bytes":19
        }))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(response["account"], "signed_out");
    assert_eq!(response["limits"]["file_bytes"], 12);
    let response: Value = ureq::get(&endpoint).call().unwrap().into_json().unwrap();
    assert_eq!(response["limits"]["total_bytes"], 42);
    assert_eq!(response["limits"]["reserve_bytes"], 19);
    worker.join().unwrap();
}

#[test]
fn lan_route_without_peers_returns_immediately() {
    let (_dir, rt, service) = setup(None);
    let library =
        Arc::new(LibrarySync::new(service.shelf.clone(), &"a".repeat(64), |_| Some(1024)).unwrap());
    let lan = Lan {
        runtime: Arc::downgrade(&rt),
        library,
    };
    let item = LibraryPending {
        uid: "item".into(),
        sha256: "a".repeat(64),
        size: 10,
        kind: "file".into(),
        name: None,
    };
    let start = Instant::now();
    for _ in 0..100 {
        assert!(!lan
            .fetch(&item, &|| panic!(
                "started a transfer without a connected device"
            ))
            .unwrap());
    }
    assert!(start.elapsed() < Duration::from_millis(100));
}

#[test]
fn revocation_stops_cloud_and_restores_lan_only_files() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, rt, service) = setup(Some(auth.clone()));
    service.reconcile();
    wait_for(|| service.snapshot().activity == Activity::UpToDate);
    auth.store.fault(1, Fault::NotConnected);
    service.action(Action::SyncNow).unwrap();
    wait_for(|| service.state.lock().unwrap().job.is_none());
    assert_eq!(service.snapshot().account, Account::SignInAgain);
    assert!(Arc::ptr_eq(
        rt.item_files.read().unwrap().as_ref().unwrap(),
        &service.lan_only
    ));
    assert!(rt.snapshot(0, Vec::new()).recent.iter().any(|event| {
        event.message == "Sign in to Google again to resume cloud backup."
    }));
    service.action(Action::SignIn).unwrap();
    wait_for(|| service.snapshot().activity == Activity::UpToDate);
    assert_eq!(service.snapshot().account, Account::SignedIn);
}

#[test]
fn library_change_wakes_worker_and_publishes_after_quiet_time() {
    use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin};

    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, _rt, service) = setup(Some(auth.clone()));
    service.shelf.library_set_device(&"a".repeat(64)).unwrap();
    service.reconcile();
    wait_for(|| service.snapshot().activity == Activity::UpToDate);
    let category = service
        .shelf
        .sync_create_category("cloud-test", "Cloud test", None)
        .unwrap()
        .category
        .id;
    service
        .shelf
        .insert_with_status(
            NewItem::from_text(Lane::Clipboard, "note", Origin::pc(None), 1000)
                .in_category(Some(category)),
            false,
        )
        .unwrap();
    wait_for(|| service.snapshot().waiting == 1);
    assert_eq!(auth.store.uploads(), 0);
    auth.store.advance(9);
    service.wake(false);
    assert_eq!(auth.store.uploads(), 0);
    auth.store.advance(1);
    service.wake(false);
    wait_for(|| service.snapshot().backed_up == 1);
    assert!(auth.store.uploads() > 0);
    service.shutdown();
    wait_for(|| service.state.lock().unwrap().job.is_none());
}

#[test]
fn polling_transitions_between_active_quiet_and_confirming_without_flush() {
    let mut polling = Polling::new();
    assert_eq!(polling.interval(999), 300);
    assert!(!polling.update(1_000, 0, true));
    assert_eq!(polling.interval(1_599), 60);
    assert_eq!(polling.interval(1_600), 300);
    assert!(!polling.update(1_610, 0, true));
    assert_eq!(polling.interval(1_610), 60);
    assert!(polling.update(2_300, OPENED, false));
    assert_eq!(polling.interval(2_300), 60);
    assert!(!polling.update(2_310, OPENED, false));
    assert!(polling.update(2_320, FAST, false));
    assert_eq!(polling.interval(2_499), 5);
    assert_eq!(polling.interval(2_500), 60);
    let mut schedule = Schedule::default();
    assert_eq!(schedule.tick(2_320, 2_325, FAST), Some(false));
    assert_eq!(schedule.tick(2_499, 2_499, 0), Some(false));
}

#[test]
fn signed_in_service_publishes_changes_and_clears_the_introduction_on_sign_out() {
    let auth = FakeLogin::new(Account::SignedOut);
    let (dir, rt, service) = setup(Some(auth.clone()));
    let identity = crate::lan::load_or_create_identity(dir.path()).unwrap();
    let peers = crate::peer::PeerManager::new(
        dir.path(),
        &identity,
        "This PC".into(),
        49731,
        cloudwind_shelf_core::DeviceSyncSettings {
            enabled: false,
            collections: false,
            ..Default::default()
        },
        Arc::new(crate::peer::NoopFeed),
        false,
        Box::new(Vec::new),
    )
    .unwrap();
    let weak = Arc::downgrade(&service);
    peers.set_changed_hook(move || {
        if let Some(service) = weak.upgrade() {
            service.reconcile();
        }
    });
    assert!(rt.peers.set(peers.clone()).is_ok());
    service.action(Action::SignIn).unwrap();
    wait_for(|| auth.store.keys().iter().any(|key| key.contains("/device/")));
    let keys = auth.store.keys();
    peers
        .members
        .update_local("Renamed".into(), Vec::new(), 49731)
        .unwrap();
    service.reconcile();
    wait_for(|| {
        let current = auth.store.keys();
        current.len() == keys.len() && current != keys
    });
    service.action(Action::SignOut).unwrap();
    wait_for(|| service.snapshot().account == Account::SignedOut);
    assert!(!auth.store.keys().iter().any(|key| key.contains("/device/")));
    wait_for(|| service.state.lock().unwrap().job.is_none());
    peers.shutdown();
}

#[test]
fn sign_in_can_rejoin_after_a_removal_arrives_while_the_browser_is_open() {
    let auth = FakeLogin::new(Account::SignedOut);
    let (dir, rt, service) = setup(Some(auth.clone()));
    let other_dir = tempfile::tempdir().unwrap();
    let peer = |dir: &Path| {
        let identity = crate::lan::load_or_create_identity(dir).unwrap();
        crate::peer::PeerManager::new(
            dir,
            &identity,
            "Computer".into(),
            49731,
            cloudwind_shelf_core::DeviceSyncSettings {
                enabled: false,
                collections: false,
                ..Default::default()
            },
            Arc::new(crate::peer::NoopFeed),
            false,
            Box::new(Vec::new),
        )
        .unwrap()
    };
    let local = peer(dir.path());
    let other = peer(other_dir.path());
    for (a, b) in [(&local, &other), (&other, &local)] {
        a.members
            .join_computer(
                &b.members.own(),
                &b.members.list(),
                std::net::Ipv4Addr::LOCALHOST,
                49731,
            )
            .unwrap();
    }
    let weak = Arc::downgrade(&service);
    local.set_changed_hook(move || {
        if let Some(service) = weak.upgrade() {
            service.reconcile();
        }
    });
    assert!(rt.peers.set(local.clone()).is_ok());
    // Hold the sign-in callback until the removal has arrived on the local network.
    service.state.lock().unwrap().signing_in = Some(1);
    *auth.account.lock().unwrap() = Account::WaitingForBrowser;
    assert!(other.members.remove(local.members.id()).unwrap());
    local
        .members
        .merge(other.members.id(), &other.members.list())
        .unwrap();
    local.membership_changed(Some(other.members.id())).unwrap();
    assert!(!local.members.own().live());

    *auth.account.lock().unwrap() = Account::SignedIn;
    service.sign_in_finished(1, &Ok(()));
    wait_for(|| service.snapshot().account == Account::SignedOut || !auth.store.keys().is_empty());
    assert_eq!(service.snapshot().account, Account::SignedIn);
    assert!(local.members.own().live());
    service.shutdown();
    wait_for(|| service.state.lock().unwrap().job.is_none());
    local.shutdown();
    other.shutdown();
}

#[test]
fn signing_out_and_pausing_close_the_hub_and_release_the_worker() {
    let server = hub::tests::FakeHub::start();
    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, _rt, service) = setup(Some(auth.clone()));
    service.hub_url.set(server.url.clone()).unwrap();
    service.reconcile();
    wait_for(|| server.count() == 1);
    let first = Arc::downgrade(service.state.lock().unwrap().job.as_ref().unwrap());
    service
        .action(Action::SetEnabled { enabled: false })
        .unwrap();
    wait_for(|| server.count() == 0 && first.upgrade().is_none());

    service
        .action(Action::SetEnabled { enabled: true })
        .unwrap();
    wait_for(|| server.count() == 1);
    let second = Arc::downgrade(service.state.lock().unwrap().job.as_ref().unwrap());
    service.action(Action::SignOut).unwrap();
    wait_for(|| server.count() == 0 && second.upgrade().is_none());
    assert_eq!(service.snapshot().account, Account::SignedOut);
}

#[test]
fn removing_a_device_moves_the_others_to_a_new_hub_and_disconnects_the_removed_one() {
    let server = hub::tests::FakeHub::start();
    let a_auth = FakeLogin::new(Account::SignedOut);
    let mut b_auth = FakeLogin::new(Account::SignedOut);
    b_auth.store = a_auth.store.clone();
    let mut c_auth = FakeLogin::new(Account::SignedOut);
    c_auth.store = a_auth.store.clone();
    let (a_dir, a_rt, a) = setup(Some(a_auth.clone()));
    let (b_dir, b_rt, mut b) = setup(Some(b_auth));
    let (c_dir, c_rt, mut c) = setup(Some(c_auth));
    let a_identity = crate::lan::load_or_create_identity(a_dir.path()).unwrap();
    let b_identity = crate::lan::load_or_create_identity(b_dir.path()).unwrap();
    let c_identity = crate::lan::load_or_create_identity(c_dir.path()).unwrap();
    // The other service tests use a single synthetic ID.
    let mut a = a;
    Arc::get_mut(&mut a).unwrap().device = a_identity.fingerprint.clone();
    Arc::get_mut(&mut b).unwrap().device = b_identity.fingerprint.clone();
    Arc::get_mut(&mut c).unwrap().device = c_identity.fingerprint.clone();
    let install = |rt: &Runtime, dir: &Path, identity: &_, service: &Arc<Service<FakeLogin>>| {
        service.hub_url.set(server.url.clone()).unwrap();
        let peers = crate::peer::PeerManager::new(
            dir,
            identity,
            "Computer".into(),
            49731,
            cloudwind_shelf_core::DeviceSyncSettings {
                enabled: false,
                ..Default::default()
            },
            Arc::new(crate::peer::NoopFeed),
            false,
            Box::new(Vec::new),
        )
        .unwrap();
        let changed = Arc::downgrade(service);
        peers.set_changed_hook(move || {
            if let Some(service) = changed.upgrade() {
                service.reconcile();
            }
        });
        let removal = Arc::downgrade(service);
        peers.set_cloud_hooks(
            move || {
                if let Some(service) = removal.upgrade() {
                    service.rotate_hub();
                }
            },
            || {},
        );
        assert!(rt.peers.set(peers.clone()).is_ok());
        peers
    };
    let a_peers = install(&a_rt, a_dir.path(), &a_identity, &a);
    let b_peers = install(&b_rt, b_dir.path(), &b_identity, &b);
    let c_peers = install(&c_rt, c_dir.path(), &c_identity, &c);
    a.action(Action::SignIn).unwrap();
    wait_for(|| {
        a_auth
            .store
            .keys()
            .iter()
            .any(|key| key.contains("/device/"))
    });
    b.action(Action::SignIn).unwrap();
    c.action(Action::SignIn).unwrap();
    let live = |peers: &crate::peer::PeerManager, id: &str| {
        peers.members.get(id).is_some_and(|member| member.live())
    };
    wait_for(|| {
        a.hub_online(&b.device)
            && b.hub_online(&a.device)
            && c.hub_online(&a.device)
            && live(&a_peers, &b.device)
            && live(&a_peers, &c.device)
            && live(&c_peers, &a.device)
            && live(&c_peers, &b.device)
    });
    a_peers.remove_member(&b.device).unwrap();
    // The third computer is on another network: it hears of the removal through the hub only, and
    // must find the new key in Drive without waiting for the slow regular look.
    wait_for(|| a.hub_online(&c.device) && c.hub_online(&a.device) && !c.hub_online(&b.device));
    assert!(!live(&c_peers, &b.device));
    wait_for(|| {
        b.snapshot().account == Account::SignedOut
            && server.count() == 2
            && a_auth
                .store
                .keys()
                .iter()
                .any(|key| key.contains("/hub/00000002-"))
    });
    assert!(!a.hub_online(&b.device));
    a.shutdown();
    b.shutdown();
    c.shutdown();
    a_peers.shutdown();
    b_peers.shutdown();
    c_peers.shutdown();
}

#[test]
fn the_key_of_a_removed_device_carries_no_records_and_removes_nobody() {
    let server = hub::tests::FakeHub::start();
    let store = Fake::default();
    let device = || {
        let mut auth = FakeLogin::new(Account::SignedOut);
        auth.store = store.clone();
        local_group_device(&server.url, auth)
    };
    let (_a_dir, _a_rt, a, a_peers) = device();
    let (_b_dir, _b_rt, b, b_peers) = device();
    let (_x_dir, _x_rt, x, x_peers) = device();
    let (_source_dir, _source_rt, source) = setup(None);
    source.shelf.hub_capture(true).unwrap();
    let write = |service: &Service<FakeLogin>, text: &str| {
        let category = super::super::tests::cat(&service.shelf, text);
        super::super::tests::note(&service.shelf, &category, text);
    };
    let live = |id: &str| b_peers.members.get(id).is_some_and(|member| member.live());
    a.action(Action::SignIn).unwrap();
    wait_for(|| store.keys().iter().any(|key| key.contains("/device/")));
    b.action(Action::SignIn).unwrap();
    x.action(Action::SignIn).unwrap();
    wait_for(|| {
        b.hub_online(&a.device)
            && b.hub_online(&x.device)
            && x.hub_online(&a.device)
            && b_peers.members.cloud_with(&a.device)
            && x_peers.members.live_ids().len() == 3
            && a_peers.members.live_ids().len() == 3
    });

    // X and A go offline. A sync that still runs would tell B about the removals below.
    let old = b_peers.members.own_hub().unwrap();
    let key = old.open().unwrap();
    x.shutdown();
    a.shutdown();
    let idle = |service: &Service<FakeLogin>| service.state.lock().unwrap().job.is_none();
    wait_for(|| idle(&x) && idle(&a) && !b.hub_online(&a.device) && !b.hub_online(&x.device));
    assert!(x_peers.members.remove(&a.device).unwrap());
    let mut holder = hub::tests::Holder::connect(&server.url, &key, &a.device);
    let members = |list: Vec<crate::peer::Member>| {
        serde_json::to_vec(&json!({"k": "members", "members": list, "backup": true})).unwrap()
    };
    holder.send(&members(Vec::new()), None);
    write(&source, "before");
    holder.send_records(&source.shelf, &b.device);
    wait_for(|| notes(&b) == 1);

    // B hears that A removed X, but the new key is not there yet.
    assert!(a_peers.members.remove(&x.device).unwrap());
    b_peers
        .members
        .merge(&a.device, &a_peers.members.list())
        .unwrap();
    b_peers.membership_changed(None).unwrap();
    assert!(b_peers.members.awaits_key() && !live(&x.device));
    let sent = holder.kinds(&server, &b.device);
    let count = |kinds: &[String], kind: &str| kinds.iter().filter(|k| *k == kind).count();
    write(&source, "after");
    holder.send_records(&source.shelf, &b.device);
    holder.send(&members(x_peers.members.list()), None);
    a_peers
        .members
        .update_local("Renamed".into(), Vec::new(), 1)
        .unwrap();
    let other = json!({"v": "b".repeat(64), "t": format!("{:012x}-0000-{}", b_peers.members.now_ms(), &a.device[..16])});
    let last = json!({"k": "members", "members": [a_peers.members.own()], "accounts": {&a.device: other}, "backup": true});
    holder.send(&serde_json::to_vec(&last).unwrap(), None);
    // The last message has arrived, so the ones before it have too.
    wait_for(|| b_peers.members.get(&a.device).unwrap().name.v == "Renamed");
    assert!(live(&a.device) && b_peers.members.cloud_with(&a.device));
    assert_eq!(notes(&b), 1);
    // B still says that there is something new in Drive, but not what.
    write(&b, "own");
    b.action(Action::SyncNow).unwrap();
    wait_for(|| count(&holder.kinds(&server, &b.device), "look") > count(&sent, "look"));
    assert_eq!(
        count(&holder.kinds(&server, &b.device), "records"),
        count(&sent, "records")
    );

    // The new key ends this.
    a_peers.members.ensure_hub(false).unwrap();
    assert!(b_peers
        .members
        .accept_hub(&a.device, a_peers.members.hub_for(&b.device))
        .unwrap());
    b_peers.membership_changed(None).unwrap();
    assert!(!b_peers.members.awaits_key());
    let new = b_peers.members.own_hub().unwrap();
    assert!(new.name > old.name);
    let mut holder = hub::tests::Holder::connect(&server.url, &new.open().unwrap(), &a.device);
    wait_for(|| b.hub_online(&a.device));
    holder.send(&members(Vec::new()), None);
    write(&source, "later");
    holder.send_records(&source.shelf, &b.device);
    wait_for(|| notes(&b) == 3);

    b.shutdown();
    for peers in [&a_peers, &b_peers, &x_peers] {
        peers.shutdown();
    }
}

fn add_note(service: &Service<FakeLogin>, text: &str) {
    use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin};

    let category = service
        .shelf
        .sync_create_category(text, text, None)
        .unwrap()
        .category
        .id;
    service
        .shelf
        .insert_with_status(
            NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), 1000)
                .in_category(Some(category)),
            false,
        )
        .unwrap();
}

fn add_file(service: &Service<FakeLogin>, name: &str, data: &[u8]) {
    use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin};

    let category = service
        .shelf
        .sync_create_category(name, name, None)
        .unwrap()
        .category
        .id;
    let path = service.shelf.write_owned_file(name, data, false).unwrap();
    service
        .shelf
        .insert(
            NewItem::from_file(
                Lane::Clipboard,
                path,
                data.len() as u64,
                "application/octet-stream",
                None,
                Origin::pc(None),
                1000,
            )
            .in_category(Some(category)),
        )
        .unwrap();
}

fn notes(service: &Service<FakeLogin>) -> usize {
    use cloudwind_shelf_core::{ItemStore, Query};

    service.shelf.list(&Query::All, 1000, 0).len()
}

/// A device that last synced with `last` is now signed in to the fake login's account.
fn last_synced_with(service: &Service<FakeLogin>, last: &str) {
    let mut state = service.state.lock().unwrap();
    let mut prefs = state.prefs.clone();
    prefs.account = Some(last.into());
    service.save(&mut state, prefs).unwrap();
}

#[test]
fn a_sign_in_to_another_account_syncs_nothing_until_the_warning_is_answered() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (_dir, _rt, service) = setup(Some(auth.clone()));
    service.shelf.library_set_device(&"a".repeat(64)).unwrap();
    add_note(&service, "kept until the user answers");
    last_synced_with(&service, "old-account");
    service.reconcile();
    let snapshot = service.snapshot();
    let switch = snapshot.switch.expect("the warning is shown");
    assert!(switch.devices.is_empty());
    assert_eq!(
        switch.unsent, 2,
        "the collection and its note reached no other device"
    );
    assert!(service.state.lock().unwrap().job.is_none());
    assert!(
        auth.store.keys().is_empty(),
        "nothing went to the new Drive"
    );
    let json = serde_json::to_value(service.snapshot()).unwrap();
    assert_eq!(json["switch"]["unsent"], 2);

    // Restoring a copy is refused until the switch is answered.
    assert!(service
        .action(Action::RestoreCopy {
            path: "missing.tar".into()
        })
        .is_err());

    service.action(Action::CancelSwitch).unwrap();
    assert_eq!(service.snapshot().account, Account::SignedOut);
    assert!(service.snapshot().switch.is_none());
    assert_eq!(notes(&service), 1, "cancelling keeps everything");
    assert_eq!(
        service.state.lock().unwrap().prefs.account.as_deref(),
        Some("old-account")
    );
    assert!(auth.store.keys().is_empty());

    // Signing in to the old account again just carries on.
    *auth.scope.lock().unwrap() = "old-account".into();
    *auth.account.lock().unwrap() = Account::SignedIn;
    service.reconcile();
    assert!(service.snapshot().switch.is_none());
    wait_for(|| service.state.lock().unwrap().job.is_some());
    service.shutdown();
    wait_for(|| service.state.lock().unwrap().job.is_none());
}

#[test]
fn switching_saves_a_copy_wipes_this_computer_and_joins_the_new_account() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (dir, _rt, service) = setup(Some(auth.clone()));
    service.shelf.library_set_device(&"a".repeat(64)).unwrap();
    add_note(&service, "from the old account");
    last_synced_with(&service, "old-account");
    service.shelf.set_meta("cloud_hub_key", "old-hub").unwrap();
    service
        .shelf
        .set_meta("drive_unrelated_setting_kept", "x")
        .unwrap();
    std::fs::create_dir_all(dir.path().join("cloud-devices-old")).unwrap();
    let copy = dir.path().join("copy.tar");
    service
        .action(Action::SwitchAccount {
            copy: Some(copy.to_string_lossy().into_owned()),
        })
        .unwrap();
    wait_for(|| !service.state.lock().unwrap().replacing);
    assert_eq!(service.snapshot().message, None);
    assert!(copy.is_file(), "the copy was saved first");
    assert_eq!(notes(&service), 0, "the old account's library is gone");
    assert_eq!(service.shelf.try_meta("cloud_hub_key").unwrap(), None);
    assert_eq!(
        service
            .shelf
            .try_meta("drive_unrelated_setting_kept")
            .unwrap()
            .as_deref(),
        Some("x"),
        "settings that are not data stay"
    );
    assert_eq!(
        service.state.lock().unwrap().prefs.account.as_deref(),
        Some("fake-account")
    );
    assert!(service.snapshot().switch.is_none());
    // A pass may want to look again a second later, and this clock only moves by hand.
    let up_to_date = || {
        auth.store.advance(1);
        service.snapshot().activity == Activity::UpToDate
    };
    wait_for(up_to_date);
    // Files reach the new account as well, not only text.
    add_file(&service, "photo.bin", b"pixels");
    service.action(Action::SyncNow).unwrap();
    wait_for(|| {
        auth.store.advance(1);
        auth.store
            .keys()
            .iter()
            .any(|key| key.starts_with(crate::cloud::wire::BLOB))
    });
    wait_for(up_to_date);
    assert!(
        !auth.store.keys().iter().any(|key| key.contains("old")),
        "nothing about the old account reached the new Drive"
    );

    // While syncing with Google, a copy cannot be restored.
    let path = copy.to_string_lossy().into_owned();
    assert!(service
        .action(Action::RestoreCopy { path: path.clone() })
        .is_err());
    service.action(Action::SignOut).unwrap();
    wait_for(|| service.snapshot().account == Account::SignedOut);
    wait_for(|| service.state.lock().unwrap().job.is_none());

    // Signed out, the copy brings everything back without Google.
    service.action(Action::RestoreCopy { path }).unwrap();
    wait_for(|| !service.state.lock().unwrap().replacing);
    assert_eq!(
        service.snapshot().message,
        Some("Restored this computer from the copy.")
    );
    assert_eq!(notes(&service), 1);
    assert_eq!(
        service.state.lock().unwrap().prefs.account.as_deref(),
        Some("fake-account"),
        "a restore keeps which account this computer uses"
    );
}

#[test]
fn restarting_after_the_wipe_finishes_the_new_account_introduction() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (dir, rt, service) = setup(Some(auth.clone()));
    add_note(&service, "old library");
    last_synced_with(&service, "old-account");
    let copy = dir.path().join("before-switch.tar");
    service.shelf.write_copy(&copy, "Desk").unwrap();

    let restart = || {
        let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
        let clock = auth.store.clone();
        Service::new(
            &rt,
            shelf,
            service.device.clone(),
            Some(auth.clone()),
            Arc::new(NoLan),
            move || clock.now(),
        )
        .unwrap()
    };
    // A restart after saving the copy, before committing the switch, keeps the warning and data.
    let before = restart();
    before.reconcile();
    assert!(before.snapshot().switch.is_some());
    assert_eq!(notes(&before), 1);
    assert!(before.state.lock().unwrap().job.is_none());
    drop(before);

    // Only the atomic wipe has happened. No worker has introduced the device yet.
    let scope = auth.scope().unwrap();
    let since = devices::wall_ms();
    let prefs = Prefs {
        account: Some(scope.clone()),
        pending_introduction: Some((scope.clone(), since)),
        ..Default::default()
    };
    let saved = serde_json::to_string(&prefs).unwrap();
    service
        .shelf
        .clear_for_new_account(&[(PREFS, &saved)])
        .unwrap();

    let after = restart();
    assert!(after.snapshot().switch.is_none());
    assert_eq!(notes(&after), 0);
    assert!(copy.is_file());
    after.reconcile();
    wait_for(|| after.state.lock().unwrap().prefs.introduction == Some((scope.clone(), since)));
    after.shutdown();
    wait_for(|| after.state.lock().unwrap().job.is_none());
}

#[test]
fn restarting_after_a_paired_account_switch_does_not_sign_out_of_the_new_account() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (dir, _rt, service) = setup(Some(auth.clone()));
    let other_dir = tempfile::tempdir().unwrap();
    let identity = crate::lan::load_or_create_identity(dir.path()).unwrap();
    let other_identity = crate::lan::load_or_create_identity(other_dir.path()).unwrap();
    let open_peers = |root: &Path, id: &crate::lan::Identity, port: u16| {
        crate::peer::PeerManager::new(
            root,
            id,
            "Computer".into(),
            port,
            cloudwind_shelf_core::DeviceSyncSettings {
                enabled: false,
                ..Default::default()
            },
            Arc::new(crate::peer::NoopFeed),
            false,
            Box::new(Vec::new),
        )
        .unwrap()
    };
    let peers = open_peers(dir.path(), &identity, 49731);
    let other_peers = open_peers(other_dir.path(), &other_identity, 49732);
    peers
        .members
        .join_computer(
            &other_peers.members.own(),
            &[],
            std::net::Ipv4Addr::LOCALHOST,
            49732,
        )
        .unwrap();

    // Simulate switch_account's local goodbye + atomic wipe, followed by a restart before sync
    // resolves pending_introduction for the new account.
    peers.remove_member(&identity.fingerprint).unwrap();
    let scope = auth.scope().unwrap();
    let since = devices::wall_ms();
    let prefs = Prefs {
        account: Some(scope.clone()),
        pending_introduction: Some((scope.clone(), since)),
        ..Default::default()
    };
    let saved = serde_json::to_string(&prefs).unwrap();
    service
        .shelf
        .clear_for_new_account(&[(PREFS, &saved)])
        .unwrap();
    peers.shutdown();
    other_peers.shutdown();

    let rt2 = Arc::new(Runtime::new(
        None,
        dir.path().join("received"),
        3600,
        0,
        0,
        String::new(),
        None,
        String::new(),
    ));
    let peers2 = open_peers(dir.path(), &identity, 49731);
    assert!(rt2.peers.set(peers2.clone()).is_ok());
    let shelf2 = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let clock = auth.store.clone();
    let after = Service::new(
        &rt2,
        shelf2,
        identity.fingerprint.clone(),
        Some(auth.clone()),
        Arc::new(NoLan),
        move || clock.now(),
    )
    .unwrap();
    after.reconcile();
    wait_for(|| {
        after.snapshot().account == Account::SignedOut
            || (after
                .state
                .lock()
                .unwrap()
                .prefs
                .pending_introduction
                .is_none()
                && after
                    .state
                    .lock()
                    .unwrap()
                    .prefs
                    .introduction
                    .as_ref()
                    .is_some_and(|(account, _)| account == &scope))
    });
    assert_eq!(
        after.snapshot().account,
        Account::SignedIn,
        "restarting after a paired account switch must not sign out of the new Google account"
    );
    assert!(peers2.members.own().live());
    after.shutdown();
    wait_for(|| after.state.lock().unwrap().job.is_none());
    peers2.shutdown();
}

#[test]
fn a_failed_copy_removes_nothing() {
    let auth = FakeLogin::new(Account::SignedIn);
    let (dir, _rt, service) = setup(Some(auth.clone()));
    add_note(&service, "stays");
    last_synced_with(&service, "old-account");
    let blocked = dir.path().join("not-a-folder");
    std::fs::write(&blocked, b"file").unwrap();
    service
        .action(Action::SwitchAccount {
            copy: Some(blocked.join("copy.tar").to_string_lossy().into_owned()),
        })
        .unwrap();
    wait_for(|| !service.state.lock().unwrap().replacing);
    assert_eq!(
        service.snapshot().message,
        Some("Could not save the copy, so nothing was removed. Try another folder.")
    );
    assert_eq!(notes(&service), 1);
    assert!(service.snapshot().switch.is_some(), "the warning stays up");

    // A file that is not a copy changes nothing either.
    service.action(Action::CancelSwitch).unwrap();
    service
        .action(Action::RestoreCopy {
            path: blocked.to_string_lossy().into_owned(),
        })
        .unwrap();
    wait_for(|| !service.state.lock().unwrap().replacing);
    assert_eq!(
        service.snapshot().message,
        Some("This file is not a Perch copy, or it is damaged.")
    );
    assert_eq!(notes(&service), 1);
}
