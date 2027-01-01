//! FLV / RTMP media-tag parsing and the input guard.
//!
//! We operate at the FLV-tag / RTMP-message level and **never decode media**. The
//! job here is only to read the few header bytes we need - frame type, codec,
//! composition time, AAC packet type - and to **reject Enhanced-RTMP / multitrack /
//! non-AVC / non-AAC input cleanly** rather than mangle it.
//!
//! Every parser is total on adversarial input: truncated or garbage bytes yield a
//! [`ParseError`], never a panic (fuzzed in the tests).
//!
//! ### The Enhanced-RTMP detection trap
//! For **video**, the Enhanced-RTMP `IsExHeader` marker is bit 7 of the first byte.
//! For **audio** you must *not* reuse that rule: a legacy AAC tag has
//! `SoundFormat == 10` (`0b1010`), whose top bit is already 1. Enhanced audio is
//! instead signalled by the `SoundFormat` nibble being `9`. Both are handled below.

use crate::buffer::Track;

/// FourCC codec identifier carried by Enhanced-RTMP headers (e.g. `hvc1`, `av01`).
pub type FourCc = [u8; 4];

/// Why a media tag was rejected by the input guard. Each carries
/// enough to show the operator a precise message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputReject {
    /// Enhanced-RTMP `ExVideoTagHeader` (HEVC/AV1/VP9/multitrack). `IsExHeader` set.
    EnhancedVideo {
        fourcc: Option<FourCc>,
    },
    /// Enhanced-RTMP `ExAudioTagHeader` (multitrack / Opus / FLAC / ...).
    EnhancedAudio {
        fourcc: Option<FourCc>,
    },
    /// Legacy video but not AVC/H.264 (e.g. Sorenson, VP6).
    NonAvcVideo {
        codec_id: u8,
    },
    /// Legacy audio but not AAC (e.g. MP3, PCM, Speex).
    NonAacAudio {
        sound_format: u8,
    },
    UnsupportedAacConfiguration,
}

impl InputReject {
    /// Operator-facing, actionable message.
    pub fn operator_message(&self) -> String {
        match self {
            InputReject::EnhancedVideo { fourcc } => format!(
                "Enhanced Broadcasting / multitrack video detected{}. Mora needs a \
                 single-track H.264 (AVC) CBR stream - turn off Enhanced Broadcasting in OBS \
                 (Settings → Stream) and start again.",
                fourcc_suffix(fourcc)
            ),
            InputReject::EnhancedAudio { fourcc } => format!(
                "Enhanced Broadcasting / multitrack audio detected{}. Use single-track AAC - \
                 turn off Enhanced Broadcasting in OBS and start again.",
                fourcc_suffix(fourcc)
            ),
            InputReject::NonAvcVideo { codec_id } => {
                format!("Unsupported video codec (FLV CodecID {codec_id}). Mora needs H.264 (AVC).")
            }
            InputReject::UnsupportedAacConfiguration => {
                "Use stereo AAC at 48 kHz in your encoder.".into()
            }
            InputReject::NonAacAudio { sound_format } => {
                format!("Unsupported audio codec (FLV SoundFormat {sound_format}). Mora needs AAC.")
            }
        }
    }
}

fn fourcc_suffix(fourcc: &Option<FourCc>) -> String {
    match fourcc {
        Some(f) if f.iter().all(|&b| b.is_ascii_graphic()) => {
            format!(" ({})", String::from_utf8_lossy(f))
        }
        _ => String::new(),
    }
}

/// Failure from parsing a media tag payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The payload was empty.
    Empty,
    /// Not enough bytes to read a required field.
    Truncated { need: usize, got: usize },
    /// The input guard rejected this tag (incompatible codec / Enhanced-RTMP).
    Rejected(InputReject),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::Empty => write!(f, "empty media tag"),
            ParseError::Truncated { need, got } => {
                write!(f, "truncated media tag: need {need} bytes, got {got}")
            }
            ParseError::Rejected(r) => write!(f, "{}", r.operator_message()),
        }
    }
}

