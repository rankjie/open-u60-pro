//! Low-latency voice audio pipeline: Opus (with In-Band FEC + native PLC) with PCMU fallback,
//! adaptive jitter buffer with out-of-order reassembly, and lightweight voice DSP conditioning.
//!
//! All modem-facing PCM is 8 kHz mono PCM16LE (160 samples = 320 bytes per 20 ms frame),
//! matching the pinned U60 Pro QAHW helper ABI.

use std::collections::BTreeMap;
use std::time::Instant;

use opus2::{Application, Bitrate, Channels, Decoder as OpusDecoder, Encoder as OpusEncoder, Signal};

use super::codec;

/// Modem hardware sample rate (8 kHz mono PCM16LE).
pub const PCM_SAMPLE_RATE: u32 = 8000;
/// Samples per 20 ms frame at 8 kHz.
pub const FRAME_SAMPLES: usize = 160;
/// Bytes per 20 ms PCM16LE frame.
pub const FRAME_BYTES: usize = FRAME_SAMPLES * 2;
/// Maximum Opus encoded frame size we produce/accept for 8 kHz mono speech.
pub const MAX_OPUS_BYTES: usize = 1275;

/// Negotiated WebRTC audio codec for the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCodecKind {
    Opus,
    Pcmu,
}

impl AudioCodecKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Pcmu => "pcmu",
        }
    }

    /// RTP timestamp increment per 20 ms frame (RFC 7587: Opus always uses 48 kHz RTP clock).
    pub fn rtp_frame_ticks(self) -> u32 {
        match self {
            Self::Opus => 960,
            Self::Pcmu => 160,
        }
    }
}

/// Lightweight per-direction telephony voice conditioner (zero heap allocation).
///
/// 1. First-order ~75 Hz DC-blocking high-pass filter removes DC offset and sub-vocal
///    handling/wind rumble before encoding or modem playback without touching speech (300-3400 Hz).
/// 2. Soft-knee peak limiter above ~-1.4 dBFS prevents harsh 16-bit digital wrap/clipping.
#[derive(Clone, Debug)]
pub struct VoiceDsp {
    prev_x: f32,
    prev_y: f32,
}

impl Default for VoiceDsp {
    fn default() -> Self {
        Self {
            prev_x: 0.0,
            prev_y: 0.0,
        }
    }
}

impl VoiceDsp {
    /// Pole for fc ≈ 75 Hz at fs = 8000 Hz: R = exp(-2*pi*75/8000) ≈ 0.9428.
    const HPF_R: f32 = 0.9428;
    const LIMIT_KNEE: f32 = 28_000.0;
    const LIMIT_HEADROOM: f32 = 4_700.0; // Asymptotic ceiling = 32,700 (< i16::MAX)

    pub fn process_in_place(&mut self, samples: &mut [i16]) {
        let mut prev_x = self.prev_x;
        let mut prev_y = self.prev_y;
        for sample in samples.iter_mut() {
            let x = f32::from(*sample);
            let y = x - prev_x + Self::HPF_R * prev_y;
            prev_x = x;
            prev_y = y;

            let abs_y = y.abs();
            let limited = if abs_y <= Self::LIMIT_KNEE {
                y
            } else {
                let over = (abs_y - Self::LIMIT_KNEE) / Self::LIMIT_HEADROOM;
                let compressed = Self::LIMIT_KNEE + Self::LIMIT_HEADROOM * (over / (1.0 + over));
                compressed.copysign(y)
            };
            *sample = limited.round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        }
        self.prev_x = prev_x;
        self.prev_y = prev_y;
    }
}

/// Encodes 20 ms 8 kHz mono PCM16 frames into the negotiated RTP codec.
pub enum DownlinkEncoder {
    Opus {
        encoder: OpusEncoder,
        scratch: [u8; 400],
    },
    Pcmu {
        scratch: [u8; FRAME_SAMPLES],
    },
}

