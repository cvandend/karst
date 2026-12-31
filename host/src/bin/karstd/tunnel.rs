//! Services: a paired device reaches something on this computer's network through it.
//!
//! The device asks for a tunnel the way it asks for a session, with its own signed message,
//! and gets a connection that carries data channels only: no picture, no input. It runs
//! beside a session and does not take one over. On the channel "svc" the computer says what
//! there is to reach. The device never names an address: only what `karst services` lists
//! can be reached.
//!
//! Connections to a service travel on channels the device opens, all named "tcp". A channel
//! carries one connection at a time and is then used for the next: channels are never closed
//! while the tunnel lasts. (Closing several at once and using their numbers again loses data
//! between a browser and this library.) Text is talk between the two ends, binary is the
//! service's data:
//!
//!   device → computer   {"t":"open","id":…}       connect to this service
//!   computer → device   {"t":"ok"}                the service answered, data may flow
//!                       {"t":"err","code":…}      unknown | unreachable | busy
//!   either way          binary                    the bytes
//!                       {"t":"eof"}               this side has sent all it will
//!   device → computer   {"t":"end"}               the device is done with this connection
//!   computer → device   {"t":"end"}               so is the computer: nothing more of it follows
//!
//! Every "open" is closed by one "end" each way, also after an "err" and also when the device
//! gives up half way. What reaches the device between its own "end" and the computer's belongs
//! to the old connection and is thrown away. After that the channel is free again.

use super::*;
use bytes::BytesMut;
use std::collections::HashSet;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use webrtc::data_channel::DataChannel;

type Channel = Arc<dyn DataChannel>;

/// The most a single message carries. The same as for files: it fits every WebRTC there is.
const CHUNK: usize = 16000;
/// How many connections one device may have open at once. A browser opens six per site.
const MOST_OPEN: usize = 64;
/// How many channels one device may keep. More than it can use; beyond that they are ignored.
const MOST_CHANNELS: usize = 256;
/// How many devices may use services at the same time.
pub const MOST_TUNNELS: usize = 8;

enum Ev {
    Gathered,
    State(RTCPeerConnectionState),
    Channel(Channel),
}

struct Handler(mpsc::UnboundedSender<Ev>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.0.send(Ev::Gathered);
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let _ = self.0.send(Ev::State(state));
    }
    async fn on_data_channel(&self, channel: Channel) {
        let _ = self.0.send(Ev::Channel(channel));
    }
}

/// The list as the device gets it.
fn listing() -> String {
    let list: Vec<Value> = load_state()
        .map(|s| s.services)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| service_known(&s.url))
        .take(MOST_SERVICES)
        .map(|s| json!({ "id": s.id, "name": s.name, "url": s.url }))
        .collect();
    // A terminal whose service was taken off the list has nobody to serve.
    let terminals: Vec<String> = list.iter().filter(|s| service_terminal(s["url"].as_str().unwrap_or("")).is_some()).filter_map(|s| s["id"].as_str().map(String::from)).collect();
    term::keep_only(&terminals);
    json!({ "t": "svcs", "list": list, "screen": HAS_SCREEN }).to_string()
}

async fn say(channel: &Channel, v: Value) {
    let _ = channel.send_text(&v.to_string()).await;
}

