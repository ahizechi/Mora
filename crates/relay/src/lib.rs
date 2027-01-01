//! Mora relay library: bridges real FLV bytes to the core delay engine, plus
//! offline `transform` / `selftest` drivers. The networked RTMP transport lives in
//! [`rtmp`] (ingest) and [`egress`] (fan-out to every destination), over the plain-or-TLS
//! socket in `transport` (RTMPS). Offline drivers do not open a network connection.

mod broadcast;
pub mod egress;
pub mod flvfile;
mod metadata;
pub mod rtmp;
mod transport;

/// Cancels owned async tasks and queued blocking jobs on drop. A running blocking
/// call cannot be cancelled and must retain its resource leases until it returns.
pub(crate) struct AbortOnDrop<T>(pub(crate) tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

use anyhow::{bail, Result};
use flvfile::{FlvReader, FlvTag, FlvWriter, TAG_AUDIO, TAG_SCRIPT, TAG_VIDEO};
use std::io::{Read, Write};
use streamshift_core::buffer::Track;
use streamshift_core::config::Config;
use streamshift_core::engine::{Ingest, OutPacket, PacketKind, RelayEngine};
use streamshift_core::flv::{self, ParseError};

/// Generate a fresh per-session local publish token from the OS CSPRNG (128-bit,
/// hex). This is the ingest auth secret; it must be unguessable so
/// a local process can't hijack egress - never a time-based or 32-bit value.
pub fn gen_publish_token() -> String {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).expect("OS CSPRNG unavailable");
    let mut s = String::with_capacity(3 + 32);
    s.push_str("ss-");
    for byte in b {
        use std::fmt::Write;
        let _ = write!(s, "{byte:02x}");
    }
    s
}

/// Redact a stream key from an RTMP URL for logging. Keeps the
/// server and the app and masks everything after them, because a key may itself contain `/`
/// (see [`rtmp::parse_rtmp_url`]). Anything that is not `scheme://server/app/key` shows less.
pub fn redact_key(url: &str) -> String {
    let base = url.split_once('?').map_or(url, |(base, _)| base);
    let Some((scheme, rest)) = base.split_once("://") else {
        return "<redacted>".to_string();
    };
    let mut parts = rest.splitn(3, '/');
    let server = parts.next().unwrap_or_default();
    match (parts.next(), parts.next()) {
        (Some(app), Some(_)) => format!("{scheme}://{server}/{app}/<redacted>"),
        _ => format!("{scheme}://{server}/<redacted>"),
    }
}

/// Convert an FLV tag to an engine ingest unit. Enforces the input guard: rejected
/// (Enhanced-RTMP / non-AVC / non-AAC) tags return an error with the operator message.
/// Empty/truncated tags are skipped (`Ok(None)`).
pub fn ingest_from_tag(tag: &FlvTag) -> Result<Option<Ingest>> {
    let dts = tag.timestamp as i64;
    match tag.tag_type {
        TAG_SCRIPT => Ok(Some(Ingest {
            track: Track::Video,
            kind: PacketKind::Metadata,
            dts,
            cts: 0,
            is_idr: false,
            payload: tag.body.clone(),
        })),
        TAG_VIDEO => match flv::parse_video_tag(&tag.body) {
            Ok(v) => Ok(Some(Ingest {
                track: Track::Video,
                kind: if v.is_sequence_header() {
                    PacketKind::VideoSeqHeader
                } else {
                    PacketKind::Media
                },
                dts,
                cts: v.composition_time,
                is_idr: v.is_idr(),
                payload: tag.body.clone(),
            })),
            Err(ParseError::Rejected(r)) => bail!("{}", r.operator_message()),
            Err(_) => Ok(None),
        },
        TAG_AUDIO => match flv::parse_audio_tag(&tag.body) {
            Ok(a) => Ok(Some(Ingest {
                track: a.track,
                kind: if a.is_sequence_header() {
                    PacketKind::AudioSeqHeader
                } else {
                    PacketKind::Media
                },
                dts,
                cts: 0,
                is_idr: false,
                payload: tag.body.clone(),
            })),
            Err(ParseError::Rejected(r)) => bail!("{}", r.operator_message()),
            Err(_) => Ok(None),
        },
        _ => Ok(None),
    }
}