impl DownlinkEncoder {
    pub fn new(kind: AudioCodecKind) -> Result<Self, &'static str> {
        match kind {
            AudioCodecKind::Opus => {
                let mut encoder = OpusEncoder::new(PCM_SAMPLE_RATE, Channels::Mono, Application::Voip)
                    .map_err(|_| "opus_encoder_init")?;
                // 24 kbps is transparent for 8 kHz voice (~65% less bandwidth than G.711),
                // with constrained VBR, In-Band FEC for zero-RTT packet loss recovery, and
                // DTX off so NAT/TURN mappings and remote silence monitors stay alive.
                let _ = encoder.set_bitrate(Bitrate::Bits(24_000));
                let _ = encoder.set_vbr(true);
                let _ = encoder.set_vbr_constraint(true);
                let _ = encoder.set_complexity(5);
                let _ = encoder.set_signal(Signal::Voice);
                let _ = encoder.set_inband_fec(true);
                let _ = encoder.set_packet_loss_perc(10);
                let _ = encoder.set_dtx(false);
                Ok(Self::Opus {
                    encoder,
                    scratch: [0u8; 400],
                })
            }
            AudioCodecKind::Pcmu => Ok(Self::Pcmu {
                scratch: [0u8; FRAME_SAMPLES],
            }),
        }
    }

    pub fn kind(&self) -> AudioCodecKind {
        match self {
            Self::Opus { .. } => AudioCodecKind::Opus,
            Self::Pcmu { .. } => AudioCodecKind::Pcmu,
        }
    }

    pub fn encode_frame(&mut self, pcm: &[i16; FRAME_SAMPLES]) -> Result<&[u8], &'static str> {
        match self {
            Self::Opus { encoder, scratch } => {
                let len = encoder
                    .encode(pcm, scratch)
                    .map_err(|_| "opus_encode_failed")?;
                Ok(&scratch[..len])
            }
            Self::Pcmu { scratch } => {
                for (dst, &sample) in scratch.iter_mut().zip(pcm.iter()) {
                    *dst = codec::encode(sample);
                }
                Ok(&scratch[..])
            }
        }
    }
}

/// Decodes incoming RTP audio into 8 kHz mono PCM16, with Opus In-Band FEC and PLC support.
pub enum UplinkDecoder {
    Opus {
        decoder: OpusDecoder,
        scratch: Vec<i16>,
    },
    Pcmu {
        last_frame: [i16; FRAME_SAMPLES],
        consecutive_loss: u32,
    },
}

