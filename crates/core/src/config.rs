//! Configuration schema and ring-buffer sizing - the single source of truth for
//! Mora's numeric policy.
//!
//! Secret handling (the Twitch key, the local publish token) is an app/relay
//! concern and is *not* modelled here - this module holds only the numeric and
//! policy values that the buffer/delay engine needs, so it stays pure and testable.

use std::fmt;

/// Design rate for warnings and budgets: 8.5 Mbps in total, the most Twitch ingest accepts.
/// An 8000 kbps video stream with ~160 kbps AAC and FLV/chunk framing measures about
/// 8.2 Mbps, so it stays under. Bytes per second. The UI warns above the same value.
///
/// This is a *budget ceiling to size against*, not a measured floor. Real occupancy is
/// measured at runtime.
pub const DESIGN_RATE_BYTES_PER_SEC: u64 = 1_062_500;
/// Absolute encoded-ring budget; storage grows on demand and is normally bounded by DTS age.
// Two independently bounded inputs share the previous 512 MiB total budget.
// 180 s at 1.0625 MB/s plus 15% headroom needs 219.9 MB per input.
pub const MAX_RING_BYTES: u64 = 256 * 1024 * 1024;

/// Rate-estimate safety margin when deriving achievable delay from the hard byte cap.
/// Normal retention is bounded separately by configured delay plus GOP headroom.
pub const HEADROOM_FRAC: f64 = 0.15;

/// Shipped default for the user-facing "longest delay".
pub const DEFAULT_MAX_DELAY_SECS: u32 = 120;

/// Hard cap on the user-selectable longest delay (RAM guard rail).
pub const HARD_CAP_MAX_DELAY_SECS: u32 = 180;
/// Longest-delay choices shared by desktop commands and persisted scene settings.
pub const ALLOWED_MAX_DELAYS: [i64; 3] = [60, 120, 180];

/// Twitch contribution keyframe interval. Splice granularity.
pub const KEYFRAME_INTERVAL_SECS: u32 = 2;

/// Absolute floor on ring headroom regardless of delay: a few GOPs, so even a
/// 0-delay ring can hold enough to splice cleanly.
pub const MIN_HEADROOM_GOPS: u32 = 4;

/// Validation failure for a [`Config`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// `max_delay_secs` is 0 or exceeds [`HARD_CAP_MAX_DELAY_SECS`].
    MaxDelayOutOfRange { got: u32, cap: u32 },
    /// `default_delay_secs` exceeds `max_delay_secs`.
    DefaultDelayTooLarge { default_secs: u32, max_secs: u32 },
    /// `default_delay_secs` is not a multiple of the keyframe interval (delay
    /// changes land on GOP boundaries, so the default should too).
    DefaultDelayNotGopAligned { default_secs: u32, gop_secs: u32 },
    /// Two of the three loopback ports (relay ingest, overlay, chat dock) are the same.
    PortCollision { port: u16 },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::MaxDelayOutOfRange { got, cap } => write!(
                f,
                "longest delay {got}s is out of range (must be 1..={cap}s)"
            ),
            ConfigError::DefaultDelayTooLarge { default_secs, max_secs } => write!(
                f,
                "default delay {default_secs}s exceeds the longest delay {max_secs}s"
            ),
            ConfigError::DefaultDelayNotGopAligned { default_secs, gop_secs } => write!(
                f,
                "default delay {default_secs}s is not a multiple of the {gop_secs}s keyframe interval"
            ),
            ConfigError::PortCollision { port } => {
                write!(f, "two local servers cannot share port {port}")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// The numeric/policy configuration for a relay session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// User-facing "longest delay" (seconds). Bounds the slider and the ring.
    pub max_delay_secs: u32,
    /// Delay applied by default when a session starts (seconds).
    pub default_delay_secs: u32,
    /// Keyframe interval / splice granularity (seconds).
    pub keyframe_interval_secs: u32,
    /// Loopback RTMP ingest port (OBS points here).
    pub relay_port: u16,
    /// Loopback read-only overlay HTTP port.
    pub overlay_port: u16,
    /// Loopback read-only chat-dock HTTP port (the OBS custom browser dock).
    pub chat_port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            max_delay_secs: DEFAULT_MAX_DELAY_SECS,
            default_delay_secs: 0,
            keyframe_interval_secs: KEYFRAME_INTERVAL_SECS,
            relay_port: 1935,
            overlay_port: 3737,
            chat_port: 3738,
        }
    }
}