/// Ends a task when the one that started it is done.
struct Running(tokio::task::JoinHandle<()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The text messages on a "tcp" channel.
fn talk(msg: &rtc::data_channel::RTCDataChannelMessage) -> Option<Value> {
    if !msg.is_string {
        return None;
    }
    serde_json::from_slice::<Value>(&msg.data).ok()
}

/// What a channel has to share with the others of its tunnel.
#[derive(Clone)]
struct Shared {
    device: String,
    /// The services this device has used, so each is written down once.
    seen: Arc<Mutex<HashSet<String>>>,
    /// How many connections are open right now.
    open: Arc<std::sync::atomic::AtomicUsize>,
}

/// Counts a connection for as long as it lasts.
struct Counted(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Serves one channel: one connection after another, for as long as the tunnel lasts.
async fn serve(channel: Channel, shared: Shared) {
    while let Some(event) = channel.poll().await {
        match event {
            DataChannelEvent::OnMessage(msg) => {
                let Some(v) = talk(&msg) else { continue };
                match v["t"].as_str().unwrap_or("") {
                    "open" => {
                        let alive = connection(&channel, &shared, v["id"].as_str().unwrap_or(""), &v).await;
                        // Nothing of that connection is sent after this.
                        say(&channel, json!({ "t": "end" })).await;
                        if !alive {
                            return;
                        }
                    }
                    // An "end" with nothing open: answered all the same, so the device never waits.
                    "end" => say(&channel, json!({ "t": "end" })).await,
                    _ => {}
                }
            }
            DataChannelEvent::OnClose => return,
            _ => {}
        }
    }
}

/// Reads the channel until the device says "end". False when the channel itself is gone.
async fn until_end(channel: &Channel) -> bool {
    while let Some(event) = channel.poll().await {
        match event {
            DataChannelEvent::OnMessage(msg) if talk(&msg).is_some_and(|v| v["t"] == "end") => return true,
            DataChannelEvent::OnClose => return false,
            _ => {}
        }
    }
    false
}

/// One connection to a service, from "open" to the device's "end". False when the channel
/// itself is gone.
async fn connection(channel: &Channel, shared: &Shared, id: &str, asked: &Value) -> bool {
    let refuse = |code: &'static str| async move {
        say(channel, json!({ "t": "err", "code": code })).await;
        until_end(channel).await
    };
    if shared.open.fetch_add(1, Ordering::Relaxed) >= MOST_OPEN {
        shared.open.fetch_sub(1, Ordering::Relaxed);
        return refuse("busy").await;
    }
    let _counted = Counted(shared.open.clone());
    let service = load_state().ok().and_then(|s| s.services.into_iter().find(|x| x.id == id));
    if let Some((service, mut spec)) = service.as_ref().and_then(|s| service_terminal(&s.url).map(|t| (s, t))) {
        spec.dir = service.dir.clone();
        return terminal(channel, shared, service, &spec, asked).await;
    }
    let Some((service, (host, port))) = service.and_then(|s| service_target(&s.url).map(|t| (s, t))) else {
        return refuse("unknown").await;
    };
    // The device may give up while the service is still being reached.
    let connecting = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect((host.as_str(), port)));
    tokio::pin!(connecting);
    let tcp = tokio::select! {
        made = &mut connecting => made,
        alive = until_end(channel) => return alive,
    };
    let tcp = match tcp {
        Ok(Ok(tcp)) => tcp,
        Ok(Err(e)) => {
            log!("services: {} cannot be reached at {host}:{port}: {e}", service.name);
            return refuse("unreachable").await;
        }
        Err(_) => {
            log!("services: {} did not answer at {host}:{port}", service.name);
            return refuse("unreachable").await;
        }
    };
    let _ = tcp.set_nodelay(true);
    if shared.seen.lock().unwrap().insert(service.id.clone()) {
        log!("services: {} opened {}", shared.device, service.name);
    }
    say(channel, json!({ "t": "ok" })).await;

    let (mut from_service, mut to_service) = tcp.into_split();
    // What the service sends goes to the device. Sending waits when the device cannot keep up,
    // and then so does the reading.
    let mut down = {
        let channel = channel.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; CHUNK];
            loop {
                match from_service.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if channel.send(BytesMut::from(&buf[..n])).await.is_err() {
                            return;
                        }
                    }
                }
            }
            say(&channel, json!({ "t": "eof" })).await;
        })
    };
    // What the device sends goes to the service.
    let mut open = true;
    let mut alive = false;
    while let Some(event) = channel.poll().await {
        match event {
            DataChannelEvent::OnMessage(msg) if !msg.is_string => {
                // A service that has stopped listening, or takes nothing for half a minute:
                // what still comes is dropped, so the device's "end" is always read.
                if open && !matches!(tokio::time::timeout(Duration::from_secs(30), to_service.write_all(&msg.data)).await, Ok(Ok(()))) {
                    open = false;
                }
            }
            DataChannelEvent::OnMessage(msg) => match talk(&msg).as_ref().and_then(|v| v["t"].as_str()) {
                Some("eof") if open => {
                    let _ = to_service.shutdown().await;
                    open = false;
                }
                Some("end") => {
                    alive = true;
                    break;
                }
                _ => {}
            },
            DataChannelEvent::OnClose => break,
            _ => {}
        }
    }
    // The reading is stopped, and is known to have stopped, before the caller says "end":
    // not one byte of this connection may follow that.
    down.abort();
    let _ = (&mut down).await;
    alive
}

