use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

const POLL: Duration = Duration::from_millis(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    Healthy,
    Cut,
    BlackHole,
    Refuse,
    Delay(Duration),
    Throttle(u64),
    CutAfter(usize),
}

struct State {
    target: Option<SocketAddr>,
    fault: Fault,
    generation: u64,
    stopped: bool,
    listening: bool,
    accepted: usize,
    cut_bytes: usize,
}

/// A TCP proxy that forwards opaque TLS records. Each instance guards all inbound routes to
/// one agent, including its fallback addresses, without participating in the TLS session.
pub(super) struct Proxy {
    address: SocketAddr,
    state: Arc<Mutex<State>>,
    worker: Option<JoinHandle<()>>,
}

impl Proxy {
    pub(super) fn bind(ip: Ipv4Addr) -> Self {
        let listener = TcpListener::bind((ip, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            target: None,
            fault: Fault::Healthy,
            generation: 0,
            stopped: false,
            listening: true,
            accepted: 0,
            cut_bytes: 0,
        }));
        let worker = {
            let state = state.clone();
            thread::spawn(move || serve(listener, address, state))
        };
        Self {
            address,
            state,
            worker: Some(worker),
        }
    }

    pub(super) fn address(&self) -> SocketAddr {
        self.address
    }

    pub(super) fn target(&self, address: SocketAddr) {
        let mut state = self.state.lock().unwrap();
        state.target = Some(address);
        state.generation += 1;
    }

    pub(super) fn set(&self, fault: Fault) {
        {
            let mut state = self.state.lock().unwrap();
            if matches!(fault, Fault::Cut | Fault::Refuse) {
                state.generation += 1;
            }
            state.fault = fault;
            state.cut_bytes = 0;
        }
        super::wait("proxy listener state", Duration::from_secs(1), || {
            self.state.lock().unwrap().listening == (fault != Fault::Refuse)
        });
    }

    pub(super) fn accepted(&self) -> usize {
        self.state.lock().unwrap().accepted
    }

    pub(super) fn cut_finished(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.fault == Fault::Cut && state.cut_bytes != 0
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.state.lock().unwrap().stopped = true;
        self.worker.take().unwrap().join().unwrap();
    }
}

fn serve(listener: TcpListener, address: SocketAddr, state: Arc<Mutex<State>>) {
    let mut listener = Some(listener);
    let mut workers = Vec::<JoinHandle<()>>::new();
    loop {
        let (accepted, target, generation) = {
            let mut state = state.lock().unwrap();
            if state.stopped {
                break;
            }
            if state.fault == Fault::Refuse {
                listener = None;
            } else if listener.is_none() {
                let bound = TcpListener::bind(address).expect("rebind proxy after refusal");
                bound.set_nonblocking(true).unwrap();
                listener = Some(bound);
            }
            state.listening = listener.is_some();
            let accepted = listener
                .as_ref()
                .and_then(|listener| match listener.accept() {
                    Ok((socket, _)) => {
                        state.accepted += 1;
                        Some(socket)
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => None,
                    Err(error) => panic!("proxy accept: {error}"),
                });
            (accepted, state.target, state.generation)
        };
        if let (Some(client), Some(target)) = (accepted, target) {
            let state = state.clone();
            workers.push(thread::spawn(move || {
                connect(client, target, state, generation)
            }));
        } else {
            thread::sleep(POLL);
        }
        let mut index = 0;
        while index < workers.len() {
            if workers[index].is_finished() {
                workers.swap_remove(index).join().unwrap();
            } else {
                index += 1;
            }
        }
    }
    for worker in workers {
        worker.join().unwrap();
    }
}

fn connect(client: TcpStream, target: SocketAddr, state: Arc<Mutex<State>>, generation: u64) {
    if state.lock().unwrap().fault == Fault::Cut {
        return;
    }
    let Ok(server) = TcpStream::connect_timeout(&target, Duration::from_millis(200)) else {
        return;
    };
    for stream in [&client, &server] {
        stream.set_nodelay(true).unwrap();
        stream.set_read_timeout(Some(POLL)).unwrap();
        stream.set_write_timeout(Some(POLL)).unwrap();
    }
    let reverse = (server.try_clone().unwrap(), client.try_clone().unwrap());
    thread::scope(|scope| {
        scope.spawn(|| pump(reverse.0, reverse.1, &state, generation, true));
        pump(client, server, &state, generation, false);
    });
}

fn pump(
    mut source: TcpStream,
    mut destination: TcpStream,
    state: &Mutex<State>,
    generation: u64,
    downstream: bool,
) {
    let mut buffer = [0; 16 * 1024];
    let mut pending = 0;
    let mut written = 0;
    loop {
        let fault = {
            let state = state.lock().unwrap();
            if state.stopped || state.generation != generation {
                break;
            }
            state.fault
        };
        if matches!(fault, Fault::Cut | Fault::Refuse) {
            break;
        }
        if fault == Fault::BlackHole {
            // Leave both sockets open, even across a client-side timeout. Forward no bytes.
            thread::sleep(POLL);
            continue;
        }
        if written == pending {
            match source.read(&mut buffer) {
                Ok(0) => break,
                Ok(size) => {
                    pending = size;
                    written = 0;
                }
                Err(error) if can_retry(&error) => continue,
                Err(_) => break,
            }
            let delay = match fault {
                Fault::Delay(delay) => delay,
                Fault::Throttle(bytes_per_second) => {
                    Duration::from_secs_f64(pending as f64 / bytes_per_second as f64)
                }
                _ => Duration::ZERO,
            };
            if !delay.is_zero() {
                thread::sleep(delay);
            }
        }
        // Count only bytes the downstream socket accepted. An ordinary write timeout
        // leaves that buffer queued; only an injected fault should break a healthy route.
        let result = {
            let mut state = state.lock().unwrap();
            if state.stopped || state.generation != generation {
                break;
            }
            if state.fault == Fault::BlackHole {
                continue;
            }
            if let (true, Fault::CutAfter(remaining)) = (downstream, state.fault) {
                let end = pending.min(written + remaining);
                let result = destination.write(&buffer[written..end]);
                if let Ok(size) = result {
                    state.cut_bytes += size;
                    state.fault = if size == remaining {
                        state.generation += 1;
                        Fault::Cut
                    } else {
                        Fault::CutAfter(remaining - size)
                    };
                }
                result
            } else {
                drop(state);
                destination.write(&buffer[written..pending])
            }
        };
        match result {
            Ok(0) => break,
            Ok(size) => written += size,
            Err(error) if can_retry(&error) => continue,
            Err(_) => break,
        }
    }
    let _ = source.shutdown(Shutdown::Both);
    let _ = destination.shutdown(Shutdown::Both);
}

fn can_retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}
