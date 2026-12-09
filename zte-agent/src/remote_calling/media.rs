use super::{
    audio::{self, AudioBridge},
    audio_pipeline::{
        smooth_edge, AdaptiveJitterBuffer, AudioCodecKind, DownlinkEncoder, PlayoutFrame,
        UplinkDecoder, VoiceDsp, FRAME_BYTES, FRAME_SAMPLES, MAX_OPUS_BYTES,
    },
    recordings::RecordingSink,
};
#[cfg(test)]
use super::codec;
use async_trait::async_trait;
use bytes::Bytes;
use serde_json::{json, Value};
use std::any::Any;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;
use webrtc::api::{
    interceptor_registry::register_default_interceptors, media_engine::MediaEngine,
    setting_engine::SettingEngine, APIBuilder,
};
use webrtc::ice::mdns::MulticastDnsMode;
use webrtc::ice_transport::{ice_candidate::RTCIceCandidateInit, ice_server::RTCIceServer};
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::{
    configuration::RTCConfiguration,
    peer_connection_state::RTCPeerConnectionState,
    policy::{bundle_policy::RTCBundlePolicy, rtcp_mux_policy::RTCRtcpMuxPolicy},
    sdp::session_description::RTCSessionDescription,
    RTCPeerConnection,
};
use webrtc::rtp::{header::Extension, packet::Packet};
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType,
};
use webrtc::track::track_local::{TrackLocal, TrackLocalContext, TrackLocalWriter};

pub type Failure = (Uuid, &'static str);

/// Incoming decoded RTP frame pushed from `on_track` into the uplink jitter buffer.
#[derive(Debug)]
pub(crate) struct InboundRtp {
    pub codec: AudioCodecKind,
    pub seq: u16,
    pub payload: Vec<u8>,
    pub received_at: Instant,
}

#[derive(Clone)]
enum AudioMode {
    Early,
    Active(Option<RecordingSink>),
}

impl AudioMode {
    fn is_active(&self) -> bool {
        matches!(self, Self::Active(_))
    }
}

struct BoundOutput {
    binding_id: String,
    codec: AudioCodecKind,
    payload_type: u8,
    ssrc: u32,
    write_stream: Arc<dyn TrackLocalWriter + Send + Sync>,
    paused: Arc<portable_atomic::AtomicBool>,
    hdr_ext_ids: Vec<Extension>,
    seq: u16,
    timestamp: u32,
    first_packet: bool,
}

/// Outbound WebRTC audio track that negotiates Opus first (with In-Band FEC and low-latency
/// 48 kHz RTP clock) and automatically falls back to PCMU if a remote peer only supports G.711.
pub struct AdaptiveAudioTrack {
    id: String,
    stream_id: String,
    bound: std::sync::Mutex<Option<BoundOutput>>,
    codec_tx: watch::Sender<Option<AudioCodecKind>>,
    codec_rx: watch::Receiver<Option<AudioCodecKind>>,
}

impl AdaptiveAudioTrack {
    pub fn new(id: String, stream_id: String) -> Self {
        let (codec_tx, codec_rx) = watch::channel(None);
        Self {
            id,
            stream_id,
            bound: std::sync::Mutex::new(None),
            codec_tx,
            codec_rx,
        }
    }

    pub fn negotiated_codec(&self) -> Option<AudioCodecKind> {
        *self.codec_rx.borrow()
    }

    pub async fn write_encoded(
        &self,
        expected_codec: AudioCodecKind,
        payload: &[u8],
    ) -> Result<(), &'static str> {
        let (writer, pkt) = {
            let mut guard = self.bound.lock().unwrap();
            let Some(bound) = guard.as_mut() else {
                return Ok(());
            };
            if bound.paused.load(Ordering::SeqCst) {
                return Ok(());
            }
            if bound.codec != expected_codec {
                return Err("codec_mismatch");
            }
            let marker = bound.first_packet;
            bound.first_packet = false;
            let seq = bound.seq;
            bound.seq = bound.seq.wrapping_add(1);
            let ts = bound.timestamp;
            bound.timestamp = bound.timestamp.wrapping_add(bound.codec.rtp_frame_ticks());
            let mut pkt = Packet {
                header: webrtc::rtp::header::Header {
                    version: 2,
                    marker,
                    payload_type: bound.payload_type,
                    sequence_number: seq,
                    timestamp: ts,
                    ssrc: bound.ssrc,
                    ..Default::default()
                },
                payload: Bytes::copy_from_slice(payload),
            };
            if !bound.hdr_ext_ids.is_empty() {
                pkt.header.extension = true;
                pkt.header.extension_profile = 0xBEDE;
                pkt.header.extensions = bound.hdr_ext_ids.clone();
            }
            (bound.write_stream.clone(), pkt)
        };
        writer
            .write_rtp(&pkt)
            .await
            .map_err(|_| "audio_send_failed")?;
        Ok(())
    }

    /// Encode one 20 ms 8 kHz mono PCM16 frame using the negotiated codec and transmit it.
    pub async fn write_pcm(
        &self,
        pcm: &[i16; FRAME_SAMPLES],
        encoder: &mut Option<DownlinkEncoder>,
    ) -> Result<(), &'static str> {
        let Some(kind) = self.negotiated_codec() else {
            return Ok(());
        };
        if encoder.as_ref().map(DownlinkEncoder::kind) != Some(kind) {
            *encoder = Some(DownlinkEncoder::new(kind)?);
        }
        let encoded = encoder.as_mut().unwrap().encode_frame(pcm)?;
        self.write_encoded(kind, encoded).await
    }
}

#[async_trait]
impl TrackLocal for AdaptiveAudioTrack {
    async fn bind(&self, t: &TrackLocalContext) -> webrtc::error::Result<RTCRtpCodecParameters> {
        // Prefer Opus (16-bit transparent voice + In-Band FEC), fall back to PCMU.
        let picked = t
            .codec_parameters()
            .iter()
            .find(|c| c.capability.mime_type.eq_ignore_ascii_case("audio/opus"))
            .map(|c| (AudioCodecKind::Opus, c.clone()))
            .or_else(|| {
                t.codec_parameters()
                    .iter()
                    .find(|c| {
                        c.capability.mime_type.eq_ignore_ascii_case("audio/PCMU")
                            && c.capability.clock_rate == 8000
                    })
                    .map(|c| (AudioCodecKind::Pcmu, c.clone()))
            });

        let Some((codec_kind, matched)) = picked else {
            return Err(webrtc::error::Error::ErrUnsupportedCodec);
        };

        let mut hdr_ext_ids = Vec::new();
        if let Some(id) = t
            .header_extensions()
            .iter()
            .find(|e| e.uri == "urn:ietf:params:rtp-hdrext:sdes:mid")
            .map(|e| e.id as u8)
        {
            if let Some(mid) = t.mid().as_ref() {
                hdr_ext_ids.push(Extension {
                    id,
                    payload: Bytes::copy_from_slice(mid.as_bytes()),
                });
            }
        }

        let seed = Uuid::new_v4().as_u128();
        let initial_seq = (seed & 0xFFFF) as u16;
        let initial_ts = ((seed >> 16) & 0xFFFF_FFFF) as u32;

        {
            let mut guard = self.bound.lock().unwrap();
            *guard = Some(BoundOutput {
                binding_id: t.id(),
                codec: codec_kind,
                payload_type: matched.payload_type,
                ssrc: t.ssrc(),
                write_stream: t.write_stream(),
                paused: t.paused(),
                hdr_ext_ids,
                seq: initial_seq,
                timestamp: initial_ts,
                first_packet: true,
            });
        }
        let _ = self.codec_tx.send(Some(codec_kind));
        Ok(matched)
    }