impl std::error::Error for ParseError {}

/// FLV video-tag `FrameType` value for an IDR/key frame.
pub const FRAME_TYPE_KEYFRAME: u8 = 1;
/// FLV video `CodecID` value for AVC / H.264.
pub const CODEC_ID_AVC: u8 = 7;
/// FLV audio `SoundFormat` value for AAC.
pub const SOUND_FORMAT_AAC: u8 = 10;
/// `SoundFormat` nibble that signals an Enhanced-RTMP `ExAudioTagHeader`.
pub const SOUND_FORMAT_EX_HEADER: u8 = 9;
/// `AVCPacketType` = AVC sequence header (SPS/PPS in `AVCDecoderConfigurationRecord`).
pub const AVC_SEQ_HEADER: u8 = 0;
/// `AVCPacketType` = one or more NALUs.
pub const AVC_NALU: u8 = 1;
/// `AACPacketType` = `AudioSpecificConfig`.
pub const AAC_SEQ_HEADER: u8 = 0;
/// `AACPacketType` = one raw AAC frame. Enhanced-RTMP's audio packet types use the same two
/// values for a sequence start and a coded frame.
pub const AAC_RAW: u8 = 1;
/// Enhanced-RTMP `AudioPacketType` = multitrack; the real packet type is in the next byte.
const EX_AUDIO_MULTITRACK: u8 = 5;
/// The track id OBS gives its Twitch VOD Track. Track 0 is the stream's own audio.
const VOD_TRACK_ID: u8 = 1;

/// Parsed legacy AVC video tag (the only video we relay).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoTag {
    /// `FrameType`: 1 = key/IDR, 2 = inter, ...
    pub frame_type: u8,
    /// `AVCPacketType`: 0 = seq header, 1 = NALU, 2 = end of sequence.
    pub avc_packet_type: u8,
    /// Composition time offset `CTS = PTS − DTS` (ms), sign-extended from SI24.
    pub composition_time: i32,
}

impl VideoTag {
    /// True for a spliceable IDR: a key frame carrying NALUs.
    pub fn is_idr(&self) -> bool {
        self.frame_type == FRAME_TYPE_KEYFRAME && self.avc_packet_type == AVC_NALU
    }

    /// True for the AVC sequence header (SPS/PPS) that must be re-sent per splice.
    pub fn is_sequence_header(&self) -> bool {
        self.avc_packet_type == AVC_SEQ_HEADER
    }
}

/// Parsed AAC audio tag: the stream's legacy AAC track, or OBS's Twitch VOD Track beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioTag {
    /// [`Track::Audio`] or [`Track::VodAudio`].
    pub track: Track,
    /// 2-bit `SoundRate` enum (0..=3). Never trusted for the true rate - the real
    /// 48 kHz lives in `AudioSpecificConfig`.
    pub sound_rate: u8,
    /// `SoundSize`: 0 = 8-bit, 1 = 16-bit.
    pub sound_size: u8,
    /// `SoundType`: 0 = mono, 1 = stereo.
    pub sound_type: u8,
    /// `AACPacketType`: 0 = `AudioSpecificConfig`, 1 = raw AAC frame.
    pub aac_packet_type: u8,
}

impl AudioTag {
    /// True for the AAC sequence header (`AudioSpecificConfig`) - re-sent per splice.
    pub fn is_sequence_header(&self) -> bool {
        self.aac_packet_type == AAC_SEQ_HEADER
    }
}