/// FLV tag type + timestamp for an engine output packet.
pub fn out_tag_header(out: &OutPacket) -> (u8, u32) {
    let tag_type = match out.kind {
        PacketKind::Metadata => TAG_SCRIPT,
        PacketKind::VideoSeqHeader => TAG_VIDEO,
        PacketKind::AudioSeqHeader => TAG_AUDIO,
        PacketKind::Media => match out.track {
            Track::Video => TAG_VIDEO,
            Track::Audio | Track::VodAudio => TAG_AUDIO,
        },
    };
    (tag_type, out.dts.max(0) as u32)
}

/// Report from [`transform`].
#[derive(Debug, Default, Clone, Copy)]
pub struct TransformReport {
    pub tags_in: u64,
    pub media_in: u64,
    pub tags_out: u64,
    pub header_resends: u64,
    pub splices: u64,
    pub max_out_dts: i64,
}

/// Offline FLV→FLV transform through the delay engine at a constant delay. At
/// `delay_ms == 0` this is a passthrough that only rebases timestamps to start at 0;
/// media bodies are written back byte-for-byte. Enforces the input guard on real bytes.
pub fn transform<R: Read, W: Write>(input: R, output: W, delay_ms: i64) -> Result<TransformReport> {
    let mut reader = FlvReader::new(input)?;
    let has_audio = reader.has_audio;
    let has_video = reader.has_video;
    let mut writer = FlvWriter::new(output, has_audio, has_video)?;

    // A generous max delay so the offline run never evicts the file's own content.
    let cfg = Config {
        max_delay_secs: streamshift_core::config::HARD_CAP_MAX_DELAY_SECS,
        default_delay_secs: (delay_ms / 1000).clamp(0, i64::from(u32::MAX)) as u32,
        ..Config::default()
    };
    let mut engine = RelayEngine::new(&cfg);
    let mut report = TransformReport::default();

    let write_out = |writer: &mut FlvWriter<W>,
                     out: &[OutPacket],
                     report: &mut TransformReport|
     -> Result<()> {
        for p in out {
            let (tag_type, ts) = out_tag_header(p);
            writer.write_tag(tag_type, ts, &p.payload)?;
            report.tags_out += 1;
            report.max_out_dts = report.max_out_dts.max(p.dts);
        }
        Ok(())
    };

    // The file's own timestamps are the clock: the engine paces output at 1x against them.
    let mut now = 0i64;
    while let Some(tag) = reader.read_tag()? {
        report.tags_in += 1;
        if let Some(unit) = ingest_from_tag(&tag)? {
            if unit.kind == PacketKind::Media {
                report.media_in += 1;
            }
            engine.ingest(unit);
        }
        now = now.max(tag.timestamp as i64);
        let out = engine.poll(now);
        write_out(&mut writer, &out, &mut report)?;
    }
    // Flush everything still buffered by letting the clock run on. Polling a frozen clock
    // releases only what is already due, which left the delayed tail behind. Ending input
    // also lets a file shorter than the requested delay start from its first keyframe
    // instead of waiting forever. Bounded by another file length plus the delay and 10 s
    // from here (`now` is the file's last timestamp), so an engine that never drains cannot
    // loop forever.
    engine.end_input();
    let file_ms = now;
    let deadline = now + file_ms + delay_ms.max(0) + 10_000;
    loop {
        let out = engine.poll(now);
        write_out(&mut writer, &out, &mut report)?;
        if !engine.output_started() || engine.drained() || now >= deadline {
            break;
        }
        now += 10;
    }
    writer.flush()?;
    let stats = engine.stats();
    report.header_resends = stats.header_resends;
    report.splices = stats.splices;
    Ok(report)
}