/// A device looking at a terminal, from "open" to its "end". The terminal itself stays.
///
///   device → computer   {"t":"open","id":…,"cols":…,"rows":…}
///                       binary                    what is typed
///                       {"t":"size","cols":…,"rows":…}
///                       {"t":"kill"}              ends the terminal for good
///   computer → device   binary                    what the program writes
///                       {"t":"eof"}               the terminal has ended
async fn terminal(channel: &Channel, shared: &Shared, service: &Service, spec: &TerminalSpec, asked: &Value) -> bool {
    let (cols, rows) = term::size_of(asked);
    let (term, seen, mut out) = match term::attach(&service.id, &service.name, spec, cols, rows) {
        Ok(found) => found,
        Err(code) => {
            say(channel, json!({ "t": "err", "code": code })).await;
            return until_end(channel).await;
        }
    };
    if shared.seen.lock().unwrap().insert(service.id.clone()) {
        log!("services: {} opened {}", shared.device, service.name);
    }
    // The device's terminal keeps its history differently next to a Windows console.
    say(channel, json!({ "t": "ok", "os": std::env::consts::OS })).await;
    // First what was on the screen before, then what comes now.
    let again = !seen.is_empty();
    let mut down = {
        let channel = channel.clone();
        tokio::spawn(async move {
            for piece in seen.chunks(CHUNK) {
                if channel.send(BytesMut::from(piece)).await.is_err() {
                    return;
                }
            }
            loop {
                match out.recv().await {
                    Ok(bytes) if bytes.is_empty() => break,
                    Ok(bytes) => {
                        for piece in bytes.chunks(CHUNK) {
                            if channel.send(BytesMut::from(piece)).await.is_err() {
                                return;
                            }
                        }
                    }
                    // A device that cannot keep up misses a piece; the program draws on.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
            say(&channel, json!({ "t": "eof" })).await;
        })
    };
    // A program that fills the screen is asked to draw it once more for the newcomer.
    if again {
        term.redraw();
    }
    let mut alive = false;
    while let Some(event) = channel.poll().await {
        match event {
            DataChannelEvent::OnMessage(msg) if !msg.is_string => term.keys(&msg.data),
            DataChannelEvent::OnMessage(msg) => {
                let Some(v) = talk(&msg) else { continue };
                match v["t"].as_str().unwrap_or("") {
                    "size" => {
                        let (cols, rows) = term::size_of(&v);
                        term.size(cols, rows);
                    }
                    "kill" => term.kill(),
                    "end" => {
                        alive = true;
                        break;
                    }
                    _ => {}
                }
            }
            DataChannelEvent::OnClose => break,
            _ => {}
        }
    }
    down.abort();
    let _ = (&mut down).await;
    alive
}

/// One device's use of the services, from its request to the end of its connection.
pub async fn session(ctx: &Arc<Ctx>, cid: &str, device: &str, device_pub: &[u8], nc: &str, mut rx: mpsc::UnboundedReceiver<Value>) -> Result<()> {
    #[cfg(target_os = "linux")]
    gate::refresh_options().await;
    let servers = ctx.ice_servers().await;
    let ways = ways(&servers).await;
    let patience = ways.patience();
    let quantum_safe = nc.starts_with(QUANTUM_SAFE);
    let setting_engine = ways.setting_engine(quantum_safe);
    let mut config = RTCConfigurationBuilder::new().with_ice_servers(ways.ice);
    if std::env::var("KARST_RELAY").is_ok() {
        config = config.with_ice_transport_policy(rtc::peer_connection::configuration::RTCIceTransportPolicy::Relay);
    }
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let pc = PeerConnectionBuilder::new()
        .with_configuration(config.build())
        .with_setting_engine(setting_engine)
        .with_handler(Arc::new(Handler(ev_tx)))
        // Reading from a service waits when this much is still on its way to the device.
        .with_data_channel_send_buffer_limit(256 * 1024)
        .with_udp_addrs(vec![format!("{}:0", local_ip())])
        .build()
        .await?;
    let result = run(ctx, cid, device, device_pub, nc, &mut rx, &mut ev_rx, &pc, servers, patience).await;
    let _ = pc.close().await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn run(
    ctx: &Arc<Ctx>,
    cid: &str,
    device: &str,
    device_pub: &[u8],
    nc: &str,
    rx: &mut mpsc::UnboundedReceiver<Value>,
    ev_rx: &mut mpsc::UnboundedReceiver<Ev>,
    pc: &impl PeerConnection,
    servers: Value,
    patience: Duration,
) -> Result<()> {
    let control = pc.create_data_channel("svc", None).await?;
    let offer = pc.create_offer(None).await?;
    pc.set_local_description(offer).await?;
    // Channels the device opens while the addresses are still being gathered must not be lost.
    let mut early: Vec<Ev> = Vec::new();
    let gathered = async {
        while let Some(ev) = ev_rx.recv().await {
            match ev {
                Ev::Gathered => break,
                other => early.push(other),
            }
        }
    };
    let _ = tokio::time::timeout(patience, gathered).await;
    let offer = pc.local_description().await.ok_or_else(|| anyhow!("no offer"))?;
    let nh = hex::encode(rand::random::<[u8; 16]>());
    let text = offer_text(nc, &nh, &offer.sdp);
    ctx.send_to(cid, json!({ "t": "offer", "sdp": offer.sdp, "ice": servers, "nh": nh, "pq": nc.starts_with(QUANTUM_SAFE), "sig": sign(&ctx.id.key, &text) }));

    let answer = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match rx.recv().await {
                Some(m) if m["t"] == "answer" => break Ok(m),
                Some(m) if m["t"] == "bye" => break Err(anyhow!("cancelled")),
                Some(_) => {}
                None => break Err(anyhow!("cancelled")),
            }
        }
    })
    .await
    .map_err(|_| anyhow!("the device did not answer"))??;
    let sdp = answer["sdp"].as_str().unwrap_or("").to_string();
    let text = format!("karst1|answer|{nh}|{nc}|{}", hex::encode(Sha256::digest(sdp.as_bytes())));
    if !verify(device_pub, &text, answer["sig"].as_str().unwrap_or("")) {
        bail!("the answer was not signed by the paired device");
    }
    // Which addresses the device answers with says as much as those it was offered.
    let theirs = |t: &str| sdp.lines().filter(|l| l.starts_with("a=candidate") && l.contains(&format!(" typ {t}"))).count();
    log!("answered: {} own address(es), {} public, {} by relay", theirs("host"), theirs("srflx"), theirs("relay"));
    pc.set_remote_description(RTCSessionDescription::answer(sdp)?).await?;

    // The control channel: the list goes out when it opens and whenever the device asks.
    let (bye_tx, mut bye_rx) = mpsc::unbounded_channel::<()>();
    let _reader = {
        let control = control.clone();
        Running(tokio::spawn(async move {
            while let Some(event) = control.poll().await {
                match event {
                    DataChannelEvent::OnOpen => {
                        let _ = control.send_text(&listing()).await;
                    }
                    DataChannelEvent::OnMessage(msg) => {
                        let Ok(v) = serde_json::from_slice::<Value>(&msg.data) else { continue };
                        match v["t"].as_str().unwrap_or("") {
                            "ls" => {
                                let _ = control.send_text(&listing()).await;
                            }
                            "ping" => {
                                let _ = control.send_text(&json!({ "t": "pong", "n": v["n"] }).to_string()).await;
                            }
                            "bye" => {
                                let _ = bye_tx.send(());
                            }
                            _ => {}
                        }
                    }
                    DataChannelEvent::OnClose => break,
                    _ => {}
                }
            }
            let _ = bye_tx.send(());
        }))
    };

    let mut pipes: JoinSet<()> = JoinSet::new();
    let shared = Shared { device: device.to_string(), seen: Default::default(), open: Default::default() };
    let mut connected = false;
    let mut lost_since: Option<tokio::time::Instant> = None;
    let started = tokio::time::Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut ticks = 0u32;
    let mut early = early.into_iter();
    loop {
        // What came in during the gathering first, then what comes in now.
        let ev = match early.next() {
            Some(ev) => Some(ev),
            None => tokio::select! {
                ev = ev_rx.recv() => match ev {
                    Some(ev) => Some(ev),
                    None => return Ok(()),
                },
                m = rx.recv() => match m {
                    Some(m) if m["t"] == "bye" => return Ok(()),
                    Some(_) => None,
                    None => return Ok(()),
                },
                _ = bye_rx.recv() => return Ok(()),
                // Finished connections are cleared away as they end.
                Some(_) = pipes.join_next(), if !pipes.is_empty() => None,
                _ = tick.tick() => {
                    ticks += 1;
                    if !connected && started.elapsed() > Duration::from_secs(40) {
                        bail!("no connection could be made");
                    }
                    if lost_since.is_some_and(|t| t.elapsed() > Duration::from_secs(20)) {
                        bail!("the connection was lost");
                    }
                    // A computer that is being used this way must not fall asleep.
                    if connected && ticks % 6 == 0 {
                        input::stay_awake_quietly();
                    }
                    None
                }
            },
        };
        match ev {
            Some(Ev::State(state)) => match state {
                RTCPeerConnectionState::Connected => {
                    if !connected {
                        log!("services: {device} is connected, secured with {}{}", handshake(pc).await, if nc.starts_with(QUANTUM_SAFE) { ", quantum-safe key exchange" } else { "" });
                    }
                    connected = true;
                    lost_since = None;
                }
                RTCPeerConnectionState::Disconnected => lost_since = Some(tokio::time::Instant::now()),
                RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => return Ok(()),
                _ => {}
            },
            Some(Ev::Channel(channel)) => {
                // Any other channel, and one too many, is left alone: not served, not closed.
                if pipes.len() < MOST_CHANNELS && channel.label().await.is_ok_and(|l| l == "tcp") {
                    pipes.spawn(serve(channel, shared.clone()));
                }
            }
            Some(Ev::Gathered) | None => {}
        }
    }
}