/// Parse a legacy AVC video-tag payload. Rejects Enhanced-RTMP and non-AVC.
///
/// `payload` is the FLV `VideoTagBody` / RTMP video message payload (the byte after
/// the tag header onward).
pub fn parse_video_tag(payload: &[u8]) -> Result<VideoTag, ParseError> {
    let &b0 = payload.first().ok_or(ParseError::Empty)?;

    // Check the Enhanced-RTMP IsExHeader bit FIRST, before trusting any nibble.
    if b0 & 0x80 != 0 {
        return Err(ParseError::Rejected(InputReject::EnhancedVideo {
            fourcc: read_fourcc(payload, 1),
        }));
    }

    let frame_type = (b0 >> 4) & 0x0F;
    let codec_id = b0 & 0x0F;
    if codec_id != CODEC_ID_AVC {
        return Err(ParseError::Rejected(InputReject::NonAvcVideo { codec_id }));
    }

    // AVC: 1 header byte + 1 AVCPacketType + 3 CompositionTime (SI24).
    if payload.len() < 5 {
        return Err(ParseError::Truncated {
            need: 5,
            got: payload.len(),
        });
    }
    let avc_packet_type = payload[1];
    let composition_time = sign_extend_i24(u24_be(payload[2], payload[3], payload[4]));

    Ok(VideoTag {
        frame_type,
        avc_packet_type,
        composition_time,
    })
}

/// Parse an AAC audio-tag payload. Rejects non-AAC, and Enhanced-RTMP audio other than the one
/// extra AAC track OBS sends as its Twitch VOD Track.
pub fn parse_audio_tag(payload: &[u8]) -> Result<AudioTag, ParseError> {
    let &b0 = payload.first().ok_or(ParseError::Empty)?;
    let sound_format = (b0 >> 4) & 0x0F;

    // Enhanced audio is SoundFormat nibble 9 (NOT the top bit - legacy AAC's
    // SoundFormat 10 already sets bit 7).
    if sound_format == SOUND_FORMAT_EX_HEADER {
        return parse_vod_audio_tag(payload);
    }

    if sound_format != SOUND_FORMAT_AAC {
        return Err(ParseError::Rejected(InputReject::NonAacAudio {
            sound_format,
        }));
    }

    // AAC: 1 header byte + 1 AACPacketType.
    if payload.len() < 2 {
        return Err(ParseError::Truncated {
            need: 2,
            got: payload.len(),
        });
    }
    if payload[1] == AAC_SEQ_HEADER {
        validate_aac_configuration(&payload[2..])?;
    }
    Ok(AudioTag {
        track: Track::Audio,
        sound_rate: (b0 >> 2) & 0x03,
        sound_size: (b0 >> 1) & 0x01,
        sound_type: b0 & 0x01,
        aac_packet_type: payload[1],
    })
}

/// OBS's Twitch VOD Track (30.2 and later, `flv_packet_audio_ex`): `SoundFormat` 9 with packet
/// type multitrack, then one track's type and packet type, FourCC `mp4a`, the track id, and the
/// `AudioSpecificConfig` or raw AAC frame.
fn parse_vod_audio_tag(payload: &[u8]) -> Result<AudioTag, ParseError> {
    let rejected = |fourcc| Err(ParseError::Rejected(InputReject::EnhancedAudio { fourcc }));
    if payload[0] & 0x0F != EX_AUDIO_MULTITRACK {
        return rejected(read_fourcc(payload, 1));
    }
    let &kind = payload.get(1).ok_or(ParseError::Truncated {
        need: 2,
        got: payload.len(),
    })?;
    let fourcc = read_fourcc(payload, 2);
    // The high nibble is 0 for exactly one track in this message.
    if kind >> 4 != 0 || !matches!(kind, AAC_SEQ_HEADER | AAC_RAW) {
        return rejected(fourcc);
    }
    let (Some(codec), Some(&id)) = (fourcc, payload.get(6)) else {
        return Err(ParseError::Truncated {
            need: 7,
            got: payload.len(),
        });
    };
    if &codec != b"mp4a" || id != VOD_TRACK_ID {
        return rejected(fourcc);
    }
    if kind == AAC_SEQ_HEADER {
        validate_aac_configuration(&payload[7..])?;
    }
    Ok(AudioTag {
        track: Track::VodAudio,
        // What a legacy tag states for the 48 kHz stereo AAC required above.
        sound_rate: 3,
        sound_size: 1,
        sound_type: 1,
        aac_packet_type: kind,
    })
}