    async fn unbind(&self, t: &TrackLocalContext) -> webrtc::error::Result<()> {
        let mut guard = self.bound.lock().unwrap();
        if guard.as_ref().is_some_and(|b| b.binding_id == t.id()) {
            *guard = None;
        }
        Ok(())
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn rid(&self) -> Option<&str> {
        None
    }

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn kind(&self) -> RTPCodecType {
        RTPCodecType::Audio
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct Media {
    pub generation: Uuid,
    pub call_id: Uuid,
    /// The phone this connection was negotiated with, when known.
    pub phone: Option<Uuid>,
    pub peer: Arc<RTCPeerConnection>,
    track: Arc<AdaptiveAudioTrack>,
    connected: watch::Receiver<RTCPeerConnectionState>,
    inbound: Arc<tokio::sync::Mutex<mpsc::Receiver<InboundRtp>>>,
    audio: Option<JoinHandle<()>>,
    audio_alive: Arc<AtomicBool>,
    audio_mode: watch::Sender<AudioMode>,
    ringback: Option<JoinHandle<()>>,
    /// When the network's own audio last reached the phone before pickup.
    early_heard: Arc<std::sync::Mutex<Option<Instant>>>,
    tasks: Vec<JoinHandle<()>>,
    audio_ready: watch::Receiver<bool>,
    ready_sender: watch::Sender<bool>,
    failure: mpsc::Sender<Failure>,
    candidates: Vec<RTCIceCandidateInit>,
    wake: Arc<tokio::sync::Notify>,
    closed: AtomicBool,
}

/// One 20 ms 8 kHz PCM16 frame of the CEPT ringback tone: 425 Hz, 1 s on, 4 s off.
fn ringback_pcm(frame: u64) -> [i16; FRAME_SAMPLES] {
    let on = frame % 250 < 50;
    std::array::from_fn(|i| {
        if on {
            let n = (frame * FRAME_SAMPLES as u64 + i as u64) as f64;
            ((2.0 * std::f64::consts::PI * 425.0 * n / 8000.0).sin() * 8000.0) as i16
        } else {
            0
        }
    })
}

/// One 20 ms PCMU frame of the CEPT ringback tone (retained for tests and fallback checks).
#[cfg(test)]
fn ringback_frame(frame: u64) -> [u8; FRAME_SAMPLES] {
    let pcm = ringback_pcm(frame);
    std::array::from_fn(|i| codec::encode(pcm[i]))
}

/// Convert a 20 ms capture chunk to PCM16 samples unless it is completely silent: a modem path
/// that carries no call yet returns zeros far faster than real time.
fn early_pcm(pcm: &[u8]) -> Option<[i16; FRAME_SAMPLES]> {
    let samples = pcm.as_chunks::<2>().0;
    if pcm.len() != FRAME_BYTES || samples.iter().all(|sample| *sample == [0, 0]) {
        return None;
    }
    Some(std::array::from_fn(|i| i16::from_le_bytes(samples[i])))
}

pub fn opus_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: "audio/opus".into(),
        clock_rate: 48000,
        channels: 2,
        sdp_fmtp_line:
            "minptime=10;useinbandfec=1;usedtx=0;maxplaybackrate=16000;sprop-maxcapturerate=16000;maxaveragebitrate=24000"
                .into(),
        ..Default::default()
    }
}

pub fn capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: "audio/PCMU".into(),
        clock_rate: 8000,
        channels: 1,
        ..Default::default()
    }
}

pub async fn peer(ice_servers: Vec<RTCIceServer>) -> Result<Arc<RTCPeerConnection>, &'static str> {
    peer_config(RTCConfiguration {
        ice_servers,
        bundle_policy: RTCBundlePolicy::MaxBundle,
        rtcp_mux_policy: RTCRtcpMuxPolicy::Require,
        ice_candidate_pool_size: 2,
        ..Default::default()
    })
    .await
}

async fn peer_config(mut config: RTCConfiguration) -> Result<Arc<RTCPeerConnection>, &'static str> {
    if config.bundle_policy == RTCBundlePolicy::Unspecified {
        config.bundle_policy = RTCBundlePolicy::MaxBundle;
    }
    if config.rtcp_mux_policy == RTCRtcpMuxPolicy::Unspecified {
        config.rtcp_mux_policy = RTCRtcpMuxPolicy::Require;
    }
    let mut engine = MediaEngine::default();
    // Register Opus first (preferred: 16-bit clarity, In-Band FEC, 65% less bandwidth) and
    // PCMU second as an automatic fallback for older clients/tests.
    engine
        .register_codec(
            RTCRtpCodecParameters {
                capability: opus_capability(),
                payload_type: 111,
                ..Default::default()
            },
            RTPCodecType::Audio,
        )
        .map_err(|_| "codec_registration")?;
    engine
        .register_codec(
            RTCRtpCodecParameters {
                capability: capability(),
                payload_type: 0,
                ..Default::default()
            },
            RTPCodecType::Audio,
        )
        .map_err(|_| "codec_registration")?;
    let registry = register_default_interceptors(Registry::new(), &mut engine)
        .map_err(|_| "media_interceptors")?;
    // The router offers, so it picks the ICE path. Zero acceptance waits nominate the first
    // working path immediately instead of holding back srflx/prflx/relay pairs up to 2 s.
    let mut settings = SettingEngine::default();
    settings.set_host_acceptance_min_wait(Some(Duration::ZERO));
    settings.set_srflx_acceptance_min_wait(Some(Duration::ZERO));
    settings.set_prflx_acceptance_min_wait(Some(Duration::ZERO));
    settings.set_relay_acceptance_min_wait(Some(Duration::ZERO));
    settings.set_ice_multicast_dns_mode(MulticastDnsMode::Disabled);
    settings.set_ice_timeouts(
        Some(Duration::from_secs(5)),
        Some(Duration::from_secs(12)),
        Some(Duration::from_secs(2)),
    );
    settings.set_srtp_replay_protection_window(256);
    let api = APIBuilder::new()
        .with_media_engine(engine)
        .with_interceptor_registry(registry)
        .with_setting_engine(settings)
        .build();
    Ok(Arc::new(
        api.new_peer_connection(config)
            .await
            .map_err(|_| "peer_create")?,
    ))
}