impl UplinkDecoder {
    pub fn new(kind: AudioCodecKind) -> Result<Self, &'static str> {
        match kind {
            AudioCodecKind::Opus => {
                let decoder = OpusDecoder::new(PCM_SAMPLE_RATE, Channels::Mono)
                    .map_err(|_| "opus_decoder_init")?;
                // 120 ms max Opus frame @ 8 kHz = 960 samples.
                Ok(Self::Opus {
                    decoder,
                    scratch: vec![0i16; 960],
                })
            }
            AudioCodecKind::Pcmu => Ok(Self::Pcmu {
                last_frame: [0i16; FRAME_SAMPLES],
                consecutive_loss: 0,
            }),
        }
    }

    /// Decode a normal received RTP payload into 8 kHz PCM16 samples.
    pub fn decode_packet(&mut self, payload: &[u8], out: &mut Vec<i16>) -> Result<(), &'static str> {
        match self {
            Self::Opus { decoder, scratch } => {
                if payload.is_empty() || payload.len() > MAX_OPUS_BYTES {
                    return Err("invalid_opus_payload");
                }
                let decoded = decoder
                    .decode(payload, scratch, false)
                    .map_err(|_| "opus_decode_failed")?;
                out.extend_from_slice(&scratch[..decoded]);
                Ok(())
            }
            Self::Pcmu {
                last_frame,
                consecutive_loss,
            } => {
                if payload.len() > 1600 {
                    return Err("invalid_rtp_audio");
                }
                let start = out.len();
                out.reserve(payload.len());
                for &byte in payload {
                    out.push(codec::decode(byte));
                }
                let produced = &out[start..];
                if produced.len() >= FRAME_SAMPLES {
                    last_frame.copy_from_slice(&produced[produced.len() - FRAME_SAMPLES..]);
                } else if !produced.is_empty() {
                    let shift = produced.len();
                    last_frame.copy_within(shift..FRAME_SAMPLES, 0);
                    last_frame[FRAME_SAMPLES - shift..].copy_from_slice(produced);
                }
                *consecutive_loss = 0;
                Ok(())
            }
        }
    }

    /// Recover a lost 20 ms frame using the next packet's Opus In-Band FEC data (if available),
    /// or fall back to native Opus/PCMU Packet Loss Concealment.
    pub fn conceal_loss(&mut self, next_packet: Option<&[u8]>, out: &mut [i16; FRAME_SAMPLES]) -> bool {
        match self {
            Self::Opus { decoder, .. } => {
                if let Some(next) = next_packet {
                    if !next.is_empty()
                        && next.len() <= MAX_OPUS_BYTES
                        && decoder.decode(next, out, true).is_ok()
                    {
                        return true; // Recovered via In-Band FEC
                    }
                }
                if decoder.decode(&[], out, false).is_err() {
                    out.fill(0);
                }
                false
            }
            Self::Pcmu {
                last_frame,
                consecutive_loss,
            } => {
                *consecutive_loss = consecutive_loss.saturating_add(1);
                // Smoothly attenuate repeated tail across 3 frames (60 ms) to avoid clicks/drones.
                let gain = match *consecutive_loss {
                    1 => 0.72f32,
                    2 => 0.42f32,
                    3 => 0.18f32,
                    _ => 0.0f32,
                };
                if gain == 0.0 {
                    out.fill(0);
                } else {
                    for (dst, &src) in out.iter_mut().zip(last_frame.iter()) {
                        *dst = (f32::from(src) * gain) as i16;
                    }
                }
                false
            }
        }
    }
}

/// Output of one 20 ms playout tick from `AdaptiveJitterBuffer`.
#[derive(Debug, PartialEq, Eq)]
pub enum PlayoutFrame {
    /// Initial priming still collecting 1-2 frames; play silence without counting loss.
    Waiting,
    /// Normal in-order or reordered RTP packet ready to decode.
    Packet(Vec<u8>),
    /// Packet at `expected_seq` is missing, but `expected_seq + 1` is present for Opus FEC.
    FecFromNext(Vec<u8>),
    /// Packet is missing with no next packet available; run PLC.
    Conceal,
    /// Extended outage (> 200 ms without packets); output clean silence and re-prime on return.
    Silence,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct JitterStats {
    pub packets_in: u64,
    pub reordered: u64,
    pub late_dropped: u64,
    pub overflow_dropped: u64,
    pub fec_recovered: u64,
    pub plc_concealed: u64,
    pub jitter_ms: f64,
    pub target_frames: usize,
}

/// Low-latency adaptive jitter buffer for 20 ms RTP voice frames.
///
/// - Reorders out-of-order packets via unwrapped sequence numbers instead of dropping them.
/// - Adapts target depth between 1 frame (20 ms on LAN/fiber) and 4 frames (80 ms on jittery
///   cellular/TURN), trimming bursts so delay never accumulates across a call.
/// - Peeks `expected + 1` on single-packet loss so Opus In-Band FEC recovers lost speech with
///   zero extra round-trip time.
pub struct AdaptiveJitterBuffer {
    min_frames: usize,
    max_frames: usize,
    target_frames: usize,
    primed: bool,
    base_seq: Option<u64>,
    max_seq: u64,
    next_play_seq: u64,
    consecutive_missing: u32,
    frames: BTreeMap<u64, Vec<u8>>,
    last_arrival: Option<(Instant, u64)>,
    jitter_ms: f64,
    stats: JitterStats,
}

impl AdaptiveJitterBuffer {
    const FRAME_MS: f64 = 20.0;
    const MAX_CONSECUTIVE_PLC: u32 = 10; // 200 ms max concealment before muting to silence

