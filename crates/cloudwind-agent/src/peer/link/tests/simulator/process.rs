use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
};

const WORKER: &str = "peer::link::tests::simulator::process::worker";
const CONTROL: &str = "CLOUDWIND_SIM_CONTROL";
const PROFILE: &str = "CLOUDWIND_SIM_PROFILE";
const ADVERTISED: &str = "CLOUDWIND_SIM_ADVERTISED";

fn send(socket: &mut BufReader<TcpStream>, message: &Value) {
    let socket = socket.get_mut();
    serde_json::to_writer(&mut *socket, message).unwrap();
    socket.write_all(b"\n").unwrap();
}

fn receive(socket: &mut BufReader<TcpStream>) -> Option<Value> {
    let mut line = String::new();
    (socket.read_line(&mut line).unwrap() > 0).then(|| serde_json::from_str(&line).unwrap())
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Process {
    control: BufReader<TcpStream>,
    child: Running,
    id: String,
}

impl Process {
    fn start(profile: &Path, proxy: &Proxy) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let child = Running(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", WORKER, "--ignored", "--nocapture"])
                .env(CONTROL, listener.local_addr().unwrap().to_string())
                .env(PROFILE, profile)
                .env(ADVERTISED, proxy.address().to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut accepted = None;
        wait("child agent connected to test driver", SYNC_LIMIT, || {
            match listener.accept() {
                Ok((socket, _)) => accepted = Some(socket),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("accept control socket: {error}"),
            }
            accepted.is_some()
        });
        let socket = accepted.unwrap();
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(SYNC_LIMIT)).unwrap();
        let mut control = BufReader::new(socket);
        let hello = receive(&mut control).unwrap();
        proxy.target(hello["address"].as_str().unwrap().parse().unwrap());
        Self {
            control,
            child,
            id: hello["id"].as_str().unwrap().to_owned(),
        }
    }

    fn ask(&mut self, command: Value) -> Value {
        send(&mut self.control, &command);
        receive(&mut self.control).unwrap()
    }

    fn kill(mut self) {
        self.child.0.kill().unwrap();
        assert!(!self.child.0.wait().unwrap().success());
    }
}

#[test]
#[ignore = "subprocess entry point for the crash/restart test"]
fn worker() {
    let Some(control) = std::env::var_os(CONTROL) else {
        return;
    };
    let path = PathBuf::from(std::env::var_os(PROFILE).unwrap());
    let endpoint = std::env::var(ADVERTISED).unwrap().parse().unwrap();
    assert!(path.is_dir());
    let socket = TcpStream::connect(control.to_str().unwrap()).unwrap();
    let mut control = BufReader::new(socket);
    let computer = Computer::open_path(&path, None, "Crash receiver", endpoint);
    send(
        &mut control,
        &json!({"address": computer.agent.address(), "id": computer.id()}),
    );
    while let Some(cmd) = receive(&mut control) {
        let reply = match cmd["op"].as_str().unwrap() {
            "open" => computer.agent.open_card(),
            "paired" => {
                computer.agent.manager.add.close(&computer.agent.manager);
                json!(true)
            }
            "file" => {
                let name = cmd["name"].as_str().unwrap();
                let hash = cmd["hash"].as_str().unwrap();
                let sender = cmd["sender"].as_str().unwrap();
                let files = items(&computer.store, Query::All);
                let present = files
                    .iter()
                    .filter(|item| match &item.payload {
                        Payload::File {
                            path,
                            name: candidate,
                            size,
                            ..
                        } if candidate == name => fs::read(path).is_ok_and(|bytes| {
                            bytes.len() as u64 == *size
                                && format!("{:x}", Sha256::digest(bytes)) == hash
                        }),
                        _ => false,
                    })
                    .count();
                json!(
                    present == 1
                        && computer
                            .store
                            .library_pending(sender, "", 1)
                            .unwrap()
                            .is_empty()
                )
            }
            _ => panic!("unknown simulator worker command"),
        };
        send(&mut control, &reply);
    }
}

#[test]
fn kill_and_restart_receiver_mid_file() {
    let source = Node::new("Crash sender");
    let profile = TempDir::new().unwrap();
    let proxy = Proxy::bind(Ipv4Addr::LOCALHOST);
    let mut receiver = Process::start(profile.path(), &proxy);
    let card = receiver.ask(json!({"op": "open"}));
    source
        .pc()
        .agent
        .pair_at(card["code"].as_str().unwrap(), proxy.address());
    assert_eq!(receiver.ask(json!({"op": "paired"})), json!(true));
    proxy.set(Fault::Refuse);
    let id = receiver.id.clone();
    wait(
        "receiver has parked a pull through source proxy",
        SYNC_LIMIT,
        || {
            source.pc().feed.has_listener(&id)
                && !source.pc().agent.manager.entries.lock().unwrap()[&id].dial_ok
        },
    );

    let bytes = file_bytes(51, 4 * 1024 * 1024);
    let hash = format!("{:x}", Sha256::digest(&bytes));
    source.pc().create_category("Crash");
    source.proxy.set(Fault::Throttle(768 * 1024));
    source.pc().file("Crash", "restart.bin", &bytes);
    timed(
        "throttled file reached disk before process kill",
        SYNC_LIMIT,
        || partial_size(profile.path()) >= 512 * 1024,
    );
    receiver.kill();
    source.proxy.set(Fault::Cut);
    let saved = partial_size(profile.path());
    assert!((512 * 1024..bytes.len() as u64).contains(&saved));
    let began = Instant::now();
    let mut receiver = Process::start(profile.path(), &proxy);
    assert_eq!(receiver.id, id);
    source.proxy.set(Fault::Healthy);
    timed("process restart to verified full file", SYNC_LIMIT, || {
        receiver.ask(
            json!({"op": "file", "name": "restart.bin", "hash": hash, "sender": source.pc().id()}),
        ) == json!(true)
            && partials(profile.path()).is_empty()
    });
    assert!(began.elapsed() < SYNC_LIMIT);
    assert!(
        source.pc().ranges.lock().unwrap().contains(&saved),
        "restart did not resume from {saved}"
    );
    receiver.kill();
}