/// AAC's FLV SoundRate cannot represent 48 kHz. Read the MPEG-4 AudioSpecificConfig
/// instead, including the explicit-frequency form. The splice clock uses 1024 samples
/// per frame and two channels; SBR/PS and 960-sample GA frames have a different clock.
fn validate_aac_configuration(config: &[u8]) -> Result<(), ParseError> {
    let mut position = 0usize;
    let mut bits = |count: usize| -> Result<u32, ParseError> {
        let end = position + count;
        if end > config.len() * 8 {
            return Err(ParseError::Truncated {
                need: end.div_ceil(8) + 2,
                got: config.len() + 2,
            });
        }
        let mut value = 0;
        while position < end {
            value = (value << 1) | u32::from((config[position / 8] >> (7 - position % 8)) & 1);
            position += 1;
        }
        Ok(value)
    };
    let object = bits(5)?;
    let index = bits(4)?;
    let rate_48k = if index == 15 {
        bits(24)? == 48_000
    } else {
        index == 3
    };
    let channels = bits(4)?;
    if (1..=4).contains(&object) && rate_48k && channels == 2 && bits(1)? == 0 {
        Ok(())
    } else {
        Err(ParseError::Rejected(
            InputReject::UnsupportedAacConfiguration,
        ))
    }
}

/// Read the FourCC at `at` in an Enhanced-RTMP tag, if present.
fn read_fourcc(payload: &[u8], at: usize) -> Option<FourCc> {
    payload.get(at..at + 4).map(|s| {
        let mut f = [0u8; 4];
        f.copy_from_slice(s);
        f
    })
}

#[inline]
fn u24_be(a: u8, b: u8, c: u8) -> u32 {
    ((a as u32) << 16) | ((b as u32) << 8) | (c as u32)
}

/// Sign-extend a 24-bit two's-complement value into `i32`.
#[inline]
fn sign_extend_i24(v: u32) -> i32 {
    let v = v & 0x00FF_FFFF;
    if v & 0x0080_0000 != 0 {
        (v | 0xFF00_0000) as i32
    } else {
        v as i32
    }
}

// unit: hostile and unsupported FLV tags, byte by byte.
#[cfg(test)]
mod tests {
    use super::*;

    // Helper: build a legacy AVC video tag payload.
    fn avc(frame_type: u8, avc_pt: u8, cts: i32) -> Vec<u8> {
        let b0 = (frame_type << 4) | CODEC_ID_AVC;
        let c = (cts as u32) & 0x00FF_FFFF;
        vec![b0, avc_pt, (c >> 16) as u8, (c >> 8) as u8, c as u8]
    }

    #[test]
    fn parses_idr_nalu() {
        let t = parse_video_tag(&avc(1, AVC_NALU, 0)).unwrap();
        assert_eq!(t.frame_type, FRAME_TYPE_KEYFRAME);
        assert!(t.is_idr());
        assert!(!t.is_sequence_header());
    }

    #[test]
    fn keyframe_seq_header_is_not_idr() {
        // A key-frame-flagged AVC sequence header is not a spliceable IDR (no NALUs).
        let t = parse_video_tag(&avc(1, AVC_SEQ_HEADER, 0)).unwrap();
        assert_eq!(t.frame_type, FRAME_TYPE_KEYFRAME);
        assert!(!t.is_idr());
        assert!(t.is_sequence_header());
    }

    #[test]
    fn inter_frame_is_not_keyframe() {
        let t = parse_video_tag(&avc(2, AVC_NALU, 33)).unwrap();
        assert_ne!(t.frame_type, FRAME_TYPE_KEYFRAME);
        assert!(!t.is_idr());
        assert_eq!(t.composition_time, 33);
    }