    pub fn new(min_frames: usize, max_frames: usize) -> Self {
        let min_frames = min_frames.max(1);
        let max_frames = max_frames.max(min_frames);
        Self {
            min_frames,
            max_frames,
            target_frames: min_frames,
            primed: false,
            base_seq: None,
            max_seq: 0,
            next_play_seq: 0,
            consecutive_missing: 0,
            frames: BTreeMap::new(),
            last_arrival: None,
            jitter_ms: 0.0,
            stats: JitterStats {
                target_frames: min_frames,
                ..Default::default()
            },
        }
    }

    pub fn stats(&self) -> JitterStats {
        JitterStats {
            jitter_ms: self.jitter_ms,
            target_frames: self.target_frames,
            ..self.stats
        }
    }

    pub fn take_stats(&mut self) -> JitterStats {
        let out = self.stats();
        self.stats = JitterStats {
            jitter_ms: self.jitter_ms,
            target_frames: self.target_frames,
            ..Default::default()
        };
        out
    }

    pub fn push(&mut self, rtp_seq: u16, payload: Vec<u8>, now: Instant) {
        self.stats.packets_in += 1;

        let seq = match self.base_seq {
            None => {
                let s = u64::from(rtp_seq);
                self.base_seq = Some(s);
                self.max_seq = s;
                self.next_play_seq = s;
                s
            }
            Some(_) => unwrap_sequence(self.max_seq, rtp_seq),
        };

        // Re-sync cleanly after a long pause (> 50 packets jump = 1 s) or re-priming.
        if !self.primed && self.frames.is_empty() && seq > self.next_play_seq + 10 {
            self.next_play_seq = seq;
            self.max_seq = seq;
        }

        if seq < self.next_play_seq {
            // Arrived too late (already played or concealed).
            self.stats.late_dropped += 1;
            return;
        }
        if seq > self.next_play_seq + 64 {
            // Sudden huge sequence jump (e.g. stream reset): jump cleanly instead of stalling.
            self.frames.clear();
            self.next_play_seq = seq;
            self.max_seq = seq;
            self.primed = false;
        }

        if seq < self.max_seq {
            self.stats.reordered += 1;
        } else {
            self.max_seq = seq;
        }

        // Update RFC 3550 inter-arrival jitter estimate.
        if let Some((prev_at, prev_seq)) = self.last_arrival {
            if seq > prev_seq && seq - prev_seq <= 16 {
                let actual_ms = now.saturating_duration_since(prev_at).as_secs_f64() * 1000.0;
                let expected_ms = (seq - prev_seq) as f64 * Self::FRAME_MS;
                let transit_delta = (actual_ms - expected_ms).abs();
                self.jitter_ms += (transit_delta - self.jitter_ms) / 16.0;
                // Target buffer = ceil(2 * jitter / 20ms), clamped to [min_frames, max_frames].
                let desired = ((self.jitter_ms * 2.0) / Self::FRAME_MS).ceil() as usize;
                self.target_frames = desired.clamp(self.min_frames, self.max_frames);
            }
        }
        self.last_arrival = Some((now, seq));

        self.frames.insert(seq, payload);

        // Trim oldest frames on burst backlog so latency never builds up.
        let hard_cap = self.target_frames + 2;
        while self.frames.len() > hard_cap {
            if let Some((&oldest_seq, _)) = self.frames.first_key_value() {
                self.frames.remove(&oldest_seq);
                if oldest_seq >= self.next_play_seq {
                    self.next_play_seq = oldest_seq + 1;
                }
                self.stats.overflow_dropped += 1;
            } else {
                break;
            }
        }
    }