impl Media {
    pub async fn new(
        call_id: Uuid,
        ice_servers: Vec<RTCIceServer>,
        signals: mpsc::Sender<Value>,
        failure: mpsc::Sender<Failure>,
        wake: Arc<tokio::sync::Notify>,
        phone: Option<Uuid>,
    ) -> Result<Self, &'static str> {
        let generation = Uuid::new_v4();
        let peer = peer(ice_servers).await?;
        let track = Arc::new(AdaptiveAudioTrack::new(
            "cellular-audio".into(),
            call_id.to_string(),
        ));
        let sender = peer
            .add_track(track.clone() as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .map_err(|_| "audio_track")?;
        let rtcp = tokio::spawn(async move {
            let mut bytes = [0; 1500];
            while sender.read(&mut bytes).await.is_ok() {}
        });
        let (connected_sender, connected) = watch::channel(RTCPeerConnectionState::New);
        let callback_failure = failure.clone();
        let callback_wake = wake.clone();
        peer.on_peer_connection_state_change(Box::new(move |state| {
            let sender = connected_sender.clone();
            let failure = callback_failure.clone();
            let wake = callback_wake.clone();
            Box::pin(async move {
                let _ = sender.send(state);
                wake.notify_one();
                if state == RTCPeerConnectionState::Failed {
                    let _ = failure.send((generation, "media_connection_failed")).await;
                }
            })
        }));
        peer.on_ice_candidate(Box::new(move |candidate| {
            let signals = signals.clone();
            Box::pin(async move {
                if let Some(candidate) = candidate {
                    if let Ok(candidate) = candidate.to_json() {
                        let mut value =
                            json!({"type":"signal","callId":call_id,"candidate":candidate});
                        if let Some(phone) = phone {
                            value["phoneId"] = json!(phone);
                        }
                        let _ = signals.send(value).await;
                    }
                }
            })
        }));
        let (inbound_sender, inbound) = mpsc::channel(32);
        let receiver_failure = failure.clone();
        peer.on_track(Box::new(move |track, receiver, _| {
            let tx = inbound_sender.clone();
            let failure = receiver_failure.clone();
            Box::pin(async move {
                // Resolve the wire payload through the negotiated receiver map.
                let parameters = receiver.get_parameters().await;
                let payload_type = track.payload_type();
                let negotiated = parameters.codecs.iter().find_map(|c| {
                    if c.payload_type != payload_type {
                        return None;
                    }
                    if c.capability.mime_type.eq_ignore_ascii_case("audio/opus") {
                        Some(AudioCodecKind::Opus)
                    } else if c.capability.mime_type.eq_ignore_ascii_case("audio/PCMU")
                        && c.capability.clock_rate == 8000
                    {
                        Some(AudioCodecKind::Pcmu)
                    } else {
                        None
                    }
                });
                let Some(codec_kind) = negotiated else {
                    let _ = failure.send((generation, "unsupported_remote_codec")).await;
                    return;
                };
                let max_payload = match codec_kind {
                    AudioCodecKind::Opus => MAX_OPUS_BYTES,
                    AudioCodecKind::Pcmu => 1600,
                };
                loop {
                    let packet = match track.read_rtp().await {
                        Ok((packet, _)) => packet,
                        Err(_) => break,
                    };
                    if packet.header.payload_type != payload_type {
                        let _ = failure.send((generation, "unsupported_remote_codec")).await;
                        break;
                    }
                    // WebRTC sends padding/keepalive probes on the audio SSRC.
                    // The RTP reader strips padding; an empty payload has no audio.
                    if packet.payload.is_empty() {
                        continue;
                    }
                    if packet.payload.len() > max_payload {
                        eprintln!(
                            "[calling-media] oversized {} payload: {} bytes",
                            codec_kind.name(),
                            packet.payload.len()
                        );
                        let _ = failure.send((generation, "invalid_rtp_audio")).await;
                        break;
                    }
                    let item = InboundRtp {
                        codec: codec_kind,
                        seq: packet.header.sequence_number,
                        payload: packet.payload.to_vec(),
                        received_at: Instant::now(),
                    };
                    match tx.try_send(item) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {}
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
            })
        }));
        let (ready_sender, audio_ready) = watch::channel(false);
        let (audio_mode, _) = watch::channel(AudioMode::Early);
        Ok(Self {
            generation,
            call_id,
            phone,
            peer,
            track,
            connected,
            inbound: Arc::new(tokio::sync::Mutex::new(inbound)),
            audio: None,
            audio_alive: Arc::new(AtomicBool::new(false)),
            audio_mode,
            ringback: None,
            early_heard: Arc::new(std::sync::Mutex::new(None)),
            tasks: vec![rtcp],
            audio_ready,
            ready_sender,
            failure,
            candidates: Vec::new(),
            wake,
            closed: AtomicBool::new(false),
        })
    }

    pub async fn offer(&self, signals: &mpsc::Sender<Value>) -> Result<(), &'static str> {
        let offer = self
            .peer
            .create_offer(None)
            .await
            .map_err(|_| "offer_create")?;
        self.peer
            .set_local_description(offer.clone())
            .await
            .map_err(|_| "offer_set")?;
        let mut value = json!({"type":"signal","callId":self.call_id,"description":offer});
        if let Some(phone) = self.phone {
            value["phoneId"] = json!(phone);
        }
        signals.send(value).await.map_err(|_| "signaling_closed")
    }

