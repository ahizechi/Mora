//! Bounded, internal metadata representation carried through the opaque delay engine.
//! Audio/video bytes are never deserialized or changed here.
use anyhow::{bail, Result};
use rml_rtmp::sessions::StreamMetadata;
use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(remote = "StreamMetadata")]
struct Metadata {
    video_width: Option<u32>,
    video_height: Option<u32>,
    video_codec_id: Option<u32>,
    video_frame_rate: Option<f32>,
    video_bitrate_kbps: Option<u32>,
    audio_codec_id: Option<u32>,
    audio_bitrate_kbps: Option<u32>,
    audio_sample_rate: Option<u32>,
    audio_channels: Option<u32>,
    audio_is_stereo: Option<bool>,
    encoder: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Stored(#[serde(with = "Metadata")] StreamMetadata);

pub(crate) fn encode(metadata: &StreamMetadata) -> Result<Vec<u8>> {
    if metadata
        .encoder
        .as_ref()
        .is_some_and(|s| s.len() > MAX_BYTES / 2)
        || metadata.video_frame_rate.is_some_and(|v| !v.is_finite())
    {
        bail!("invalid or oversized stream metadata");
    }
    let bytes = serde_json::to_vec(&Stored(metadata.clone()))?;
    if bytes.len() > MAX_BYTES {
        bail!("stream metadata is too large");
    }
    Ok(bytes)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<StreamMetadata> {
    if bytes.len() > MAX_BYTES {
        bail!("stream metadata is too large");
    }
    Ok(serde_json::from_slice::<Stored>(bytes)?.0)
}

// unit: hostile AMF metadata bounds.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metadata_roundtrip_preserves_fields_and_rejects_unbounded_input() {
        let value = StreamMetadata {
            video_width: Some(1080),
            video_height: Some(1920),
            video_codec_id: Some(7),
            video_frame_rate: Some(59.94),
            video_bitrate_kbps: Some(6000),
            audio_codec_id: Some(10),
            audio_bitrate_kbps: Some(160),
            audio_sample_rate: Some(48000),
            audio_channels: Some(2),
            audio_is_stereo: Some(true),
            encoder: Some("OBS · vertical".into()),
        };
        assert_eq!(decode(&encode(&value).unwrap()).unwrap(), value);
        let mut too_big = value;
        too_big.encoder = Some("x".repeat(MAX_BYTES));
        assert!(encode(&too_big).is_err());
        assert!(decode(&vec![b' '; MAX_BYTES + 1]).is_err());
        assert!(decode(b"{not metadata").is_err());
    }
}
