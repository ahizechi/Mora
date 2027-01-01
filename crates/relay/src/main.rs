//! `streamshift` - the relay CLI.
//!
//! Subcommands:
//! - `selftest`  - run the core delay engine end-to-end in-process and report.
//! - `transform` - offline FLV→FLV through the engine (passthrough/rebase at a delay).
//! - `relay`     - the live RTMP relay on [`streamshift_relay::rtmp`], delay control on stdin.

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, ErrorKind};
use std::path::Path;

#[derive(Parser)]
#[command(
    name = "streamshift",
    version,
    about = "Live-adjustable Twitch stream delay relay"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the core delay engine end-to-end in-process and print a report.
    Selftest,
    /// Offline FLV → FLV through the delay engine (media passed through byte-for-byte).
    Transform {
        /// Input FLV file.
        #[arg(short, long)]
        input: String,
        /// Output FLV file.
        #[arg(short, long)]
        output: String,
        /// Constant delay to apply, in seconds (0 = passthrough + timestamp rebase).
        #[arg(short, long, default_value_t = 0)]
        delay: u32,
    },
    /// Live relay: OBS → 127.0.0.1 ingest → one or more services, delay control on stdin.
    Relay {
        /// Primary destination URL, rtmp://<host>/<app>/<your-key> (e.g. Twitch's
        /// rtmp://<region>.contribute.live-video.net/app/<key>). The key is read from
        /// here or from $MORA_TWITCH_URL; never logged.
        #[arg(long, env = "MORA_TWITCH_URL")]
        twitch_url: String,
        /// Another service to publish to at the same time (multistreaming). Repeat the
        /// flag per destination, or set $MORA_EXTRA_URLS to a comma-separated list.
        #[arg(long = "also", env = "MORA_EXTRA_URLS", value_delimiter = ',')]
        also: Vec<String>,
        /// Local publish token OBS must use as its Stream Key (defends the ingest).
        /// Omit to auto-generate a fresh CSPRNG token (printed on start).
        #[arg(long, env = "MORA_PUBLISH_TOKEN")]
        publish_token: Option<String>,
        /// Loopback ingest port OBS points at.
        #[arg(long, default_value_t = 1935)]
        port: u16,
        /// Longest delay in seconds (bounds RAM; max 180).
        #[arg(long, default_value_t = 120)]
        max_delay: u32,
        /// Delay to start at, in seconds.
        #[arg(long, default_value_t = 0)]
        delay: u32,
    },
}

fn transform_file(
    input_path: &Path,
    output_path: &Path,
    delay_ms: i64,
) -> Result<streamshift_relay::TransformReport> {
    let input = File::open(input_path)?;
    let (output, existing_permissions) = match fs::symlink_metadata(output_path) {
        Ok(_) => {
            let target = fs::canonicalize(output_path)?;
            anyhow::ensure!(
                !same_file::is_same_file(input_path, &target)?,
                "input and output must be different files"
            );
            anyhow::ensure!(target.is_file(), "output must be a regular file");
            let previous = File::options().write(true).open(&target)?;
            (target, Some(previous.metadata()?.permissions()))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => (std::path::absolute(output_path)?, None),
        Err(e) => return Err(e.into()),
    };
    let parent = output
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing output directory"))?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    let result = streamshift_relay::transform(
        BufReader::new(input),
        BufWriter::new(staged.as_file_mut()),
        delay_ms,
    )?;
    staged.as_file().sync_all()?;
    if let Some(permissions) = existing_permissions {
        staged.as_file().set_permissions(permissions)?;
        staged.persist(output)?;
    } else {
        staged.persist_noclobber(output)?;
    }
    Ok(result)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Command::Selftest => {
            let r = streamshift_relay::selftest();
            println!("Mora core self-test");
            println!("──────────────────────────");
            for s in &r.steps {
                println!("  {s}");
            }
            println!();
            println!("  media packets emitted : {}", r.emitted);
            println!("  splices               : {}", r.splices);
            println!("  header re-sends        : {}", r.header_resends);
            println!(
                "  per-track monotonic    : {}",
                if r.monotonic_ok { "PASS" } else { "FAIL" }
            );
            println!(
                "  byte-identical media   : {}",
                if r.payloads_identical { "PASS" } else { "FAIL" }
            );
            if r.monotonic_ok && r.payloads_identical {
                println!("\n✓ core pipeline OK");
                Ok(())
            } else {
                anyhow::bail!("self-test FAILED");
            }
        }
        Command::Transform {
            input,
            output,
            delay,
        } => {
            let r = transform_file(
                Path::new(&input),
                Path::new(&output),
                i64::from(delay) * 1000,
            )?;
            tracing::info!(
                tags_in = r.tags_in,
                media_in = r.media_in,
                tags_out = r.tags_out,
                splices = r.splices,
                header_resends = r.header_resends,
                "transform complete"
            );
            println!(
                "transform: {} tags in ({} media) → {} tags out, {} splices, delay {}s",
                r.tags_in, r.media_in, r.tags_out, r.splices, delay
            );
            Ok(())
        }
        Command::Relay {
            twitch_url,
            also,
            publish_token,
            port,
            max_delay,
            delay,
        } => {
            use streamshift_core::config::{Config, HARD_CAP_MAX_DELAY_SECS};
            use streamshift_relay::egress::{suggest_name, TargetSpec};
            use streamshift_relay::rtmp::{self, RelayConfig};

            let mut targets = Vec::with_capacity(1 + also.len());
            let twitch = std::iter::once((twitch_url, true));
            let also = also.into_iter().map(|url| {
                let vod_track = streamshift_relay::egress::takes_vod_track(&url);
                (url, vod_track)
            });
            for (url, vod_track) in twitch.chain(also) {
                let parsed = rtmp::parse_rtmp_url(&url)?;
                let name = suggest_name(&parsed.host);
                // Never log the key: report only the host and a redacted URL.
                tracing::info!(
                    destination = %name,
                    target_host = %parsed.host,
                    target = %streamshift_relay::redact_key(&url),
                    "destination configured"
                );
                targets.push(TargetSpec {
                    orientation: streamshift_relay::egress::Orientation::Landscape,
                    id: streamshift_relay::gen_publish_token(),
                    name,
                    url,
                    enabled: true,
                    vod_track,
                });
            }

            let max_delay_secs = max_delay.clamp(1, HARD_CAP_MAX_DELAY_SECS);
            let core = Config {
                relay_port: port,
                max_delay_secs,
                default_delay_secs: delay.min(max_delay_secs),
                ..Config::default()
            };
            core.validate().map_err(|e| anyhow::anyhow!("{e}"))?;
            let publish_token = publish_token.unwrap_or_else(streamshift_relay::gen_publish_token);
            let names = targets
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "Mora relay running.\n  OBS → rtmp://127.0.0.1:{port}/live\n  Stream Key (paste into OBS) = {publish_token}\n  Publishing to: {names}\n  Type a number of seconds + Enter to change delay live; 'q' to quit."
            );
            rtmp::run(RelayConfig {
                vertical_publish_token: None,
                relay_port: port,
                publish_token,
                targets,
                core,
            })
            .await
        }
    }
}
