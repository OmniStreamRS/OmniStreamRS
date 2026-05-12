use crate::utils::config::{LogConfig, RollingStrategy};
use chrono::Local;
use std::str::FromStr;
use tracing::subscriber;
use tracing_appender::rolling::{self, Rotation};
use tracing_subscriber::fmt::format::{FmtSpan, Writer};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::{fmt, EnvFilter};

pub fn init_logger(log: &LogConfig) -> anyhow::Result<()> {
    let env_filter = EnvFilter::from_str(&log.level).unwrap_or_else(|_| EnvFilter::new(&log.level));

    let console_layer = if log.console.enabled {
        Some(
            fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(true)
                .with_line_number(true)
                .with_timer(CustomTimer::new("%Y-%m-%d %H:%M:%S%.3f"))
                .with_span_events(FmtSpan::CLOSE),
        )
    } else {
        None
    };

    let rotation = match log.file.rolling {
        RollingStrategy::Never => Rotation::NEVER,
        RollingStrategy::Minutely => Rotation::MINUTELY,
        RollingStrategy::Hourly => Rotation::HOURLY,
        RollingStrategy::Daily => Rotation::DAILY,
    };

    let file_layer = if log.file.enabled {
        let file_appender = rolling::Builder::new()
            .rotation(rotation)
            .filename_suffix("log")
            .build(log.file.directory.clone())
            .map_err(|e| anyhow::anyhow!("{}", e))?;

        Some(
            fmt::layer()
                .with_writer(file_appender)
                .with_ansi(false)
                .with_timer(CustomTimer::new("%Y-%m-%d %H:%M:%S%.3f"))
                .with_span_events(FmtSpan::CLOSE),
        )
    } else {
        None
    };

    let subscriber = tracing_subscriber::registry()
        .with(env_filter)
        .with(console_layer)
        .with(file_layer);

    subscriber::set_global_default(subscriber)
        .map_err(|e| anyhow::anyhow!("Failed to set global subscriber: {}", e))?;
    Ok(())
}

struct CustomTimer {
    format: String,
}

impl CustomTimer {
    fn new(format: &str) -> Self {
        Self {
            format: format.to_string(),
        }
    }
}

impl fmt::time::FormatTime for CustomTimer {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        let now = Local::now();
        write!(w, "{} ", now.format(&self.format))
    }
}