/// A synthetic single-track-safe H.264/AAC-ish stream for the self-test (headers +
/// GOPs of interleaved video/audio). Bodies are valid legacy tag headers so the input
/// guard and parsers accept them.
pub fn synthetic_stream(gops: i64) -> Vec<Ingest> {
    const VFRAME_MS: i64 = 33;
    const AFRAME_MS: i64 = 21;
    const GOP_MS: i64 = 2000;
    let mut v = vec![
        Ingest {
            track: Track::Video,
            kind: PacketKind::Metadata,
            dts: 0,
            cts: 0,
            is_idr: false,
            payload: b"onMetaData".to_vec(),
        },
        Ingest {
            track: Track::Video,
            kind: PacketKind::VideoSeqHeader,
            dts: 0,
            cts: 0,
            is_idr: false,
            payload: vec![0x17, 0x00, 0, 0, 0],
        },
        Ingest {
            track: Track::Audio,
            kind: PacketKind::AudioSeqHeader,
            dts: 0,
            cts: 0,
            is_idr: false,
            payload: vec![0xAF, 0x00, 0x11, 0x90],
        },
    ];
    for g in 0..gops {
        let base = g * GOP_MS;
        let mut t = base;
        let mut first = true;
        while t < base + GOP_MS {
            // Video tag body: FrameType|CodecID, AVCPacketType=1 (NALU), CTS=0, then payload.
            let frame_type = if first { 0x17 } else { 0x27 }; // key vs inter, AVC
            let mut body = vec![frame_type, 0x01, 0, 0, 0];
            body.extend_from_slice(&[(g as u8), (t as u8), 0xAB]);
            v.push(Ingest {
                track: Track::Video,
                kind: PacketKind::Media,
                dts: t,
                cts: 0,
                is_idr: first,
                payload: body,
            });
            first = false;
            t += VFRAME_MS;
        }
        let mut a = base;
        while a < base + GOP_MS {
            let body = vec![0xAF, 0x01, (a as u8), 0xCD]; // AAC raw frame
            v.push(Ingest {
                track: Track::Audio,
                kind: PacketKind::Media,
                dts: a,
                cts: 0,
                is_idr: false,
                payload: body,
            });
            a += AFRAME_MS;
        }
    }
    v
}

/// Report from [`selftest`].
#[derive(Debug, Clone)]
pub struct SelftestReport {
    pub steps: Vec<String>,
    pub emitted: u64,
    pub splices: u64,
    pub header_resends: u64,
    pub monotonic_ok: bool,
    pub payloads_identical: bool,
}

/// In-process end-to-end check: run a synthetic stream through the engine with a
/// couple of live delay changes, and verify per-track output DTS is strictly
/// increasing and media payloads pass through byte-for-byte.
pub fn selftest() -> SelftestReport {
    let stream = synthetic_stream(20);
    let ingest_media: Vec<Vec<u8>> = stream
        .iter()
        .filter(|u| u.kind == PacketKind::Media)
        .map(|u| u.payload.clone())
        .collect();

    let cfg = Config {
        default_delay_secs: 0,
        max_delay_secs: 60,
        ..Config::default()
    };
    let mut engine = RelayEngine::new(&cfg);
    for u in &stream {
        engine.ingest(u.clone());
    }

    let mut steps = Vec::new();
    let mut all: Vec<OutPacket> = Vec::new();
    let mut now = 0i64;
    let schedule = [(0i64, None), (4_000, Some(6_000)), (16_000, Some(0))];
    let mut si = 0;
    while now <= 45_000 {
        if si < schedule.len() && now >= schedule[si].0 {
            if let Some(d) = schedule[si].1 {
                engine.set_delay_ms(d);
                steps.push(format!("t={}ms  set delay → {}ms", now, d));
            }
            si += 1;
        }
        all.extend(engine.poll(now));
        now += 20;
    }

    // Monotonic per track?
    let mut last = [i64::MIN, i64::MIN];
    let mut monotonic_ok = true;
    for p in all.iter().filter(|p| p.kind == PacketKind::Media) {
        let i = matches!(p.track, Track::Audio) as usize;
        if p.dts <= last[i] {
            monotonic_ok = false;
        }
        last[i] = p.dts;
    }

    // Every emitted media payload must be one that was ingested (byte-identical).
    let payloads_identical = all
        .iter()
        .filter(|p| p.kind == PacketKind::Media)
        .all(|p| ingest_media.contains(&p.payload));

    let stats = engine.stats();
    SelftestReport {
        steps,
        emitted: all.iter().filter(|p| p.kind == PacketKind::Media).count() as u64,
        splices: stats.splices,
        header_resends: stats.header_resends,
        monotonic_ok,
        payloads_identical,
    }
}

