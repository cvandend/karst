//! One remote session: the screen, sound and files of this computer for one paired device.

use super::*;

pub(super) async fn session(ctx: &Arc<Ctx>, cid: &str, device_pub: &[u8], nc: &str, mut rx: mpsc::UnboundedReceiver<Value>) -> Result<()> {
    let servers = ctx.ice_servers().await;

    let feedback = |typ: &str, parameter: &str| RTCPFeedback::default().with_typ(typ.into()).with_parameter(parameter.into());
    let codec = RTCRtpCodec::default()
        .with_mime_type(MIME_TYPE_H264.to_owned())
        .with_clock_rate(90000)
        .with_sdp_fmtp_line("level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".to_owned())
        .with_rtcp_feedback(vec![feedback("goog-remb", ""), feedback("ccm", "fir"), feedback("nack", ""), feedback("nack", "pli")]);
    let mut media_engine = MediaEngine::default();
    media_engine.register_codec(
        RTCRtpCodecParameters::default().with_rtp_codec(codec.clone()).with_payload_type(PAYLOAD_TYPE),
        RtpCodecKind::Video,
    )?;
    // Sound has a track of its own. Nothing is sent on it until the phone asks for sound.
    let sound_codec = RTCRtpCodec::default()
        .with_mime_type(MIME_TYPE_OPUS.to_owned())
        .with_clock_rate(sound::RATE)
        .with_channels(2)
        .with_sdp_fmtp_line(sound::FMTP.to_owned());
    media_engine.register_codec(
        RTCRtpCodecParameters::default().with_rtp_codec(sound_codec.clone()).with_payload_type(sound::PAYLOAD_TYPE),
        RtpCodecKind::Audio,
    )?;
    // With the built-in capture the phone reports on every packet, an estimator turns that
    // into what the connection carries, and the packets are let out at that pace.
    let mut registry = Registry::new();
    let mut estimate = None;
    if video::built_in() {
        let (estimator, published) = feedback::Published::new(Gcc::new(video::begin(&B64.encode(device_pub)), video::LEAST, video::MOST));
        registry = configure_congestion_control(registry, estimator, CongestionFeedback::Twcc, &mut media_engine)?;
        estimate = Some(published);
    }
    let registry = register_default_interceptors(registry, &mut media_engine)?;
    let registry = registry.with(Slot::App.wire_side(1), feedback::KeyRequests::default());
    // For tests: a slow connection, right next to the wire.
    let registry = match line::Line::wanted() {
        Some(line) => registry.with(Slot::Wire.app_side(1), line),
        None => registry,
    };
    delay::clear();
    let ways = ways(&servers).await;
    let relay = ways.ice.iter().any(|s| s.urls.iter().any(|u| u.starts_with("turn")));
    if ways.streams {
        log!("ways through: UDP gets no answer here, so {}", if relay { "by relay over TCP and TLS" } else { "direct only" });
    } else {
        log!("ways through: direct{}", if relay { " and by relay" } else { " only" });
    }
    let patience = ways.patience();
    let quantum_safe = nc.starts_with(QUANTUM_SAFE);
    let setting_engine = ways.setting_engine(quantum_safe);
    let mut config = RTCConfigurationBuilder::new().with_ice_servers(ways.ice);
    // KARST_RELAY=1 allows nothing but the relay, to find out whether it works.
    if std::env::var("KARST_RELAY").is_ok() {
        config = config.with_ice_transport_policy(rtc::peer_connection::configuration::RTCIceTransportPolicy::Relay);
    }
    let config = config.build();

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let ssrc: u32 = rand::random();
    let track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
        "karst".into(),
        "screen".into(),
        "screen".into(),
        RtpCodecKind::Video,
        vec![RTCRtpEncodingParameters::default()
            .with_rtp_coding_parameters(RTCRtpCodingParameters::default().with_ssrc(ssrc))
            .with_codec(codec)],
    )));
    let sound_ssrc: u32 = rand::random();
    let sound_track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
        "karst".into(),
        "sound".into(),
        "sound".into(),
        RtpCodecKind::Audio,
        vec![RTCRtpEncodingParameters::default()
            .with_rtp_coding_parameters(RTCRtpCodingParameters::default().with_ssrc(sound_ssrc))
            .with_codec(sound_codec)],
    )));
    let pc = PeerConnectionBuilder::new()
        .with_configuration(config)
        .with_setting_engine(setting_engine)
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .with_handler(Arc::new(Handler(ev_tx)))
        // Sending a file waits when this much of it is still on its way.
        .with_data_channel_send_buffer_limit(128 * 1024)
        .with_udp_addrs(vec![format!("{}:0", local_ip())])
        .build()
        .await?;
    let pc = Arc::new(pc);
    let result = run(ctx, cid, device_pub, nc, &mut rx, &mut ev_rx, &*pc, track, ssrc, (sound_track, sound_ssrc), servers, estimate, patience).await;
    let _ = pc.close().await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn run(
    ctx: &Arc<Ctx>,
    cid: &str,
    device_pub: &[u8],
    nc: &str,
    rx: &mut mpsc::UnboundedReceiver<Value>,
    ev_rx: &mut mpsc::UnboundedReceiver<Ev>,
    pc: &impl PeerConnection,
    track: Arc<TrackLocalStaticRTP>,
    ssrc: u32,
    sound_track: (Arc<TrackLocalStaticRTP>, u32),
    servers: Value,
    estimate: Option<Arc<feedback::Estimate>>,
    patience: Duration,
) -> Result<()> {
    pc.add_track(track.clone() as Arc<dyn TrackLocal>).await?;
    pc.add_track(sound_track.0.clone() as Arc<dyn TrackLocal>).await?;
    let mut sound: Option<sound::Sound> = None;
    // Files travel on a channel of their own, so a large one never holds the mouse up. It is
    // made first: a phone that knows of one channel only keeps the last it hears of.
    let files = tokio::spawn(files::serve(pc.create_data_channel("files", None).await?));
    let channel = pc.create_data_channel("input", None).await?;

    let offer = pc.create_offer(None).await?;
    pc.set_local_description(offer).await?;
    // All addresses go into the offer itself, so that the signature covers them too.
    let gathered = async {
        while let Some(ev) = ev_rx.recv().await {
            if matches!(ev, Ev::Gathered) {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(patience, gathered).await;
    let offer = pc.local_description().await.ok_or_else(|| anyhow!("no offer"))?;
    // Which addresses the phone is offered says a lot when a connection cannot be made.
    let kinds = |t: &str| offer.sdp.lines().filter(|l| l.starts_with("a=candidate") && l.contains(&format!(" typ {t}"))).count();
    log!("offered: {} own address(es), {} public, {} by relay", kinds("host"), kinds("srflx"), kinds("relay"));
    let nh = hex::encode(rand::random::<[u8; 16]>());
    let text = offer_text(nc, &nh, &offer.sdp);
    ctx.send_to(cid, json!({ "t": "offer", "sdp": offer.sdp, "ice": servers, "nh": nh, "pq": nc.starts_with(QUANTUM_SAFE), "sig": sign(&ctx.id.key, &text) }));

    let answer = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match rx.recv().await {
                Some(m) if m["t"] == "answer" => break Ok(m),
                Some(m) if m["t"] == "replaced" || m["t"] == "bye" => break Err(anyhow!("cancelled")),
                Some(_) => {}
                None => break Err(anyhow!("cancelled")),
            }
        }
    })
    .await
    .map_err(|_| anyhow!("the phone did not answer"))??;
    let sdp = answer["sdp"].as_str().unwrap_or("").to_string();
    let text = format!("karst1|answer|{nh}|{nc}|{}", hex::encode(Sha256::digest(sdp.as_bytes())));
    if !verify(device_pub, &text, answer["sig"].as_str().unwrap_or("")) {
        bail!("the answer was not signed by the paired phone");
    }
    // Which addresses the device answers with says as much as those it was offered.
    let theirs = |t: &str| sdp.lines().filter(|l| l.starts_with("a=candidate") && l.contains(&format!(" typ {t}"))).count();
    log!("answered: {} own address(es), {} public, {} by relay", theirs("host"), theirs("srflx"), theirs("relay"));
    pc.set_remote_description(RTCSessionDescription::answer(sdp)?).await?;

    // Input and screen information travel over the data channel.
    let (open_tx, mut open_rx) = mpsc::unbounded_channel::<()>();
    let (bye_tx, mut bye_rx) = mpsc::unbounded_channel::<()>();
    let (set_tx, mut set_rx) = mpsc::unbounded_channel::<Value>();
    let reader = {
        let channel = channel.clone();
        tokio::spawn(async move {
            while let Some(event) = channel.poll().await {
                match event {
                    DataChannelEvent::OnOpen => {
                        let _ = open_tx.send(());
                    }
                    DataChannelEvent::OnMessage(msg) => {
                        if let Ok(v) = serde_json::from_slice::<Value>(&msg.data) {
                            if v["t"] == "bye" {
                                let _ = bye_tx.send(());
                            } else if v["t"] == "ph" {
                                // The phone's own share of the delay.
                                delay::phone(v["held"].as_u64().unwrap_or(0) as u32, v["tap"].as_u64().unwrap_or(0) as u32, &v);
                            } else if v["t"] == "ping" {
                                // Sent straight back: the phone times the way there and back.
                                let _ = channel.send_text(&json!({ "t": "pong", "n": v["n"] }).to_string()).await;
                            } else if matches!(v["t"].as_str(), Some("set" | "clip" | "wins" | "win")) {
                                let _ = set_tx.send(v);
                            } else {
                                input::handle(&v);
                            }
                        }
                    }
                    DataChannelEvent::OnClose => break,
                    _ => {}
                }
            }
        })
    };

    let mut video: Option<video::Stream> = None;
    let mut quality = video::Quality::Auto;
    let key_wanted: video::KeyWanted = Default::default();
    let mut key_listener: Option<tokio::task::JoinHandle<()>> = None;
    let mut last_info = video::Info::default();
    let mut last_delays = delay::Delays::default();
    let mut busiest = 0u32;
    let mut slowest = delay::Delays::default();
    let mut key_frames = 0u32;
    let (clip_tx, mut clip_rx) = mpsc::unbounded_channel::<String>();
    let mut share = false;
    let mut last_on = (false, false);
    let mut on_due = 0u32;
    let mut cursor = tokio::time::interval(Duration::from_millis(50));
    let mut last_cursor = ((-1, -1), 0u8);
    screens::session(true);
    let mut last_screens = (String::new(), screens::shown());
    let mut display = input::has_display();
    let mut last_size = ((0, 0), display, (true, true));
    let mut ticks = 0u32;
    let mut desktop = input::desktop_generation();
    let mut is_open = false;
    let mut lost_since: Option<tokio::time::Instant> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    let mut connected = false;
    let result = loop {
        tokio::select! {
            ev = ev_rx.recv() => match ev {
                Some(Ev::State(state)) => {
                    log!("connection: {state}");
                    match state {
                        RTCPeerConnectionState::Connected => {
                            if !connected {
                                log!("secured with {}{}", handshake(pc).await, if nc.starts_with(QUANTUM_SAFE) { ", quantum-safe key exchange" } else { "" });
                            }
                            connected = true;
                            lost_since = None;
                            if video.is_none() {
                                video = Some(video::Stream::start(track.clone(), ssrc, estimate.is_some()).await?);
                            }
                            if key_listener.is_none() {
                                // The phone says so when it has lost too much of the picture.
                                let (track, wanted) = (track.clone(), key_wanted.clone());
                                key_listener = Some(tokio::spawn(async move {
                                    while let Some(TrackLocalEvent::OnRtcpPacket(_)) = track.poll().await {
                                        wanted.store(true, Ordering::Relaxed);
                                    }
                                }));
                            }
                        }
                        RTCPeerConnectionState::Disconnected => lost_since = Some(tokio::time::Instant::now()),
                        RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => break Ok(()),
                        _ => {}
                    }
                }
                Some(_) => {}
                None => break Ok(()),
            },
            m = rx.recv() => match m {
                Some(m) if m["t"] == "replaced" => {
                    // The phone that is pushed aside hears why, so it does not try to come back.
                    let _ = channel.send_text(&json!({ "t": "end", "why": "replaced" }).to_string()).await;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    break Ok(());
                }
                Some(m) if m["t"] == "bye" => break Ok(()),
                Some(_) => {}
                None => break Ok(()),
            },
            Some(()) = open_rx.recv() => is_open = true,
            Some(()) = bye_rx.recv() => break Ok(()),
            Some(text) = clip_rx.recv() => {
                if share && is_open {
                    let _ = channel.send_text(&json!({ "t": "clip", "s": text }).to_string()).await;
                }
            }
            Some(v) = set_rx.recv() => {
                if v["t"] == "wins" {
                    let list: Vec<Value> = win::list().into_iter().map(|w| json!({ "id": w.id.to_string(), "n": w.title, "app": w.app })).collect();
                    let _ = channel.send_text(&json!({ "t": "wins", "list": list }).to_string()).await;
                    continue;
                }
                if v["t"] == "win" {
                    // One window alone, in the proportions of the phone; or back to everything.
                    let id = v["id"].as_str().and_then(|s| s.parse::<isize>().ok()).unwrap_or(0);
                    let shown = id != 0 && win::show(id, v["w"].as_i64().unwrap_or(9) as i32, v["h"].as_i64().unwrap_or(16) as i32);
                    if !shown { win::restore(); }
                    // The window needs a moment to arrive where it was sent.
                    if shown { tokio::time::sleep(Duration::from_millis(150)).await; }
                    input::set_view(if shown { win::area() } else { None });
                    if input::view().is_none() { win::restore(); }
                    let _ = channel.send_text(&json!({ "t": "win", "id": if input::view().is_some() { id.to_string() } else { "0".into() } }).to_string()).await;
                    log!("window mode: {}", if input::view().is_some() { "one window" } else { "the whole desktop" });
                    continue;
                }
                if v["t"] == "clip" {
                    if share { if let Some(s) = v["s"].as_str() { clip::set(s); } }
                    continue;
                }
                // Someone who is being helped keeps their own mouse, keyboard and screen.
                let helping = support::ON.load(Ordering::Relaxed);
                if let Some(on) = v["block"].as_bool() { if !helping { guard::set_block(on); on_due = ticks + 8; } }
                if let Some(on) = v["dark"].as_bool() { if !helping { guard::set_dark(on); on_due = ticks + 8; } }
                if let Some(on) = v["clip"].as_bool() {
                    share = on;
                    if on { clip::watch(clip_tx.clone()); } else { clip::unwatch(); }
                }
                if let Some(on) = v["sound"].as_bool() {
                    if on && sound::available() {
                        if sound.is_none() {
                            log!("sound: on");
                            sound = Some(sound::start(sound_track.0.clone(), sound_track.1));
                        }
                    } else if sound.take().is_some() {
                        log!("sound: off");
                    }
                }
                if let Some(q) = v["q"].as_str() {
                    quality = video::Quality::from(q);
                    log!("video: quality set to {}", quality.name());
                }
                if let Some(hide) = v["wall"].as_bool() {
                    desk::wallpaper(hide);
                }
                if let (Some(w), Some(h)) = (v["w"].as_u64(), v["h"].as_u64()) {
                    // The phone hears of the new size the same way it hears of any other.
                    desk::set_resolution(w as u32, h as u32);
                }
                if let Some(id) = v["screen"].as_u64() {
                    if screens::choose(id as u32) {
                        log!("screen: now showing screen {id}");
                        last_screens = (String::new(), id as u32);
                        if let Some(v) = video.as_mut() { v.restart(); }
                    }
                }
            }
            _ = cursor.tick() => {
                if !connected && tokio::time::Instant::now() > deadline { break Err(anyhow!("no connection could be made")); }
                if lost_since.is_some_and(|t| t.elapsed() > Duration::from_secs(12)) { break Ok(()); }
                // The sign-in screen and the normal desktop each need a capture of their own.
                if desktop != input::desktop_generation() {
                    desktop = input::desktop_generation();
                    if let Some(v) = video.as_mut() { v.restart(); }
                }
                if let Some(v) = video.as_mut() {
                    v.check().await;
                    if key_wanted.swap(false, Ordering::Relaxed) { v.key(); }
                    if let Some(e) = estimate.as_ref() {
                        // A key frame is a burst; what it does to the timing is not the connection's doing.
                        let keys = v.key_frames();
                        if keys != key_frames { key_frames = keys; e.burst(); }
                        v.steer(e.bitrate(), quality);
                    }
                }
                if !is_open { continue }
                ticks += 1;
                if ticks % 20 == 10 {
                    // Once a second: what is being sent, for the phone's session information.
                    if let Some(v) = video.as_mut() {
                        let info = v.info();
                        if let Some(e) = estimate.as_ref() { e.offer(info.kbps as f64 * 1000.0); }
                        let est = estimate.as_ref().map(|e| (e.bitrate() / 1000.0) as u32).unwrap_or(0);
                        // Once the estimate has had time to find its level, it is noted for next time.
                        if ticks > 300 && ticks % 100 == 10 {
                            if let Some(e) = estimate.as_ref() {
                                video::carried(e.bitrate());
                            }
                        }
                        // Every ten seconds the log says how the picture is doing, to look into a
                        // slow session afterwards.
                        busiest = busiest.max(info.kbps);
                        let delays = delay::take();
                        slowest.worst(&delays);
                        let trace = std::env::var("KARST_TRACE").ok();
                        let often = trace.as_deref() == Some("2");
                        if often || ticks % 200 == 10 {
                            let loss = estimate.as_ref().map(|e| e.loss() * 100.0).unwrap_or(0.0);
                            let largest = video::largest();
                            if often || trace.is_some() || busiest > 20 {
                                log!("video: {} x {}, up to {} kbit/s, {} fps, connection about {est} kbit/s, {loss:.1} % lost, largest picture {} kB{}", info.width, info.height, busiest, info.fps, largest.0 / 1000, if largest.1 { " (a key frame)" } else { "" });
                                log!("delay: at worst {} ms to make a picture, {} ms until it had left (a packet waited up to {} ms), {} ms to the phone and back, {} ms in the phone, {} ms for a tap to arrive", slowest.making, slowest.leaving, slowest.waiting, slowest.line, slowest.phone, slowest.tap);
                                if let Some(parts) = delay::phone_parts() { log!("phone: at worst {parts}"); }
                            }
                            busiest = 0;
                            slowest = delay::Delays::default();
                        }
                        if info != last_info || delays != last_delays {
                            let _ = channel.send_text(&json!({ "t": "st", "enc": info.encoder, "w": info.width, "h": info.height, "kbps": info.kbps, "fps": info.fps, "est": est, "q": quality.name(), "behind": delays.behind(), "dm": delays.making, "dl": delays.leaving, "dw": delays.waiting, "dn": delays.line, "dp": delays.phone, "dt": delays.tap }).to_string()).await;
                            last_info = info;
                            last_delays = delays;
                        }
                    }
                }
                // The switches on the phone show what is really so.
                let on = (guard::blocked(), guard::darkened());
                if on != last_on || ticks == on_due {
                    last_on = on;
                    let _ = channel.send_text(&json!({ "t": "on", "block": on.0, "dark": on.1 }).to_string()).await;
                }
                // In window mode the picture follows the window; when it is closed or put away,
                // the phone gets the whole desktop back.
                if win::shown().is_some() {
                    let area = win::area();
                    if area != input::view() {
                        input::set_view(area);
                        if area.is_none() {
                            win::restore();
                            let _ = channel.send_text(&json!({ "t": "win", "id": "0" }).to_string()).await;
                            log!("window mode: the window is gone, back to the whole desktop");
                        }
                    }
                }
                if ticks % 20 == 0 {
                    screens::keep();
                    display = input::has_display();
                    // A monitor that is switched on or off changes the choice the phone has,
                    // and may take away the screen it was showing.
                    let now = (serde_json::Value::from(screens::json()).to_string(), screens::shown());
                    if now != last_screens {
                        if now.1 != last_screens.1 { if let Some(v) = video.as_mut() { v.restart(); } }
                        last_screens = now;
                        last_size.0 = (0, 0);
                    }
                }
                if ticks % 100 == 1 { input::stay_awake(); }
                let size = (input::screen_size(), display, input::access());
                if size != last_size {
                    // A screen that appears or goes away changes how the capture has to be made.
                    if size.1 != last_size.1 { if let Some(v) = video.as_mut() { v.restart(); } }
                    last_size = size;
                    let (modes, _) = desk::resolutions();
                    let mut can = if support::ON.load(Ordering::Relaxed) { vec!["clip", "files"] } else { vec!["block", "dark", "clip", "files"] };
                    if video::built_in() && win::AVAILABLE { can.push("win"); }
                    if guard::can_sas() { can.push("cad"); }
                    if sound::available() { can.push("sound"); }
                    let _ = channel.send_text(&json!({ "t": "scr", "w": size.0.0, "h": size.0.1, "display": display, "modes": modes, "screens": screens::json(), "screen": screens::shown(), "can": can, "os": std::env::var("KARST_TEST_OS").unwrap_or_else(|_| std::env::consts::OS.to_string()), "mac": own_macs(), "net": network_id(), "relay": ctx.server, "noscreen": !size.2.0, "nokeys": !size.2.1 }).to_string()).await;
                }
                // The phone draws the pointer itself; it needs to know where it is and its shape.
                // The move number is read first: the position is then at least as new as it.
                let seen = input::last_move();
                let (left, top) = input::view().map(|v| (v.0, v.1)).unwrap_or_else(|| { let s = input::shown_screen(); (s.0, s.1) });
                let at = input::cursor_pos();
                let pos = ((at.0 - left, at.1 - top), input::cursor_kind());
                if pos != last_cursor {
                    last_cursor = pos;
                    let _ = channel.send_text(&json!({ "t": "cur", "x": pos.0.0, "y": pos.0.1, "k": pos.1, "n": seen }).to_string()).await;
                }
            }
        }
    };
    reader.abort();
    files.abort();
    if let Some(k) = key_listener { k.abort(); }
    win::restore();
    input::set_view(None);
    desk::restore();
    screens::session(false);
    guard::release();
    clip::unwatch();
    drop(video);
    result
}
