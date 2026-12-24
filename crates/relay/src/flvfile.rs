//! Minimal FLV container reader/writer (real bytes) for the offline `transform` /
//! `selftest` paths. We only touch the container framing; tag *bodies* are parsed by
//! [`streamshift_core::flv`] and never re-encoded.
//!
//! FLV layout: a 9-byte header (`"FLV"`, version, flags, data-offset), then a stream
//! of tags each preceded in the file by the previous tag's size. A tag is
//! `type(1) size(3) timestamp(3) timestamp_ext(1) stream_id(3) body[size]`.

use std::io::{self, Read, Write};

/// FLV tag type: audio.
pub const TAG_AUDIO: u8 = 8;
/// FLV tag type: video.
pub const TAG_VIDEO: u8 = 9;
/// FLV tag type: script data (`onMetaData`).
pub const TAG_SCRIPT: u8 = 18;

/// One FLV tag: type, 32-bit millisecond timestamp, and the raw body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlvTag {
    pub tag_type: u8,
    pub timestamp: u32,
    pub body: Vec<u8>,
}

/// Streaming FLV reader.
#[derive(Debug)]
pub struct FlvReader<R: Read> {
    inner: R,
    pub has_audio: bool,
    pub has_video: bool,
}

impl<R: Read> FlvReader<R> {
    /// Read and validate the 9-byte FLV header + first `PreviousTagSize0`.
    pub fn new(mut inner: R) -> io::Result<Self> {
        let mut hdr = [0u8; 9];
        inner.read_exact(&mut hdr)?;
        if &hdr[0..3] != b"FLV" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not an FLV file",
            ));
        }
        let flags = hdr[4];
        let data_offset = u32::from_be_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]);
        if data_offset < 9 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bad FLV data offset",
            ));
        }
        // Skip any extra header bytes, then PreviousTagSize0 (4 bytes). `data_offset` is a
        // full 32-bit field from an untrusted file, so never pre-allocate `data_offset - 9`
        // bytes (a corrupt header of 0xFFFFFFFF would try to allocate ~4 GB). Stream the
        // skip through a fixed sink, and still treat a short read as a truncated header.
        let extra = u64::from(data_offset - 9);
        let skipped = io::copy(&mut inner.by_ref().take(extra), &mut io::sink())?;
        if skipped != extra {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "FLV header truncated before data offset",
            ));
        }
        let mut prev = [0u8; 4];
        inner.read_exact(&mut prev)?;
        Ok(FlvReader {
            inner,
            has_audio: flags & 0x04 != 0,
            has_video: flags & 0x01 != 0,
        })
    }

    /// Read the next tag, or `None` at clean EOF.
    pub fn read_tag(&mut self) -> io::Result<Option<FlvTag>> {
        let mut hdr = [0u8; 11];
        match self.inner.read_exact(&mut hdr[..1]) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        self.inner.read_exact(&mut hdr[1..])?;
        let tag_type = hdr[0] & 0x1F;
        let size = u32::from_be_bytes([0, hdr[1], hdr[2], hdr[3]]) as usize;
        // 24-bit timestamp with the extended byte as the *high* byte.
        let ts = u32::from_be_bytes([hdr[7], hdr[4], hdr[5], hdr[6]]);
        let mut body = vec![0u8; size];
        self.inner.read_exact(&mut body)?;
        let mut prev = [0u8; 4];
        self.inner.read_exact(&mut prev)?;
        Ok(Some(FlvTag {
            tag_type,
            timestamp: ts,
            body,
        }))
    }
}

/// Streaming FLV writer.
pub struct FlvWriter<W: Write> {
    inner: W,
}

impl<W: Write> FlvWriter<W> {
    /// Write the FLV header + `PreviousTagSize0`.
    pub fn new(mut inner: W, has_audio: bool, has_video: bool) -> io::Result<Self> {
        let flags = (has_audio as u8) << 2 | (has_video as u8);
        inner.write_all(b"FLV")?;
        inner.write_all(&[1, flags])?;
        inner.write_all(&9u32.to_be_bytes())?; // DataOffset
        inner.write_all(&0u32.to_be_bytes())?; // PreviousTagSize0
        Ok(FlvWriter { inner })
    }