// unit: key redaction and input guards inside the relay; tests/transform_files.rs drives the binary.
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn publish_token_is_random_hex() {
        let a = gen_publish_token();
        let b = gen_publish_token();
        assert!(
            a.starts_with("ss-") && a.len() == 3 + 32,
            "128-bit hex token"
        );
        assert_ne!(a, b, "tokens must be per-session random (CSPRNG)");
        assert!(a[3..].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn redaction_hides_the_key() {
        let r = redact_key("rtmp://live.twitch.tv/app/live_123456_secretkey");
        assert!(!r.contains("secretkey"));
        assert!(r.contains("app"));
        assert!(redact_key("rtmp://x/app/key?bandwidthtest=true").contains("<redacted>"));
        // RTMPS URLs go through the same logging paths and must redact identically.
        let s = redact_key("rtmps://live.example.com/app/live_987_tlssecret");
        assert!(!s.contains("tlssecret"), "{s}");
        assert!(s.starts_with("rtmps://live.example.com/app/"), "{s}");
    }

    #[test]
    fn redaction_hides_a_key_that_contains_a_slash() {
        // `parse_rtmp_url` takes everything after the app as the key, slashes included.
        for url in [
            "rtmp://live.example.com/app/first/second",
            "rtmps://live.example.com:443/app/first/second/third?auth=first/second",
            "rtmp://live.example.com/app/first/",
        ] {
            let shown = redact_key(url);
            for part in ["first", "second", "third", "auth"] {
                assert!(!shown.contains(part), "{shown}");
            }
            assert!(shown.contains("live.example.com"), "{shown}");
            assert!(shown.ends_with("/app/<redacted>"), "{shown}");
        }
        // Without an app and a key there is nothing safe to show after the server.
        assert_eq!(
            redact_key("rtmp://live.example.com/onlypart"),
            "rtmp://live.example.com/<redacted>"
        );
        assert_eq!(redact_key("first/second"), "<redacted>");
    }

    #[test]
    fn input_guard_rejects_enhanced_on_real_tag() {
        // Enhanced video FLV tag (IsExHeader bit set).
        let mut body = vec![0x80u8 | 0x01];
        body.extend_from_slice(b"hvc1");
        let tag = FlvTag {
            tag_type: TAG_VIDEO,
            timestamp: 0,
            body,
        };
        let err = ingest_from_tag(&tag).unwrap_err().to_string();
        assert!(err.to_lowercase().contains("enhanced broadcasting"));
    }

    fn flv_of(stream: &[Ingest]) -> Vec<u8> {
        let mut flv = Vec::new();
        {
            let mut w = FlvWriter::new(&mut flv, true, true).unwrap();
            for u in stream {
                let tt = match (u.kind, u.track) {
                    (PacketKind::Metadata, _) => TAG_SCRIPT,
                    (_, Track::Video) => TAG_VIDEO,
                    (_, Track::Audio | Track::VodAudio) => TAG_AUDIO,
                };
                w.write_tag(tt, u.dts as u32, &u.payload).unwrap();
            }
        }
        flv
    }

    /// Media bodies of an FLV, sequence headers (AVCPacketType/AACPacketType 0) excluded.
    fn media_bodies(flv: &[u8]) -> Vec<Vec<u8>> {
        let mut r = FlvReader::new(Cursor::new(flv)).unwrap();
        let mut bodies = Vec::new();
        while let Some(t) = r.read_tag().unwrap() {
            if (t.tag_type == TAG_VIDEO || t.tag_type == TAG_AUDIO) && t.body.get(1) != Some(&0x00)
            {
                bodies.push(t.body);
            }
        }
        bodies
    }

    #[test]
    fn transform_passes_every_media_body_through_unchanged_at_any_delay() {
        // Only timestamps are rebased; every body comes back byte-for-byte, and a delay must
        // not lose the delayed tail at the end of the file.
        let stream = synthetic_stream(10);
        let flv_in = flv_of(&stream);
        let mut expected: Vec<Vec<u8>> = stream
            .iter()
            .filter(|u| u.kind == PacketKind::Media)
            .map(|u| u.payload.clone())
            .collect();
        expected.sort();
        for delay in [0, 4_000, 10_000] {
            let mut flv_out = Vec::new();
            let report = transform(Cursor::new(&flv_in), &mut flv_out, delay).unwrap();
            assert_eq!(report.media_in as usize, expected.len());
            let mut out = media_bodies(&flv_out);
            out.sort();
            assert_eq!(
                out.len(),
                expected.len(),
                "delay {delay}: {} of {} media bodies written",
                out.len(),
                expected.len()
            );
            assert!(out == expected, "delay {delay}: media bodies changed");
        }
    }

    #[test]
    fn selftest_passes() {
        let r = selftest();
        assert!(r.monotonic_ok, "output must be per-track monotonic");
        assert!(
            r.payloads_identical,
            "media must pass through byte-identically"
        );
        assert!(r.emitted > 0 && r.splices >= 2);
    }
}
