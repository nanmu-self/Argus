//! Syna desktop display reporter on the host: the UDP listener that answers
//! the ESP32 panel's discovery requests with the latest snapshot.
//!
//! The listener runs only while the setting is on. It answers independently
//! of the sampling cadence: the panel counts three missed replies (about nine
//! seconds) as offline, so the socket thread replies at once from whatever
//! snapshot Argus last took, even when the window is hidden and sampling is
//! slow.

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::native_runtime::Host;
use argus_app::syna::{self, DISCOVERY_PORT, Identity, Status};

struct Server {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
struct State {
    server: Option<Server>,
    failure: Option<i32>,
    last_peer: Option<String>,
    last_board: Option<String>,
    last_seen_ms: Option<i64>,
    requests: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|error| error.into_inner())
}

/// Starts or stops the UDP listener, as the setting says.
pub fn apply(host: &Host, on: bool) {
    let mut slot = state();
    if on {
        let running = slot
            .as_ref()
            .and_then(|state| state.server.as_ref())
            .is_some_and(|server| !server.thread.is_finished());
        if running {
            return;
        }
        let settings = host.settings().get();
        let mut identity = Identity {
            reporter_id: settings.syna_reporter_id,
            computer_name: String::new(),
            pairing_token: settings.syna_pairing_token,
        };
        identity.complete();
        match start(host, identity) {
            Ok(server) => {
                let state = slot.get_or_insert_with(State::default);
                state.server = Some(server);
                state.failure = None;
                log::info!("Syna reporter: listening on UDP {DISCOVERY_PORT}");
            }
            Err(code) => {
                let state = slot.get_or_insert_with(State::default);
                state.server = None;
                state.failure = Some(code);
                log::warn!("Syna reporter: the socket could not be opened; error={code}");
            }
        }
    } else {
        let Some(state) = slot.as_mut() else {
            return;
        };
        state.failure = None;
        let Some(server) = state.server.take() else {
            return;
        };
        server.stop.store(true, Ordering::Release);
        drop(slot);
        let _ = server.thread.join();
        log::info!("Syna reporter: stopped");
    }
}

/// Stops answering at exit without waiting for the read timeout.
pub fn shutdown() {
    if let Some(server) = state().as_ref().and_then(|state| state.server.as_ref()) {
        server.stop.store(true, Ordering::Release);
    }
}

/// What the settings page shows.
pub fn status() -> Status {
    let slot = state();
    let state = slot.as_ref();
    Status {
        listening: state
            .and_then(|state| state.server.as_ref())
            .is_some_and(|server| !server.thread.is_finished()),
        failure: state.and_then(|state| state.failure),
        last_peer: state.and_then(|state| state.last_peer.clone()),
        last_board: state.and_then(|state| state.last_board.clone()),
        last_seen_ms: state.and_then(|state| state.last_seen_ms),
        requests: state.map_or(0, |state| state.requests),
    }
}

fn start(host: &Host, identity: Identity) -> Result<Server, i32> {
    let socket = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT))
        .map_err(|error| error.raw_os_error().unwrap_or(1))?;
    let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    let host = host.clone();
    let thread = std::thread::Builder::new()
        .name("argus-syna-reporter".into())
        .spawn(move || serve(socket, identity, host, thread_stop))
        .map_err(|_| 8i32)?;
    Ok(Server { stop, thread })
}

fn serve(socket: UdpSocket, identity: Identity, host: Host, stop: Arc<AtomicBool>) {
    let mut buffer = [0u8; 2048];
    while !stop.load(Ordering::Acquire) {
        match socket.recv_from(&mut buffer) {
            Ok((length, peer)) => {
                let snapshot = host
                    .latest()
                    .0
                    .read()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                let local_ip = local_ip_for(peer);
                let Some((board_id, reply)) = syna::handle_request(
                    &buffer[..length],
                    &identity,
                    snapshot.as_deref(),
                    local_ip.as_deref(),
                ) else {
                    continue;
                };
                if let Err(error) = socket.send_to(reply.as_bytes(), peer) {
                    log::warn!(
                        "Syna reporter: reply failed; error={}",
                        error.raw_os_error().unwrap_or(1)
                    );
                    continue;
                }
                if let Some(state) = state().as_mut() {
                    state.last_peer = Some(peer.ip().to_string());
                    if !board_id.is_empty() {
                        state.last_board = Some(board_id);
                    }
                    state.last_seen_ms = Some(now_ms());
                    state.requests = state.requests.saturating_add(1);
                }
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(error) => {
                let code = error.raw_os_error().unwrap_or(1);
                if let Some(state) = state().as_mut() {
                    state.failure = Some(code);
                }
                log::warn!("Syna reporter: socket failed; error={code}");
                break;
            }
        }
    }
}

/// The address this machine uses to reach `peer`, for the reply's `ip` field.
fn local_ip_for(peer: SocketAddr) -> Option<String> {
    let probe = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    probe.connect(peer).ok()?;
    let address = probe.local_addr().ok()?;
    let ip = address.ip().to_string();
    (ip != "0.0.0.0").then_some(ip)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}