    #[test]
    fn composition_time_sign_extends_both_ways() {
        assert_eq!(
            parse_video_tag(&avc(2, AVC_NALU, 100))
                .unwrap()
                .composition_time,
            100
        );
        assert_eq!(
            parse_video_tag(&avc(2, AVC_NALU, -100))
                .unwrap()
                .composition_time,
            -100
        );
        // Extremes of the 24-bit signed range.
        assert_eq!(
            parse_video_tag(&avc(2, AVC_NALU, 8_388_607))
                .unwrap()
                .composition_time,
            8_388_607
        );
        assert_eq!(
            parse_video_tag(&avc(2, AVC_NALU, -8_388_608))
                .unwrap()
                .composition_time,
            -8_388_608
        );
    }

    #[test]
    fn rejects_enhanced_video_and_extracts_fourcc() {
        // IsExHeader bit set + FourCC "hvc1".
        let mut p = vec![0x80 | 0x01];
        p.extend_from_slice(b"hvc1");
        match parse_video_tag(&p) {
            Err(ParseError::Rejected(InputReject::EnhancedVideo { fourcc })) => {
                assert_eq!(fourcc, Some(*b"hvc1"));
            }
            other => panic!("expected EnhancedVideo, got {other:?}"),
        }
    }

    #[test]
    fn rejects_non_avc_video() {
        // CodecID 2 = Sorenson H.263, IsExHeader clear.
        let p = vec![(1 << 4) | 2, 0, 0, 0, 0];
        assert_eq!(
            parse_video_tag(&p),
            Err(ParseError::Rejected(InputReject::NonAvcVideo {
                codec_id: 2
            }))
        );
    }

    #[test]
    fn legacy_aac_is_not_mistaken_for_enhanced() {
        // THE trap: legacy AAC raw frame = 0xAF (SoundFormat 10, 44kHz, 16-bit, stereo),
        // whose bit 7 is set. It must parse as AAC, never be flagged Enhanced.
        let p = vec![0xAF, 0x01, 0xDE, 0xAD];
        let t = parse_audio_tag(&p).unwrap();
        assert_eq!(t.aac_packet_type, 1);
        assert_eq!(t.sound_type, 1, "stereo");
    }

    #[test]
    fn parses_aac_sequence_header() {
        let p = vec![0xAF, 0x00, 0x11, 0x90];
        let t = parse_audio_tag(&p).unwrap();
        assert!(t.is_sequence_header());
    }

    #[test]
    fn rejects_enhanced_audio_by_soundformat_nine() {
        // SoundFormat nibble 9 signals ExAudioTagHeader.
        let mut p = vec![0x90];
        p.extend_from_slice(b"Opus");
        match parse_audio_tag(&p) {
            Err(ParseError::Rejected(InputReject::EnhancedAudio { fourcc })) => {
                assert_eq!(fourcc, Some(*b"Opus"));
            }
            other => panic!("expected EnhancedAudio, got {other:?}"),
        }
    }

    /// The bytes OBS 30.2 to 33.0 writes for its second audio track (`flv_packet_audio_ex`).
    fn vod(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut tag = vec![0x95, kind];
        tag.extend_from_slice(b"mp4a\x01");
        tag.extend_from_slice(body);
        tag
    }

