use embassy_time::{Duration, Instant};

use super::radio::Timer;

/// A [`Timer`] implementation based on [`embassy_time`].
///
/// NOTE: a timebase that stalls while the device sleeps under-reports
/// the owed silence. Either use a trustworthy one (e.g. an RTC) or
/// return `None` to let the application manage the waits.
pub struct EmbassyTimer {
    /// The monotonic clock origin, fixed at construction and used by
    /// [`Self::now_ms`].
    origin: Instant,
    /// Time anchor for [`Self::at`]. Set on construction and each
    /// [`Self::reset`].
    start: Instant,
}

impl EmbassyTimer {
    pub fn new() -> Self {
        let start = Instant::now();
        Self { origin: start, start }
    }
}

impl Default for EmbassyTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl Timer for EmbassyTimer {
    fn reset(&mut self) {
        self.start = Instant::now();
    }

    async fn at(&self, millis: u64) {
        embassy_time::Timer::at(self.start + Duration::from_millis(millis)).await
    }

    async fn delay_ms(&self, millis: u64) {
        embassy_time::Timer::after_millis(millis).await
    }

    async fn now_ms(&self) -> Option<u64> {
        Some(self.origin.elapsed().as_millis())
    }
}
