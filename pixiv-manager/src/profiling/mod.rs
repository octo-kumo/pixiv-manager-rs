//! Profiling telemetry (feature `profiling`).
//!
//! With the feature off every hook is a no-op. CPU sampling needs `pprof`,
//! which is Unix-only; the remaining pieces (allocation tagging, timings,
//! reports, HTTP control server) are portable.

#[cfg(all(feature = "profiling", unix))]
#[path = "cpu.rs"]
pub mod cpu;
#[cfg(all(feature = "profiling", not(unix)))]
#[path = "cpu_stub.rs"]
pub mod cpu;
#[cfg(feature = "profiling")]
pub mod http;
#[cfg(feature = "profiling")]
pub mod memory;
#[cfg(feature = "profiling")]
pub mod report;

#[cfg(feature = "profiling")]
pub use pixivj_rs::tracing;
#[cfg(feature = "profiling")]
pub use pixivj_rs::tracing::{FileOp, PhaseSample, Snapshot};

use std::time::Instant;
/// Timing guard covers early returns as well as a full gallery render.
pub struct Span(&'static str, Instant);
impl Span {
    pub fn start(name: &'static str) -> Self {
        memory::set_tag(name);
        Self(name, Instant::now())
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        let elapsed = self.1.elapsed();
        if self.0 == "view" {
            tracing::record_view(self.0.into(), elapsed)
        } else {
            tracing::record_update(self.0.into(), elapsed)
        }
    }
}

pub fn begin_session() {
    tracing::clear();
    memory::reset();
}

/// Time an async task bucket (e.g. a fetch/resize job). Runs `f` to
/// completion, records its duration under `kind`, returns the result.
#[cfg(feature = "profiling")]
pub async fn timed_task<T>(kind: &'static str, f: impl std::future::Future<Output = T>) -> T {
    memory::set_tag(kind);
    let start = Instant::now();
    let out = f.await;
    tracing::record_task(kind.to_string(), start.elapsed());
    out
}

#[cfg(not(feature = "profiling"))]
pub async fn timed_task<T>(_kind: &'static str, f: impl std::future::Future<Output = T>) -> T {
    f.await
}

/// Duration thresholds (ms) used to classify frame spikes in the report.
pub const SPIKE_MS: &[f64] = &[16.7, 33.3, 100.0];