    #[test]
    fn accepts_the_twitch_vod_track_and_no_other_enhanced_audio() {
        let header = parse_audio_tag(&vod(0, &[0x11, 0x90])).unwrap();
        assert_eq!(header.track, Track::VodAudio);
        assert!(header.is_sequence_header());
        let frame = parse_audio_tag(&vod(1, &[0x21, 0x10])).unwrap();
        assert_eq!(frame.track, Track::VodAudio);
        assert!(!frame.is_sequence_header());
        assert_eq!(
            parse_audio_tag(&[0xAF, 1, 0x21]).unwrap().track,
            Track::Audio
        );

        // It is held to the stream's own format: this is 44.1 kHz.
        assert!(matches!(
            parse_audio_tag(&vod(0, &[0x12, 0x10])),
            Err(ParseError::Rejected(
                InputReject::UnsupportedAacConfiguration
            ))
        ));
        let changed = |at: usize, byte: u8| {
            let mut tag = vod(1, &[0x21, 0x10]);
            tag[at] = byte;
            tag
        };
        for (name, tag) in [
            ("a third track", changed(6, 2)),
            ("track 0 in enhanced form", changed(6, 0)),
            ("several tracks in one message", changed(1, 0x11)),
            ("another codec", changed(2, b'O')),
            ("one enhanced track outside multitrack", changed(0, 0x91)),
        ] {
            assert!(
                matches!(
                    parse_audio_tag(&tag),
                    Err(ParseError::Rejected(InputReject::EnhancedAudio { .. }))
                ),
                "{name} must be refused"
            );
        }
        // Cut short anywhere before its audio, it is skipped like any other broken tag.
        for len in 1..7 {
            assert!(matches!(
                parse_audio_tag(&vod(1, &[])[..len]),
                Err(ParseError::Truncated { .. })
            ));
        }
    }

    #[test]
    fn rejects_non_aac_audio() {
        // SoundFormat 2 = MP3.
        let p = vec![(2 << 4) | 0x0F, 0x00];
        assert_eq!(
            parse_audio_tag(&p),
            Err(ParseError::Rejected(InputReject::NonAacAudio {
                sound_format: 2
            }))
        );
    }

    #[test]
    fn empty_and_truncated_do_not_panic() {
        assert_eq!(parse_video_tag(&[]), Err(ParseError::Empty));
        assert_eq!(parse_audio_tag(&[]), Err(ParseError::Empty));
        // AVC header present but CTS truncated.
        assert_eq!(
            parse_video_tag(&[(1 << 4) | 7, 1, 0]),
            Err(ParseError::Truncated { need: 5, got: 3 })
        );
        // AAC header byte but no AACPacketType.
        assert_eq!(
            parse_audio_tag(&[0xAF]),
            Err(ParseError::Truncated { need: 2, got: 1 })
        );
    }

    #[test]
    fn operator_messages_are_actionable() {
        let m = InputReject::EnhancedVideo {
            fourcc: Some(*b"hvc1"),
        }
        .operator_message();
        assert!(m.contains("hvc1"));
        assert!(m.to_lowercase().contains("enhanced broadcasting"));
    }

    /// Deterministic fuzz: no input, however malformed, may panic. Every parser must
    /// return `Ok`/`Err` on arbitrary bytes.
    #[test]
    fn fuzz_parsers_never_panic() {
        // Cheap xorshift PRNG so the test is deterministic and dependency-free.
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..50_000 {
            let len = (next() % 12) as usize;
            let buf: Vec<u8> = (0..len).map(|_| (next() & 0xFF) as u8).collect();
            let _ = parse_video_tag(&buf);
            let _ = parse_audio_tag(&buf);
        }
    }
    #[test]
    fn input_uses_asc_rate_and_channels_instead_of_the_flv_sound_rate_flag() {
        assert!(parse_audio_tag(&[0xAF, 0, 0x11, 0x90]).is_ok()); // 48 kHz, stereo
        for header in [[0x12, 0x10], [0x11, 0x88]] {
            // 44.1 kHz stereo or 48 kHz mono
            let rejected = parse_audio_tag(&[0xAF, 0, header[0], header[1]]).unwrap_err();
            assert!(rejected.to_string().contains("48 kHz"));
        }
        // Explicit frequency encoding of AAC-LC stereo, from the same ISO fields.
        let bits = (2u64 << 32) | (15u64 << 28) | (48_000u64 << 4) | 2;
        let padded = (bits << 3).to_be_bytes();
        let mut tag = vec![0xAF, 0];
        tag.extend_from_slice(&padded[3..]);
        assert!(parse_audio_tag(&tag).is_ok());
        assert!(parse_audio_tag(&tag[..5]).is_err());
    }
}