    pub fn pop_frame(&mut self) -> PlayoutFrame {
        if !self.primed {
            if self.frames.len() >= self.target_frames {
                self.primed = true;
                if let Some(&first_seq) = self.frames.keys().next() {
                    if first_seq > self.next_play_seq {
                        self.next_play_seq = first_seq;
                    }
                }
            } else {
                return PlayoutFrame::Waiting;
            }
        }

        if let Some(payload) = self.frames.remove(&self.next_play_seq) {
            self.next_play_seq += 1;
            self.consecutive_missing = 0;
            return PlayoutFrame::Packet(payload);
        }

        // Frame at `next_play_seq` is missing. Check if `next_play_seq + 1` is already here
        // so Opus In-Band FEC can reconstruct the missing frame with zero extra latency.
        let next_seq = self.next_play_seq + 1;
        if let Some(next_payload) = self.frames.get(&next_seq) {
            self.next_play_seq += 1;
            self.consecutive_missing = 0;
            self.stats.fec_recovered += 1;
            return PlayoutFrame::FecFromNext(next_payload.clone());
        }

        self.consecutive_missing += 1;
        if self.consecutive_missing <= Self::MAX_CONSECUTIVE_PLC {
            self.next_play_seq += 1;
            self.stats.plc_concealed += 1;
            return PlayoutFrame::Conceal;
        }

        // Prolonged drop (> 200 ms): stop advancing blindly and re-prime when packets resume.
        self.primed = false;
        self.frames.clear();
        PlayoutFrame::Silence
    }
}

/// Unwrap a 16-bit RTP sequence number relative to the highest observed unwrapped sequence.
fn unwrap_sequence(reference: u64, rtp_seq: u16) -> u64 {
    let ref_mod = (reference & 0xFFFF) as u16;
    let delta = rtp_seq.wrapping_sub(ref_mod) as i16;
    if delta >= 0 {
        reference.saturating_add(delta as u64)
    } else {
        reference.saturating_sub((-delta) as u64)
    }
}

/// Apply a short 32-sample (4 ms) linear fade-in from `prev_sample` to smooth discontinuities
/// after packet loss or buffer trims.
pub fn smooth_edge(prev_sample: i16, frame: &mut [i16; FRAME_SAMPLES]) {
    const RAMP: usize = 32;
    let start = f32::from(prev_sample);
    for (i, sample) in frame.iter_mut().take(RAMP).enumerate() {
        let alpha = (i + 1) as f32 / (RAMP + 1) as f32;
        let blended = start * (1.0 - alpha) + f32::from(*sample) * alpha;
        *sample = blended.round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sine_frame(freq_hz: f64, frame_idx: u64, amp: f64) -> [i16; FRAME_SAMPLES] {
        std::array::from_fn(|i| {
            let n = (frame_idx * FRAME_SAMPLES as u64 + i as u64) as f64;
            ((2.0 * std::f64::consts::PI * freq_hz * n / f64::from(PCM_SAMPLE_RATE)).sin() * amp)
                as i16
        })
    }

    #[test]
    fn opus_round_trip_inband_fec_and_plc_recover_voice_cleanly() {
        let mut enc = DownlinkEncoder::new(AudioCodecKind::Opus).unwrap();
        let mut dec = UplinkDecoder::new(AudioCodecKind::Opus).unwrap();

        let mut packets = Vec::new();
        for f in 0..10u64 {
            let pcm = sine_frame(600.0, f, 12_000.0);
            let encoded = enc.encode_frame(&pcm).unwrap().to_vec();
            assert!(!encoded.is_empty() && encoded.len() < 120, "compact Opus packet: {} B", encoded.len());
            packets.push(encoded);
        }

        // Decode frames 0..4 normally.
        for pkt in &packets[..5] {
            let mut out = Vec::new();
            dec.decode_packet(pkt, &mut out).unwrap();
            assert_eq!(out.len(), FRAME_SAMPLES);
        }

        // Simulate loss of frame 5: recover via frame 6's In-Band FEC!
        let mut recovered = [0i16; FRAME_SAMPLES];
        let used_fec = dec.conceal_loss(Some(&packets[6]), &mut recovered);
        assert!(used_fec, "Opus In-Band FEC should decode from next packet");
        let peak = recovered.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(peak > 1000, "FEC recovered non-silent audio (peak={peak})");

        // Now decode frame 6 normally.
        let mut out = Vec::new();
        dec.decode_packet(&packets[6], &mut out).unwrap();
        assert_eq!(out.len(), FRAME_SAMPLES);

        // Simulate loss of frame 7 with no next packet: native Opus PLC produces smooth audio.
        let mut plc = [0i16; FRAME_SAMPLES];
        let used_fec = dec.conceal_loss(None, &mut plc);
        assert!(!used_fec);
        let plc_peak = plc.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(plc_peak > 1000, "Opus PLC should synthesize non-silent continuation (peak={plc_peak})");
    }

    #[test]
    fn jitter_buffer_reorders_out_of_order_packets_and_triggers_fec_on_real_loss() {
        let mut jb = AdaptiveJitterBuffer::new(1, 4);
        let t0 = Instant::now();

        // Packet 100 arrives, primes immediately at min_frames=1.
        jb.push(100, vec![100], t0);
        assert_eq!(jb.pop_frame(), PlayoutFrame::Packet(vec![100]));

        // Packet 102 arrives BEFORE 101 (reordered!).
        jb.push(102, vec![102], t0 + Duration::from_millis(20));
        jb.push(101, vec![101], t0 + Duration::from_millis(22));
        // Both play in exact order!
        assert_eq!(jb.pop_frame(), PlayoutFrame::Packet(vec![101]));
        assert_eq!(jb.pop_frame(), PlayoutFrame::Packet(vec![102]));
        assert_eq!(jb.stats().reordered, 1);

        // Packet 103 is truly lost; packet 104 arrives -> pop triggers FecFromNext(104), then Packet(104)!
        jb.push(104, vec![104], t0 + Duration::from_millis(60));
        assert_eq!(jb.pop_frame(), PlayoutFrame::FecFromNext(vec![104]));
        assert_eq!(jb.pop_frame(), PlayoutFrame::Packet(vec![104]));
        assert_eq!(jb.stats().fec_recovered, 1);

        // Missing packet 105 with nothing queued -> Conceal!
        assert_eq!(jb.pop_frame(), PlayoutFrame::Conceal);
        assert_eq!(jb.stats().plc_concealed, 1);
    }

    #[test]
    fn jitter_buffer_handles_u16_wraparound_and_trims_bursts() {
        let mut jb = AdaptiveJitterBuffer::new(1, 4);
        let t0 = Instant::now();

        jb.push(65534, vec![1], t0);
        jb.push(65535, vec![2], t0 + Duration::from_millis(20));
        jb.push(0, vec![3], t0 + Duration::from_millis(40));
        assert_eq!(jb.pop_frame(), PlayoutFrame::Packet(vec![1]));
        assert_eq!(jb.pop_frame(), PlayoutFrame::Packet(vec![2]));
        assert_eq!(jb.pop_frame(), PlayoutFrame::Packet(vec![3]));

        // Burst of 10 packets at once must trim down to hard_cap (target+2) so latency stays bounded.
        for seq in 1u16..=10 {
            jb.push(seq, vec![seq as u8], t0 + Duration::from_millis(60));
        }
        assert!(jb.stats().overflow_dropped >= 6);
        let mut drained = Vec::new();
        while let PlayoutFrame::Packet(p) = jb.pop_frame() {
            drained.push(p[0]);
        }
        assert_eq!(*drained.last().unwrap(), 10);
        assert!(drained.len() <= 4);
    }

    #[test]
    fn voice_dsp_removes_dc_offset_and_soft_limits_peaks_without_wrapping() {
        let mut dsp = VoiceDsp::default();
        // Constant DC offset of +8000 must decay close to 0.
        let mut dc = [8000i16; FRAME_SAMPLES];
        for _ in 0..5 {
            dc.fill(8000);
            dsp.process_in_place(&mut dc);
        }
        assert!(dc[FRAME_SAMPLES - 1].abs() < 100, "DC offset should be stripped, got {}", dc[FRAME_SAMPLES - 1]);

        // Extreme peak input must remain strictly bounded and never wrap sign.
        let mut loud = [i16::MAX; FRAME_SAMPLES];
        let mut dsp2 = VoiceDsp::default();
        loud[0] = -32000;
        loud[1] = 32000;
        dsp2.process_in_place(&mut loud[..2]);
        assert!(loud[0] < -25000);
        assert!(loud[1] > 25000);
    }
}