    pub async fn signal(&mut self, value: &Value) -> Result<(), &'static str> {
        if let Some(description) = value.get("description") {
            let description: RTCSessionDescription =
                serde_json::from_value(description.clone()).map_err(|_| "invalid_answer")?;
            self.peer
                .set_remote_description(description)
                .await
                .map_err(|_| "answer_set")?;
            for candidate in self.candidates.drain(..) {
                self.peer
                    .add_ice_candidate(candidate)
                    .await
                    .map_err(|_| "candidate_set")?;
            }
        } else if let Some(candidate) = value.get("candidate") {
            let candidate: RTCIceCandidateInit =
                serde_json::from_value(candidate.clone()).map_err(|_| "invalid_candidate")?;
            if self.peer.remote_description().await.is_none() {
                if self.candidates.len() >= 64 {
                    return Err("too_many_candidates");
                }
                self.candidates.push(candidate);
            } else {
                self.peer
                    .add_ice_candidate(candidate)
                    .await
                    .map_err(|_| "candidate_set")?;
            }
        } else {
            return Err("invalid_media_signal");
        }
        Ok(())
    }

    pub(crate) fn audio_track(&self) -> Arc<AdaptiveAudioTrack> {
        self.track.clone()
    }

    pub fn is_connected(&self) -> bool {
        *self.connected.borrow() == RTCPeerConnectionState::Connected
    }

    pub fn audio_started(&self) -> bool {
        self.audio.is_some()
            && self.audio_alive.load(Ordering::Acquire)
            && self.audio_mode.borrow().is_active()
    }

    pub fn audio_ready(&self) -> bool {
        *self.audio_ready.borrow()
    }

    /// While the callee's phone rings the modem gives no audio, so the phone hears a ringback
    /// tone generated here until cellular audio replaces it.
    pub fn start_ringback(&mut self) {
        if self.audio_started() || self.ringback.is_some() {
            return;
        }
        let (track, heard) = (self.audio_track(), self.early_heard.clone());
        self.ringback = Some(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut encoder: Option<DownlinkEncoder> = None;
            for frame in 0u64.. {
                tick.tick().await;
                if heard
                    .lock()
                    .unwrap()
                    .is_some_and(|at| at.elapsed() < Duration::from_millis(200))
                {
                    continue;
                }
                let pcm = ringback_pcm(frame);
                if track.write_pcm(&pcm, &mut encoder).await.is_err() {
                    return;
                }
            }
        }));
    }

    /// Before an outgoing call is answered the modem may carry the network's own audio, such
    /// as an announcement that the number does not exist. Start the single `AudioBridge` now in
    /// `Early` mode so that pickup promotes it in-place in < 1 ms without restarting QAHW.
    pub fn start_early(&mut self) -> Result<(), &'static str> {
        if self.audio.is_some() && self.audio_alive.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Some(task) = self.audio.take() {
            task.abort();
        }
        let _ = self.audio_mode.send(AudioMode::Early);
        self.spawn_audio_bridge()
    }

    /// Stop an early-only helper if the call ended before pickup. Never tears down an active call.
    pub async fn stop_early(&mut self) {
        if !self.audio_mode.borrow().is_active() {
            if let Some(task) = self.audio.take() {
                task.abort();
                let _ = task.await;
            }
            self.audio_alive.store(false, Ordering::Release);
        }
    }

    pub fn stop_ringback(&mut self) {
        if let Some(task) = self.ringback.take() {
            task.abort();
        }
    }

    /// Start active bidirectional cellular audio, or promote an already-running `Early` helper
    /// in-place in < 1 ms so the first words after pickup are never clipped.
    pub fn start_audio(
        &mut self,
        recordings: &Arc<super::recordings::Recordings>,
    ) -> Result<(), &'static str> {
        if self.audio_started() {
            return Ok(());
        }
        self.stop_ringback();
        let recorder = match recordings.start(self.call_id) {
            Ok(sink) => Some(sink),
            Err(error) => {
                eprintln!("[recordings] recording unavailable: {error}");
                None
            }
        };
        let _ = self.audio_mode.send(AudioMode::Active(recorder));
        if self.audio.is_some() && self.audio_alive.load(Ordering::Acquire) {
            // Promoted in-place from Early -> Active without restarting AudioBridge!
            eprintln!(
                "[calling-media] {} promoted early audio bridge to active in-place",
                self.call_id
            );
            return Ok(());
        }
        if let Some(task) = self.audio.take() {
            task.abort();
        }
        self.spawn_audio_bridge()
    }

    fn spawn_audio_bridge(&mut self) -> Result<(), &'static str> {
        let mut bridge = AudioBridge::start()?;
        let inbound_lock = Arc::clone(&self.inbound);
        let track = self.audio_track();
        let ready = self.ready_sender.clone();
        let failure = self.failure.clone();
        let generation = self.generation;
        let mode_rx = self.audio_mode.subscribe();
        let mode_exit = self.audio_mode.subscribe();
        let early_heard = self.early_heard.clone();
        let alive = Arc::clone(&self.audio_alive);
        alive.store(true, Ordering::Release);
        let (peer, call_id, wake) = (self.peer.clone(), self.call_id, self.wake.clone());

        self.audio = Some(tokio::spawn(async move {
            let mut inbound = inbound_lock.lock_owned().await;
            while inbound.try_recv().is_ok() {}
            let outcome = async {
                let mut packet = [0u8; 8201];
                let count = tokio::time::timeout(
                    Duration::from_secs(3),
                    bridge.socket.recv(&mut packet),
                )
                .await
                .map_err(|_| "audio_adapter_timeout")?
                .map_err(|_| "audio_socket_receive")?;
                let (kind, format) = audio::parse(&packet[..count])?;
                if kind != 1 || format != [0x40, 0x1f, 0, 0, 1, 0, 16, 0] {
                    return Err("unsupported_audio_format");
                }

                let socket = Arc::clone(&bridge.socket);
                let initial_codec = track
                    .negotiated_codec()
                    .map(AudioCodecKind::name)
                    .unwrap_or("pending");
                eprintln!(
                    "[calling-media] {call_id} audio bridge ready (codec={initial_codec}) via {}",
                    route(&peer).await
                );

                // Shared telemetry & liveness timestamps between decoupled downlink & uplink loops.
                let stats = Arc::new(std::sync::Mutex::new(Stats::new()));
                let last_capture = Arc::new(std::sync::Mutex::new(Instant::now()));
                let last_received = Arc::new(std::sync::Mutex::new(Instant::now()));
                let active_since = Arc::new(std::sync::Mutex::new(
                    mode_rx.borrow().is_active().then(Instant::now),
                ));

                // ── Downlink task: modem capture -> DSP -> Opus/PCMU encode -> WebRTC RTP ──
                let dl_socket = Arc::clone(&socket);
                let dl_track = Arc::clone(&track);
                let dl_stats = Arc::clone(&stats);
                let dl_capture = Arc::clone(&last_capture);
                let mut dl_mode = mode_rx.clone();
                let dl_ready = ready.clone();
                let dl_wake = wake.clone();
                let dl_heard = early_heard.clone();
                let dl_active_since = Arc::clone(&active_since);
                let downlink_fut = async move {
                    let mut buf = [0u8; 8201];
                    let mut pending = Vec::with_capacity(FRAME_BYTES * 2);
                    let mut dsp = VoiceDsp::default();
                    let mut encoder: Option<DownlinkEncoder> = None;
                    let mut first_active = true;
                    let mut early_second = Instant::now();
                    let mut early_sent = 0u32;
                    let mut early_logged = false;

                    loop {
                        let count = dl_socket
                            .recv(&mut buf)
                            .await
                            .map_err(|_| "audio_socket_receive")?;
                        let (chunks, dropped) = newest_capture(&dl_socket, buf[..count].to_vec())?;
                        let mode = dl_mode.borrow_and_update().clone();
                        match mode {
                            AudioMode::Early => {
                                for chunk in &chunks {
                                    let Ok((2, pcm)) = audio::parse(chunk) else {
                                        continue;
                                    };
                                    if early_second.elapsed() >= Duration::from_secs(1) {
                                        early_second = Instant::now();
                                        early_sent = 0;
                                    }
                                    let Some(mut samples) = early_pcm(pcm) else {
                                        continue;
                                    };
                                    if early_sent >= 60 {
                                        continue;
                                    }
                                    early_sent += 1;
                                    *dl_heard.lock().unwrap() = Some(Instant::now());
                                    if !early_logged {
                                        early_logged = true;
                                        eprintln!(
                                            "[calling-media] {call_id} network audio before pickup"
                                        );
                                    }
                                    dsp.process_in_place(&mut samples);
                                    dl_track.write_pcm(&samples, &mut encoder).await?;
                                }
                            }
                            AudioMode::Active(recorder) => {
                                if first_active {
                                    pending.clear();
                                    *dl_capture.lock().unwrap() = Instant::now();
                                    *dl_active_since.lock().unwrap() = Some(Instant::now());
                                }
                                if dropped > 0 {
                                    dl_stats.lock().unwrap().capture_dropped += dropped;
                                }
                                for chunk in &chunks {
                                    let (kind, pcm) = audio::parse(chunk)?;
                                    if kind != 2 || pcm.is_empty() || pcm.len() % 2 != 0 {
                                        return Err("invalid_capture_audio");
                                    }
                                    *dl_capture.lock().unwrap() = Instant::now();
                                    dl_stats.lock().unwrap().capture(pcm.len());
                                    pending.extend_from_slice(pcm);
                                    while pending.len() >= FRAME_BYTES {
                                        let mut samples = [0i16; FRAME_SAMPLES];
                                        for (i, pair) in
                                            pending[..FRAME_BYTES].chunks_exact(2).enumerate()
                                        {
                                            samples[i] = i16::from_le_bytes([pair[0], pair[1]]);
                                        }
                                        pending.drain(..FRAME_BYTES);
                                        dsp.process_in_place(&mut samples);
                                        if let Some(rec) = &recorder {
                                            let mut raw = [0u8; FRAME_BYTES];
                                            for (i, s) in samples.iter().enumerate() {
                                                raw[i * 2..i * 2 + 2]
                                                    .copy_from_slice(&s.to_le_bytes());
                                            }
                                            rec.push(0, &raw);
                                        }
                                        let started = Instant::now();
                                        dl_track.write_pcm(&samples, &mut encoder).await?;
                                        dl_stats.lock().unwrap().sent(started.elapsed());
                                        if first_active {
                                            first_active = false;
                                            let _ = dl_ready.send(true);
                                            dl_wake.notify_one();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    #[allow(unreachable_code)]
                    Ok::<(), &'static str>(())
                };

                // ── Uplink task: WebRTC RTP -> AdaptiveJitterBuffer -> FEC/PLC -> DSP -> modem ──
                let ul_socket = Arc::clone(&socket);
                let ul_stats = Arc::clone(&stats);
                let ul_received = Arc::clone(&last_received);
                let mut ul_mode = mode_rx.clone();
                let uplink_fut = async move {
                    let silence = audio::frame(3, &[0u8; FRAME_BYTES])?;
                    let mut tick = tokio::time::interval(Duration::from_millis(20));
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    let mut jitter = AdaptiveJitterBuffer::new(1, 4);
                    let mut decoder: Option<(AudioCodecKind, UplinkDecoder)> = None;
                    let mut decoded_pcm: Vec<i16> = Vec::with_capacity(FRAME_SAMPLES * 4);
                    let mut dsp = VoiceDsp::default();
                    let mut was_active = false;
                    let mut last_sample: i16 = 0;
                    let mut need_smooth = false;

                    loop {
                        tokio::select! {
                            biased;
                            item = inbound.recv() => {
                                let Some(item) = item else {
                                    if ul_mode.borrow().is_active() {
                                        return Err("remote_audio_closed");
                                    }
                                    // Stay alive in early mode if remote hasn't sent yet.
                                    futures_util::future::pending::<()>().await;
                                    continue;
                                };
                                *ul_received.lock().unwrap() = Instant::now();
                                if !ul_mode.borrow().is_active() {
                                    // Callee hasn't picked up: discard mic packets.
                                    continue;
                                }
                                if decoder.as_ref().map(|(k, _)| *k) != Some(item.codec) {
                                    decoder = Some((item.codec, UplinkDecoder::new(item.codec)?));
                                }
                                jitter.push(item.seq, item.payload, item.received_at);
                                ul_stats.lock().unwrap().uplink += 1;
                            }
                            _ = tick.tick() => {
                                let mode = ul_mode.borrow_and_update().clone();
                                match mode {
                                    AudioMode::Early => {
                                        let _ = ul_socket.send(&silence).await;
                                    }
                                    AudioMode::Active(recorder) => {
                                        if !was_active {
                                            was_active = true;
                                            *ul_received.lock().unwrap() = Instant::now();
                                            jitter = AdaptiveJitterBuffer::new(1, 4);
                                            decoded_pcm.clear();
                                        }
                                        // Drain any queued packets that arrived right before the tick.
                                        while let Ok(item) = inbound.try_recv() {
                                            *ul_received.lock().unwrap() = Instant::now();
                                            if decoder.as_ref().map(|(k, _)| *k) != Some(item.codec) {
                                                decoder = Some((item.codec, UplinkDecoder::new(item.codec)?));
                                            }
                                            jitter.push(item.seq, item.payload, item.received_at);
                                            ul_stats.lock().unwrap().uplink += 1;
                                        }

                                        let mut out_samples = [0i16; FRAME_SAMPLES];
                                        if decoded_pcm.len() >= FRAME_SAMPLES {
                                            out_samples.copy_from_slice(&decoded_pcm[..FRAME_SAMPLES]);
                                            decoded_pcm.drain(..FRAME_SAMPLES);
                                        } else {
                                            match jitter.pop_frame() {
                                                PlayoutFrame::Waiting | PlayoutFrame::Silence => {
                                                    need_smooth = true;
                                                }
                                                PlayoutFrame::Packet(payload) => {
                                                    if let Some((_, dec)) = decoder.as_mut() {
                                                        if dec.decode_packet(&payload, &mut decoded_pcm).is_err() {
                                                            dec.conceal_loss(None, &mut out_samples);
                                                            need_smooth = true;
                                                        } else if decoded_pcm.len() >= FRAME_SAMPLES {
                                                            out_samples.copy_from_slice(&decoded_pcm[..FRAME_SAMPLES]);
                                                            decoded_pcm.drain(..FRAME_SAMPLES);
                                                        } else {
                                                            let n = decoded_pcm.len();
                                                            out_samples[..n].copy_from_slice(&decoded_pcm);
                                                            decoded_pcm.clear();
                                                        }
                                                    }
                                                }
                                                PlayoutFrame::FecFromNext(next_payload) => {
                                                    if let Some((_, dec)) = decoder.as_mut() {
                                                        dec.conceal_loss(Some(&next_payload), &mut out_samples);
                                                    }
                                                    need_smooth = true;
                                                }
                                                PlayoutFrame::Conceal => {
                                                    if let Some((_, dec)) = decoder.as_mut() {
                                                        dec.conceal_loss(None, &mut out_samples);
                                                    }
                                                    need_smooth = true;
                                                }
                                            }
                                        }

                                        if need_smooth {
                                            smooth_edge(last_sample, &mut out_samples);
                                            need_smooth = false;
                                        }
                                        dsp.process_in_place(&mut out_samples);
                                        last_sample = out_samples[FRAME_SAMPLES - 1];

                                        let mut raw = [0u8; FRAME_BYTES];
                                        for (i, s) in out_samples.iter().enumerate() {
                                            raw[i * 2..i * 2 + 2].copy_from_slice(&s.to_le_bytes());
                                        }
                                        if let Some(rec) = &recorder {
                                            rec.push(1, &raw);
                                        }
                                        let frame = audio::frame(3, &raw)?;
                                        ul_socket
                                            .send(&frame)
                                            .await
                                            .map_err(|_| "audio_socket_send")?;

                                        // Snapshot jitter stats periodically when stats window resets.
                                        let mut st = ul_stats.lock().unwrap();
                                        if st.started.elapsed() >= Duration::from_secs(5) {
                                            let jb = jitter.take_stats();
                                            st.jitter_ms = jb.jitter_ms;
                                            st.target_ms = jb.target_frames * 20;
                                            st.reordered = jb.reordered;
                                            st.fec = jb.fec_recovered;
                                            st.plc = jb.plc_concealed;
                                            st.ready_to_log = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    #[allow(unreachable_code)]
                    Ok::<(), &'static str>(())
                };

                // ── Watchdog & 5-second quality telemetry loop ──
                let wd_stats = Arc::clone(&stats);
                let wd_capture = Arc::clone(&last_capture);
                let wd_received = Arc::clone(&last_received);
                let wd_active_since = Arc::clone(&active_since);
                let wd_track = Arc::clone(&track);
                let wd_mode = mode_rx;
                let watchdog_fut = async move {
                    let mut check = tokio::time::interval(Duration::from_millis(250));
                    loop {
                        check.tick().await;
                        bridge.check()?;
                        if wd_mode.borrow().is_active() {
                            let started_active = {
                                let mut slot = wd_active_since.lock().unwrap();
                                if let Some(ts) = *slot {
                                    ts
                                } else {
                                    let now = Instant::now();
                                    *slot = Some(now);
                                    *wd_capture.lock().unwrap() = now;
                                    *wd_received.lock().unwrap() = now;
                                    now
                                }
                            };
                            if started_active.elapsed() > Duration::from_secs(3)
                                && wd_capture.lock().unwrap().elapsed() > Duration::from_secs(3)
                            {
                                return Err("cellular_audio_timeout");
                            }
                            if started_active.elapsed() > Duration::from_secs(10)
                                && wd_received.lock().unwrap().elapsed() > Duration::from_secs(10)
                            {
                                return Err("remote_audio_timeout");
                            }
                            let maybe_report = {
                                let mut st = wd_stats.lock().unwrap();
                                if st.ready_to_log || st.started.elapsed() >= Duration::from_secs(5)
                                {
                                    let codec_name = wd_track
                                        .negotiated_codec()
                                        .map(AudioCodecKind::name)
                                        .unwrap_or("unknown");
                                    let report = st.report(codec_name);
                                    *st = Stats::new();
                                    Some(report)
                                } else {
                                    None
                                }
                            };
                            if let Some(report) = maybe_report {
                                eprintln!(
                                    "[calling-media] {call_id} {report} via {}",
                                    route(&peer).await
                                );
                            }
                        }
                    }
                    #[allow(unreachable_code)]
                    Ok::<(), &'static str>(())
                };

                let res = tokio::select! {
                    r = downlink_fut => r,
                    r = uplink_fut => r,
                    r = watchdog_fut => r,
                };
                res
            }
            .await;

            alive.store(false, Ordering::Release);
            let _ = ready.send(false);
            if let Err(error) = outcome {
                if mode_exit.borrow().is_active() {
                    eprintln!("[calling-media] {call_id} audio ended: {error}");
                    let _ = failure.send((generation, error)).await;
                } else {
                    eprintln!("[calling-media] {call_id} early audio bridge exited: {error}");
                }
            }
        }));
        Ok(())
    }

    pub async fn close(mut self) {
        self.closed.store(true, Ordering::Release);
        self.stop_ringback();
        if let Some(task) = self.audio.take() {
            task.abort();
            let _ = task.await;
        }
        self.audio_alive.store(false, Ordering::Release);
        for task in self.tasks.drain(..) {
            task.abort();
            let _ = task.await;
        }
        let _ = self.peer.close().await;
    }
}

/// Capture chunks kept when the socket holds a backlog (one chunk is 20 ms -> 40 ms max backlog).
const CAPTURE_KEEP: usize = 2;

/// `first` plus whatever capture is already queued, keeping the newest `CAPTURE_KEEP` chunks;
/// also returns how many were dropped.
fn newest_capture(
    socket: &tokio::net::UnixDatagram,
    first: Vec<u8>,
) -> Result<(std::collections::VecDeque<Vec<u8>>, usize), &'static str> {
    let mut chunks = std::collections::VecDeque::from([first]);
    let mut dropped = 0;
    let mut packet = [0; 8201];
    loop {
        match socket.try_recv(&mut packet) {
            Ok(count) => {
                chunks.push_back(packet[..count].to_vec());
                if chunks.len() > CAPTURE_KEEP {
                    chunks.pop_front();
                    dropped += 1;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                return Ok((chunks, dropped))
            }
            Err(_) => return Err("audio_socket_receive"),
        }
    }
}

/// Per-call audio counters, logged every five seconds so delay & quality can be traced per stage.
struct Stats {
    started: Instant,
    capture_bytes: usize,
    chunk: (usize, usize),
    capture_dropped: usize,
    frames: usize,
    slowest: Duration,
    uplink: usize,
    jitter_ms: f64,
    target_ms: usize,
    reordered: u64,
    fec: u64,
    plc: u64,
    ready_to_log: bool,
}

impl Stats {
    fn new() -> Self {
        Stats {
            started: Instant::now(),
            capture_bytes: 0,
            chunk: (usize::MAX, 0),
            capture_dropped: 0,
            frames: 0,
            slowest: Duration::ZERO,
            uplink: 0,
            jitter_ms: 0.0,
            target_ms: 20,
            reordered: 0,
            fec: 0,
            plc: 0,
            ready_to_log: false,
        }
    }
    fn capture(&mut self, bytes: usize) {
        self.capture_bytes += bytes;
        self.chunk = (self.chunk.0.min(bytes), self.chunk.1.max(bytes));
    }
    fn sent(&mut self, took: Duration) {
        self.frames += 1;
        self.slowest = self.slowest.max(took);
    }
    fn report(&self, codec_name: &str) -> String {
        let seconds = self.started.elapsed().as_secs_f64().max(0.001);
        format!(
            "codec={} capture {:.0} B/s chunks {}-{} B dropped {} | sent {:.1} fps slowest {} ms | phone {:.1} fps jitter {:.1} ms jb {} ms reord {} fec {} plc {}",
            codec_name,
            self.capture_bytes as f64 / seconds,
            if self.chunk.1 == 0 { 0 } else { self.chunk.0 },
            self.chunk.1,
            self.capture_dropped,
            self.frames as f64 / seconds,
            self.slowest.as_millis(),
            self.uplink as f64 / seconds,
            self.jitter_ms,
            self.target_ms,
            self.reordered,
            self.fec,
            self.plc,
        )
    }
}

/// The selected ICE pair, e.g. "Relay/Udp4 udp -> Srflx/Udp4 rtt 41 ms".
async fn route(peer: &RTCPeerConnection) -> String {
    use webrtc::stats::StatsReportType;
    let reports = peer.get_stats().await.reports;
    let pair = reports
        .values()
        .filter_map(|report| match report {
            StatsReportType::CandidatePair(pair) if pair.nominated => Some(pair),
            _ => None,
        })
        .max_by_key(|pair| pair.bytes_sent);
    let Some(pair) = pair else {
        return "no selected pair".into();
    };
    let describe = |id: &str| match reports.get(id) {
        Some(StatsReportType::LocalCandidate(c) | StatsReportType::RemoteCandidate(c)) => format!(
            "{:?}/{:?} {}",
            c.candidate_type, c.network_type, c.relay_protocol
        )
        .trim_end()
        .to_string(),
        _ => "?".into(),
    };
    format!(
        "{} -> {} rtt {:.0} ms",
        describe(&pair.local_candidate_id),
        describe(&pair.remote_candidate_id),
        pair.current_round_trip_time * 1000.0
    )
}

impl Drop for Media {
    fn drop(&mut self) {
        self.stop_ringback();
        if let Some(task) = self.audio.take() {
            task.abort();
        }
        for task in self.tasks.drain(..) {
            task.abort();
        }
        if !self.closed.swap(true, Ordering::AcqRel) {
            let peer = self.peer.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = peer.close().await;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use webrtc::media::Sample;
    use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

    async fn pcmu_only_peer() -> Arc<RTCPeerConnection> {
        let mut engine = MediaEngine::default();
        engine
            .register_codec(
                RTCRtpCodecParameters {
                    capability: capability(),
                    payload_type: 0,
                    ..Default::default()
                },
                RTPCodecType::Audio,
            )
            .unwrap();
        let registry = register_default_interceptors(Registry::new(), &mut engine).unwrap();
        let api = APIBuilder::new()
            .with_media_engine(engine)
            .with_interceptor_registry(registry)
            .build();
        Arc::new(api.new_peer_connection(RTCConfiguration::default()).await.unwrap())
    }

    #[tokio::test]
    async fn capture_held_up_behind_a_stall_is_trimmed_to_the_newest_chunks() {
        let (helper, agent) = tokio::net::UnixDatagram::pair().unwrap();
        for index in 0..9u8 {
            helper.send(&[index; 320]).await.unwrap();
        }
        let mut packet = [0; 8201];
        let count = agent.recv(&mut packet).await.unwrap();
        let (chunks, dropped) = newest_capture(&agent, packet[..count].to_vec()).unwrap();
        assert_eq!(chunks.iter().map(|c| c[0]).collect::<Vec<_>>(), vec![7, 8]);
        assert_eq!(dropped, 7);
        // With nothing queued behind it, a chunk is passed on as it is.
        helper.send(&[42; 640]).await.unwrap();
        let count = agent.recv(&mut packet).await.unwrap();
        let (chunks, dropped) = newest_capture(&agent, packet[..count].to_vec()).unwrap();
        assert_eq!(
            (chunks.len(), chunks[0].len(), chunks[0][0], dropped),
            (1, 640, 42, 0)
        );
    }

    #[tokio::test]
    async fn production_receiver_decodes_pcmu_payload_zero_after_padding() {
        use webrtc::rtp::{header::Header, packet::Packet};
        use webrtc::track::track_local::track_local_static_rtp::TrackLocalStaticRTP;
        use webrtc::track::track_local::TrackLocalWriter;

        let (signals, _signals) = mpsc::channel(64);
        let (failure, mut errors) = mpsc::channel(8);
        let media = Media::new(
            Uuid::new_v4(),
            vec![],
            signals,
            failure,
            Arc::new(tokio::sync::Notify::new()),
            None,
        )
        .await
        .unwrap();
        // Remote peer supports PCMU only -> verifies automatic PCMU fallback!
        let remote = pcmu_only_peer().await;
        let microphone = Arc::new(TrackLocalStaticRTP::new(
            capability(),
            "microphone".into(),
            "test".into(),
        ));
        remote
            .add_track(microphone.clone() as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .unwrap();
        let mut gathered = media.peer.gathering_complete_promise().await;
        media
            .peer
            .set_local_description(media.peer.create_offer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), gathered.recv())
            .await
            .unwrap();
        remote
            .set_remote_description(media.peer.local_description().await.unwrap())
            .await
            .unwrap();
        let mut gathered = remote.gathering_complete_promise().await;
        remote
            .set_local_description(remote.create_answer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), gathered.recv())
            .await
            .unwrap();
        media
            .peer
            .set_remote_description(remote.local_description().await.unwrap())
            .await
            .unwrap();
        let received = tokio::time::timeout(Duration::from_secs(10), async {
            let mut inbound_rx = media.inbound.lock().await;
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            let mut sequence = 0u16;
            loop {
                tokio::select! {
                    packet = inbound_rx.recv() => break packet.expect("production RTP receiver closed"),
                    failure = errors.recv() => panic!("production media rejected negotiated PCMU: {failure:?}"),
                    _ = tick.tick() => if remote.connection_state() == RTCPeerConnectionState::Connected {
                        microphone.write_rtp(&Packet {
                            header: Header { version:2, padding:sequence==0, payload_type:0, sequence_number:sequence, timestamp:u32::from(sequence)*160, ..Default::default() },
                            payload: if sequence==0 {vec![]} else {vec![codec::encode(1000);160]}.into(),
                        }).await.unwrap();
                        sequence=sequence.wrapping_add(1);
                    }
                }
            }
        }).await.unwrap();
        assert_eq!(received.codec, AudioCodecKind::Pcmu);
        assert_eq!(received.payload, vec![codec::encode(1000); 160]);
        assert_eq!(media.audio_track().negotiated_codec(), Some(AudioCodecKind::Pcmu));
        media.close().await;
        remote.close().await.unwrap();
    }

    #[tokio::test]
    async fn production_media_prefers_opus_when_both_peers_support_opus() {
        let (signals, _signals) = mpsc::channel(64);
        let (failure, mut errors) = mpsc::channel(8);
        let media = Media::new(
            Uuid::new_v4(),
            vec![],
            signals,
            failure,
            Arc::new(tokio::sync::Notify::new()),
            None,
        )
        .await
        .unwrap();
        let remote = peer(vec![]).await.unwrap();
        let remote_track = Arc::new(AdaptiveAudioTrack::new("mic".into(), "test".into()));
        remote
            .add_track(remote_track.clone() as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .unwrap();

        let mut gathered = media.peer.gathering_complete_promise().await;
        media
            .peer
            .set_local_description(media.peer.create_offer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), gathered.recv())
            .await
            .unwrap();
        let offer_sdp = media.peer.local_description().await.unwrap().sdp;
        assert!(offer_sdp.contains("opus/48000/2"));
        assert!(offer_sdp.contains("useinbandfec=1"));
        assert!(offer_sdp.contains("PCMU/8000"));

        remote
            .set_remote_description(media.peer.local_description().await.unwrap())
            .await
            .unwrap();
        let mut gathered = remote.gathering_complete_promise().await;
        remote
            .set_local_description(remote.create_answer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), gathered.recv())
            .await
            .unwrap();
        media
            .peer
            .set_remote_description(remote.local_description().await.unwrap())
            .await
            .unwrap();

        let received = tokio::time::timeout(Duration::from_secs(10), async {
            let mut inbound_rx = media.inbound.lock().await;
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            let mut enc = None;
            let tone = ringback_pcm(1);
            loop {
                tokio::select! {
                    packet = inbound_rx.recv() => break packet.expect("production RTP receiver closed"),
                    failure = errors.recv() => panic!("production media rejected negotiated Opus: {failure:?}"),
                    _ = tick.tick() => if remote.connection_state() == RTCPeerConnectionState::Connected {
                        remote_track.write_pcm(&tone, &mut enc).await.unwrap();
                    }
                }
            }
        }).await.unwrap();
        assert_eq!(received.codec, AudioCodecKind::Opus);
        assert_eq!(media.audio_track().negotiated_codec(), Some(AudioCodecKind::Opus));
        let mut dec = UplinkDecoder::new(AudioCodecKind::Opus).unwrap();
        let mut pcm = Vec::new();
        dec.decode_packet(&received.payload, &mut pcm).unwrap();
        assert_eq!(pcm.len(), FRAME_SAMPLES);
        media.close().await;
        remote.close().await.unwrap();
    }

    #[test]
    fn ringback_is_425_hz_one_second_on_four_off() {
        let samples = |frame: u64| {
            ringback_frame(frame)
                .into_iter()
                .map(codec::decode)
                .collect::<Vec<i16>>()
        };
        for frame in [0, 25, 49, 250, 299] {
            let tone = samples(frame);
            assert_eq!(tone.len(), 160);
            assert!(
                tone.iter().map(|s| s.unsigned_abs()).max().unwrap() > 4000,
                "frame {frame} is silent"
            );
        }
        for frame in [50, 150, 249, 300] {
            assert!(
                samples(frame).iter().all(|s| s.unsigned_abs() < 16),
                "frame {frame} is not silent"
            );
        }
        let second: Vec<i16> = (0..50).flat_map(samples).collect();
        let crossings = second
            .windows(2)
            .filter(|pair| (pair[0] < 0) != (pair[1] < 0))
            .count();
        assert!((845..=855).contains(&crossings), "{crossings} crossings");
    }

    #[tokio::test]
    async fn every_signal_names_the_phone_it_is_for() {
        let (signals, mut sent) = mpsc::channel(64);
        let (failure, _errors) = mpsc::channel(8);
        let phone = Uuid::new_v4();
        let media = Media::new(
            Uuid::new_v4(),
            vec![],
            signals.clone(),
            failure,
            Arc::new(tokio::sync::Notify::new()),
            Some(phone),
        )
        .await
        .unwrap();
        media.offer(&signals).await.unwrap();
        let (mut offer, mut candidate) = (false, false);
        while let Ok(Some(value)) =
            tokio::time::timeout(Duration::from_secs(2), sent.recv()).await
        {
            assert_eq!(value["phoneId"], json!(phone), "{value}");
            offer |= value.get("description").is_some();
            candidate |= value.get("candidate").is_some();
        }
        assert!(offer && candidate);
        media.close().await;
    }

    #[test]
    fn only_audible_early_audio_is_forwarded() {
        assert_eq!(early_pcm(&[0; 320]), None);
        let mut announcement = [0u8; 320];
        announcement[100..102].copy_from_slice(&1200i16.to_le_bytes());
        let frame = early_pcm(&announcement).unwrap();
        assert_eq!(frame[50], 1200);
        assert_eq!(frame[0], 0);
        assert_eq!(
            early_pcm(&[1; 318]),
            None,
            "only whole 20 ms frames are forwarded"
        );
    }

    #[tokio::test]
    async fn ringback_reaches_the_phone_until_audio_starts() {
        let (signals, _signals) = mpsc::channel(64);
        let (failure, _errors) = mpsc::channel(8);
        let mut media = Media::new(
            Uuid::new_v4(),
            vec![],
            signals,
            failure,
            Arc::new(tokio::sync::Notify::new()),
            None,
        )
        .await
        .unwrap();
        let remote = peer(vec![]).await.unwrap();
        let (heard, mut tone) = mpsc::channel(64);
        remote.on_track(Box::new(move |track, _, _| {
            let heard = heard.clone();
            Box::pin(async move {
                while let Ok((packet, _)) = track.read_rtp().await {
                    if heard.send(packet.payload.to_vec()).await.is_err() {
                        return;
                    }
                }
            })
        }));
        remote
            .add_transceiver_from_kind(RTPCodecType::Audio, None)
            .await
            .unwrap();
        let mut gathered = media.peer.gathering_complete_promise().await;
        media
            .peer
            .set_local_description(media.peer.create_offer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), gathered.recv())
            .await
            .unwrap();
        remote
            .set_remote_description(media.peer.local_description().await.unwrap())
            .await
            .unwrap();
        let mut gathered = remote.gathering_complete_promise().await;
        remote
            .set_local_description(remote.create_answer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), gathered.recv())
            .await
            .unwrap();
        media
            .peer
            .set_remote_description(remote.local_description().await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !media.is_connected() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        media.start_ringback();
        let payload = tokio::time::timeout(Duration::from_secs(5), tone.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!payload.is_empty());
        // The network's own audio (an announcement) silences the generated tone while it plays.
        let early = media.early_heard.clone();
        let speaking = tokio::spawn(async move {
            for _ in 0..30 {
                *early.lock().unwrap() = Some(Instant::now());
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        while tokio::time::timeout(Duration::from_millis(50), tone.recv())
            .await
            .is_ok()
        {}
        assert!(
            tokio::time::timeout(Duration::from_millis(300), tone.recv())
                .await
                .is_err(),
            "ringback played over the network's audio"
        );
        speaking.await.unwrap();
        let resumed = tokio::time::timeout(Duration::from_secs(2), tone.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            !resumed.is_empty(),
            "ringback resumes once the network's audio stops"
        );
        media.stop_ringback();
        while tokio::time::timeout(Duration::from_millis(200), tone.recv())
            .await
            .is_ok()
        {}
        assert!(
            tokio::time::timeout(Duration::from_millis(300), tone.recv())
                .await
                .is_err(),
            "ringback kept playing"
        );
        media.close().await;
        remote.close().await.unwrap();
    }

    #[tokio::test]
    async fn real_webrtc_negotiation_delivers_g711_audio() {
        exercise(vec![], false).await;
    }

    #[tokio::test]
    async fn a_working_relay_is_chosen_without_waiting() {
        use webrtc::peer_connection::policy::ice_transport_policy::RTCIceTransportPolicy;
        use webrtc::turn::{
            auth::{generate_auth_key, AuthHandler},
            relay::relay_static::RelayAddressGeneratorStatic,
            server::{
                config::{ConnConfig, ServerConfig},
                Server,
            },
        };
        struct Key(Vec<u8>);
        impl AuthHandler for Key {
            fn auth_handle(
                &self,
                username: &str,
                _: &str,
                _: std::net::SocketAddr,
            ) -> Result<Vec<u8>, webrtc::turn::Error> {
                if username == "phone" {
                    Ok(self.0.clone())
                } else {
                    Err(webrtc::turn::Error::ErrFakeErr)
                }
            }
        }
        let socket = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let port = socket.local_addr().unwrap().port();
        let server = Server::new(ServerConfig {
            conn_configs: vec![ConnConfig {
                conn: socket,
                relay_addr_generator: Box::new(RelayAddressGeneratorStatic {
                    relay_address: "127.0.0.1".parse().unwrap(),
                    address: "127.0.0.1".into(),
                    net: Arc::new(webrtc::util::vnet::net::Net::new(None)),
                }),
            }],
            realm: "openu60".into(),
            auth_handler: Arc::new(Key(generate_auth_key("phone", "openu60", "secret"))),
            channel_bind_timeout: Duration::from_secs(0),
            alloc_close_notify: None,
        })
        .await
        .unwrap();
        let servers = vec![RTCIceServer {
            urls: vec![format!("turn:127.0.0.1:{port}?transport=udp")],
            username: "phone".into(),
            credential: "secret".into(),
        }];
        let config = || RTCConfiguration {
            ice_servers: servers.clone(),
            ice_transport_policy: RTCIceTransportPolicy::Relay,
            ..Default::default()
        };
        let (a, b) = (
            peer_config(config()).await.unwrap(),
            peer_config(config()).await.unwrap(),
        );
        let track = Arc::new(AdaptiveAudioTrack::new("test".into(), "synthetic".into()));
        a.add_track(track as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .unwrap();
        let mut gathered = a.gathering_complete_promise().await;
        a.set_local_description(a.create_offer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), gathered.recv())
            .await
            .unwrap();
        assert!(a.local_description().await.unwrap().sdp.contains(" typ relay"));
        b.set_remote_description(a.local_description().await.unwrap())
            .await
            .unwrap();
        let mut gathered = b.gathering_complete_promise().await;
        b.set_local_description(b.create_answer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), gathered.recv())
            .await
            .unwrap();
        let started = Instant::now();
        a.set_remote_description(b.local_description().await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while a.connection_state() != RTCPeerConnectionState::Connected {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let elapsed = started.elapsed();
        assert!(route(&a).await.starts_with("Relay/"));
        assert!(
            elapsed < Duration::from_millis(1000),
            "relay connected after {elapsed:?}"
        );
        a.close().await.unwrap();
        b.close().await.unwrap();
        server.close().await.unwrap();
    }

    fn external_servers(transport: &str) -> Vec<RTCIceServer> {
        let file =
            std::env::var("OPENU60_TURN_TEST_FILE").expect("private TURN credential file required");
        let bytes = super::super::storage::private_read(std::path::Path::new(&file)).unwrap();
        let mut servers: Vec<RTCIceServer> = serde_json::from_slice(&bytes).unwrap();
        for server in &mut servers {
            server
                .urls
                .retain(|url| url.ends_with(&format!("?transport={transport}")));
        }
        servers.retain(|server| !server.urls.is_empty());
        assert!(
            !servers.is_empty(),
            "required TURN transport is not configured"
        );
        servers
    }

    #[tokio::test]
    #[ignore = "requires an explicitly provisioned private TURN credential file"]
    async fn external_turn_relay_delivers_g711_audio() {
        exercise(external_servers("udp"), true).await;
    }

    #[tokio::test]
    #[ignore = "requires an explicitly provisioned private TURN credential file"]
    async fn external_turn_tcp_relay_delivers_g711_audio() {
        exercise(external_servers("tcp"), true).await;
    }

    async fn exercise(ice_servers: Vec<RTCIceServer>, relay: bool) {
        use webrtc::peer_connection::policy::ice_transport_policy::RTCIceTransportPolicy;
        let policy = if relay {
            RTCIceTransportPolicy::Relay
        } else {
            RTCIceTransportPolicy::All
        };
        let a = peer_config(RTCConfiguration {
            ice_servers: ice_servers.clone(),
            ice_transport_policy: policy,
            ..Default::default()
        })
        .await
        .unwrap();
        let b = peer_config(RTCConfiguration {
            ice_servers,
            ice_transport_policy: policy,
            ..Default::default()
        })
        .await
        .unwrap();
        let track = Arc::new(TrackLocalStaticSample::new(
            capability(),
            "test".into(),
            "synthetic".into(),
        ));
        a.add_track(track.clone() as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .unwrap();
        let reverse = Arc::new(TrackLocalStaticSample::new(
            capability(),
            "reverse".into(),
            "synthetic".into(),
        ));
        b.add_track(reverse.clone() as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .unwrap();
        let (tx_reverse, mut rx_reverse) = mpsc::channel(1);
        a.on_track(Box::new(move |track, _, _| {
            let tx = tx_reverse.clone();
            Box::pin(async move {
                let (packet, _) = track.read_rtp().await.unwrap();
                tx.send(packet.payload.to_vec()).await.unwrap();
            })
        }));
        let (tx, mut rx) = mpsc::channel(1);
        b.on_track(Box::new(move |track, _, _| {
            let tx = tx.clone();
            Box::pin(async move {
                let (packet, _) = track.read_rtp().await.unwrap();
                tx.send(packet.payload.to_vec()).await.unwrap();
            })
        }));
        let mut gathered = a.gathering_complete_promise().await;
        a.set_local_description(a.create_offer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(20), gathered.recv())
            .await
            .unwrap();
        if relay {
            assert!(
                a.local_description()
                    .await
                    .unwrap()
                    .sdp
                    .contains(" typ relay"),
                "TURN allocation did not produce a relay candidate"
            );
        }
        b.set_remote_description(a.local_description().await.unwrap())
            .await
            .unwrap();
        let mut gathered = b.gathering_complete_promise().await;
        b.set_local_description(b.create_answer(None).await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(20), gathered.recv())
            .await
            .unwrap();
        if relay {
            assert!(
                b.local_description()
                    .await
                    .unwrap()
                    .sdp
                    .contains(" typ relay"),
                "TURN allocation did not produce a relay candidate"
            );
        }
        a.set_remote_description(b.local_description().await.unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            while a.connection_state() != RTCPeerConnectionState::Connected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let payload = vec![codec::encode(1000); 160];
        track
            .write_sample(&Sample {
                data: payload.clone().into(),
                duration: Duration::from_millis(20),
                ..Default::default()
            })
            .await
            .unwrap();
        let received = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, payload);
        let payload = vec![codec::encode(-2000); 160];
        reverse
            .write_sample(&Sample {
                data: payload.clone().into(),
                duration: Duration::from_millis(20),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), rx_reverse.recv())
                .await
                .unwrap()
                .unwrap(),
            payload
        );
        let path = route(&a).await;
        let expected = if relay { "Relay/" } else { "Host/" };
        assert!(
            path.starts_with(expected) && path.contains(" -> ") && path.ends_with(" ms"),
            "{path}"
        );
        a.close().await.unwrap();
        b.close().await.unwrap();
    }
}