impl Config {
    /// Validate all interdependent invariants. Returns the first violation found.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.max_delay_secs == 0 || self.max_delay_secs > HARD_CAP_MAX_DELAY_SECS {
            return Err(ConfigError::MaxDelayOutOfRange {
                got: self.max_delay_secs,
                cap: HARD_CAP_MAX_DELAY_SECS,
            });
        }
        if self.default_delay_secs > self.max_delay_secs {
            return Err(ConfigError::DefaultDelayTooLarge {
                default_secs: self.default_delay_secs,
                max_secs: self.max_delay_secs,
            });
        }
        if self.keyframe_interval_secs != 0
            && !self
                .default_delay_secs
                .is_multiple_of(self.keyframe_interval_secs)
        {
            return Err(ConfigError::DefaultDelayNotGopAligned {
                default_secs: self.default_delay_secs,
                gop_secs: self.keyframe_interval_secs,
            });
        }
        // Three servers now bind loopback: RTMP ingest, the delay overlay, and the chat
        // dock. Any pair sharing a port means one of them silently fails to bind, so all
        // three pairs are checked rather than just the original two.
        for (a, b) in [
            (self.relay_port, self.overlay_port),
            (self.relay_port, self.chat_port),
            (self.overlay_port, self.chat_port),
        ] {
            if a == b {
                return Err(ConfigError::PortCollision { port: a });
            }
        }
        Ok(())
    }

    /// Hard memory limit, independent of the user's bitrate. DTS age bounds normal retention.
    pub fn ring_capacity_bytes(&self) -> u64 {
        MAX_RING_BYTES
    }

    /// Capacity expressed in seconds of the design-rate stream. Always strictly
    /// greater than `max_delay_secs`.
    pub fn capacity_secs(&self) -> f64 {
        self.ring_capacity_bytes() as f64 / DESIGN_RATE_BYTES_PER_SEC as f64
    }
}

// unit: configuration limits checked before any stream exists.
#[cfg(test)]
mod tests {
    // Tests build a valid default then poke one field to exercise a single
    // validation path - the readable idiom for this, so the lint is muted here only.
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    #[test]
    fn default_config_is_valid() {
        assert_eq!(Config::default().validate(), Ok(()));
    }

    #[test]
    fn default_capacity_is_greater_than_max_delay() {
        // The core sizing rule: capacity in seconds must exceed max user delay,
        // so a full-delay stream never evicts unsent content.
        let c = Config::default();
        assert!(
            c.capacity_secs() > c.max_delay_secs as f64,
            "capacity {:.1}s must exceed max delay {}s",
            c.capacity_secs(),
            c.max_delay_secs
        );
    }

    #[test]
    fn capacity_exceeds_the_longest_allowed_delay_at_the_warning_rate() {
        // The fixed byte limit must hold the hard-cap delay at the design (warning) rate,
        // so raising either constant cannot quietly break the sizing rule.
        let mut c = Config::default();
        c.max_delay_secs = HARD_CAP_MAX_DELAY_SECS;
        assert_eq!(c.validate(), Ok(()));
        assert!(
            c.capacity_secs() > HARD_CAP_MAX_DELAY_SECS as f64,
            "capacity {:.1}s must exceed {HARD_CAP_MAX_DELAY_SECS}s",
            c.capacity_secs()
        );
    }

    #[test]
    fn rejects_zero_and_over_cap_max_delay() {
        let mut c = Config::default();
        c.max_delay_secs = 0;
        assert!(matches!(
            c.validate(),
            Err(ConfigError::MaxDelayOutOfRange { .. })
        ));
        c.max_delay_secs = HARD_CAP_MAX_DELAY_SECS + 1;
        assert!(matches!(
            c.validate(),
            Err(ConfigError::MaxDelayOutOfRange { .. })
        ));
        c.max_delay_secs = HARD_CAP_MAX_DELAY_SECS;
        // still needs default<=max etc., default 0 is fine:
        assert_eq!(c.validate(), Ok(()));
    }

    #[test]
    fn rejects_default_delay_greater_than_max() {
        let mut c = Config::default();
        c.max_delay_secs = 60;
        c.default_delay_secs = 120;
        assert_eq!(
            c.validate(),
            Err(ConfigError::DefaultDelayTooLarge {
                default_secs: 120,
                max_secs: 60
            })
        );
    }

    #[test]
    fn rejects_non_gop_aligned_default() {
        let mut c = Config::default();
        c.default_delay_secs = 30; // multiple of 2 - ok
        assert_eq!(c.validate(), Ok(()));
        c.default_delay_secs = 15; // not a multiple of 2
        assert!(matches!(
            c.validate(),
            Err(ConfigError::DefaultDelayNotGopAligned { .. })
        ));
    }

    /// Every pair of loopback ports has to be checked, not just relay-vs-overlay: the chat
    /// dock is a third server and a silent bind failure would look like "the dock is broken".
    #[test]
    fn rejects_port_collision() {
        let mut c = Config::default();
        c.overlay_port = c.relay_port;
        assert_eq!(
            c.validate(),
            Err(ConfigError::PortCollision { port: c.relay_port })
        );

        let mut c = Config::default();
        c.chat_port = c.relay_port;
        assert_eq!(
            c.validate(),
            Err(ConfigError::PortCollision { port: c.relay_port })
        );

        let mut c = Config::default();
        c.chat_port = c.overlay_port;
        assert_eq!(
            c.validate(),
            Err(ConfigError::PortCollision {
                port: c.overlay_port
            })
        );

        // The shipped defaults must of course be mutually distinct.
        assert_eq!(Config::default().validate(), Ok(()));
    }

    #[test]
    fn error_messages_are_human_readable() {
        let e = ConfigError::MaxDelayOutOfRange { got: 999, cap: 300 };
        assert!(e.to_string().contains("999"));
        assert!(e.to_string().contains("300"));
    }
}