    /// Write one tag followed by its `PreviousTagSize`.
    pub fn write_tag(&mut self, tag_type: u8, timestamp: u32, body: &[u8]) -> io::Result<()> {
        let size = body.len() as u32;
        let mut hdr = [0u8; 11];
        hdr[0] = tag_type;
        hdr[1..4].copy_from_slice(&size.to_be_bytes()[1..4]);
        // Low 24 bits then the extended high byte.
        hdr[4] = (timestamp >> 16) as u8;
        hdr[5] = (timestamp >> 8) as u8;
        hdr[6] = timestamp as u8;
        hdr[7] = (timestamp >> 24) as u8;
        // stream id already zero
        self.inner.write_all(&hdr)?;
        self.inner.write_all(body)?;
        let prev = 11 + size;
        self.inner.write_all(&prev.to_be_bytes())?;
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

// unit: hostile FLV files; tests/transform_files.rs drives the binary with real ones.
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn round_trips_tags_byte_for_byte() {
        let mut buf = Vec::new();
        {
            let mut w = FlvWriter::new(&mut buf, true, true).unwrap();
            w.write_tag(TAG_SCRIPT, 0, b"onMetaData").unwrap();
            w.write_tag(TAG_VIDEO, 0, &[0x17, 0x00, 0, 0, 0]).unwrap(); // AVC seq header
            w.write_tag(TAG_VIDEO, 33, &[0x17, 0x01, 0, 0, 0, 9, 9])
                .unwrap();
            w.write_tag(TAG_AUDIO, 0, &[0xAF, 0x00, 0x12, 0x10])
                .unwrap();
            // Timestamp needing the extended byte.
            w.write_tag(TAG_VIDEO, 0x0100_0005, &[0x27, 0x01, 0, 0, 0])
                .unwrap();
        }
        let mut r = FlvReader::new(Cursor::new(&buf)).unwrap();
        assert!(r.has_audio && r.has_video);
        let t0 = r.read_tag().unwrap().unwrap();
        assert_eq!(t0.tag_type, TAG_SCRIPT);
        assert_eq!(t0.body, b"onMetaData");
        let t1 = r.read_tag().unwrap().unwrap();
        assert_eq!(t1.timestamp, 0);
        let t2 = r.read_tag().unwrap().unwrap();
        assert_eq!(t2.timestamp, 33);
        assert_eq!(t2.body, vec![0x17, 0x01, 0, 0, 0, 9, 9]);
        let _t3 = r.read_tag().unwrap().unwrap();
        let t4 = r.read_tag().unwrap().unwrap();
        assert_eq!(
            t4.timestamp, 0x0100_0005,
            "extended timestamp survives round-trip"
        );
        assert!(r.read_tag().unwrap().is_none(), "clean EOF");
    }

    #[test]
    fn rejects_non_flv() {
        let bad = b"NOTFLVDATA............";
        assert!(FlvReader::new(Cursor::new(&bad[..])).is_err());
    }

    #[test]
    fn rejects_oversized_data_offset_without_huge_alloc() {
        // A corrupt header claims a ~4 GB data offset but supplies no body. This must fail
        // fast (truncated header) rather than trying to allocate `data_offset - 9` bytes.
        // The test completing at all proves we no longer pre-allocate that buffer.
        let mut bad = Vec::new();
        bad.extend_from_slice(b"FLV");
        bad.push(1); // version
        bad.push(0x05); // flags: audio + video
        bad.extend_from_slice(&0xFFFF_FFFFu32.to_be_bytes()); // absurd DataOffset
        let err = FlvReader::new(Cursor::new(bad)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }
    #[test]
    fn partial_tag_header_is_distinct_from_clean_end_of_file() {
        let mut data = Vec::new();
        FlvWriter::new(&mut data, true, true).unwrap();
        assert!(FlvReader::new(data.as_slice())
            .unwrap()
            .read_tag()
            .unwrap()
            .is_none());
        data.extend_from_slice(&[TAG_VIDEO, 0, 0, 4]);
        assert_eq!(
            FlvReader::new(data.as_slice())
                .unwrap()
                .read_tag()
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
