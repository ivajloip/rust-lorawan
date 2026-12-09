/// Uplink scheduler.
///
/// Keeps track of the TS001 §7 join airtime budget, the retransmission
/// interval and the regional airtime ledgers, which survive session resets.
///
/// Also acts as storage for the pending package answers:
/// - certification (FPort 224)
/// - multicast setup answer (FPort 200).
///
/// Answers are sent right away, in priority order, as their own uplink. If
/// one is still pending when the application sends data, it replaces the
/// data.
use crate::region::BandDuty;
use rand_core::RngCore;

pub(crate) struct Scheduler {
    /// Join-cycle state (TS001 §7).
    join: Option<JoinBudget>,
    /// Staged certification answer.
    #[cfg(feature = "certification")]
    certification: Option<heapless::Vec<u8, 256>>,
    /// Whether regional duty-cycle limits are enforced, toggled by the
    /// RegionalDutyCycleCtrlReq certification command.
    #[cfg(feature = "certification")]
    pub(crate) duty_cycle_enforcement: bool,
    /// Staged multicast setup answers.
    #[cfg(feature = "multicast")]
    multicast_setup: Option<heapless::Vec<u8, 256>>,
    /// The regional airtime ledgers, one per duty-cycle band seen so far.
    bands: [Option<BandBudget>; MAX_BANDS],
}

/// The most duty-cycle bands of any region (EU868).
// TODO: use a feature-based const sized to the selected regions.
pub(crate) const MAX_BANDS: usize = 7;
const HOUR_MS: u64 = 3_600_000;

// TS001 §7 Table 56:
// the first hour (1 %) and the next ten hours (0.1 %) both allow 36 s.
const JOIN_PHASE_CAP_MS: u32 = 36_000;
// Then 0.01 % per 24 h day.
const JOIN_DAY_CAP_MS: u32 = 8_700;
/// The regional airtime ledger of one duty-cycle band: the airtime since the
/// current window started (1 hour).
///
/// The window rolls over on the clock.
#[derive(Debug, Clone, Copy)]
struct BandBudget {
    freq_min: u32,
    freq_max: u32,
    /// The maximum average duty cycle of the band.
    dutycycle: BandDuty,
    /// The start of the current window. `None` while no clock has been seen.
    window_start: Option<u64>,
    /// The airtime accrued in the current window.
    toa_ms: u32,
}

impl BandBudget {
    fn new(band: &crate::region::DutyCycleBand, now_ms: Option<u64>) -> Self {
        Self {
            freq_min: band.freq_range.start,
            freq_max: band.freq_range.end,
            dutycycle: band.regulation,
            window_start: now_ms,
            toa_ms: 0,
        }
    }

    /// The airtime allowed per window.
    fn allowed_ms(&self) -> u32 {
        self.dutycycle.allowed_ms()
    }

    /// Roll the window over when the clock shows the hour has passed.
    fn credit(&mut self, now_ms: Option<u64>) {
        if let (Some(start), Some(now)) = (self.window_start, now_ms)
            && now >= start.saturating_add(HOUR_MS)
        {
            self.window_start = Some(now);
            self.toa_ms = 0;
        }
    }

    /// How long to wait (ms) before `toa_ms` more airtime fits the window.
    ///
    /// `None` means it fits now.
    fn wait_ms(&self, toa_ms: u32, now: u64) -> Option<u32> {
        let end = self.window_start?.saturating_add(HOUR_MS);
        if now >= end || self.toa_ms.saturating_add(toa_ms) <= self.allowed_ms() {
            return None;
        }
        // Wait until the window rolls over.
        Some(u32::try_from(end - now).unwrap_or(u32::MAX))
    }
}

/// Join-cycle state (TS001 §7): airtime of the current Table 56 phase and
/// the retransmission interval of a failed attempt.
#[derive(Debug)]
struct JoinBudget {
    /// Timestamp (ms) of the first join attempt.
    t0: Option<u64>,
    /// Current phase: 0 (first hour), 1 (hours 1..11), then one per day.
    phase: u32,
    /// Airtime accrued in the current phase.
    toa_ms: u32,
    /// Start (ms) of the last attempt that got no JoinAccept.
    failed_at: Option<u64>,
    /// Random 5..30 s retransmission interval for that attempt, drawn
    /// once and then stable.
    interval_ms: Option<u32>,
}

impl JoinBudget {
    fn new(t0: Option<u64>) -> Self {
        Self { t0, phase: 0, toa_ms: 0, failed_at: None, interval_ms: None }
    }

    fn clear_retry(&mut self) {
        self.failed_at = None;
        self.interval_ms = None;
    }

    /// Phase cap in ms.
    fn cap_ms(phase: u32) -> u32 {
        match phase {
            0 | 1 => JOIN_PHASE_CAP_MS,
            _ => JOIN_DAY_CAP_MS,
        }
    }

    /// Phase index for an elapsed time since `t0`.
    fn phase_of(elapsed_ms: u64) -> u32 {
        let hours = elapsed_ms / HOUR_MS;
        match hours {
            0 => 0,
            1..11 => 1,
            _ => 2 + ((hours - 11) / 24) as u32,
        }
    }

    /// Absolute end of the given phase.
    fn phase_end(t0: u64, phase: u32) -> u64 {
        match phase {
            0 => t0 + HOUR_MS,
            1 => t0 + 11 * HOUR_MS,
            _ => t0 + (35 + 24 * (phase as u64 - 2)) * HOUR_MS,
        }
    }

    fn credit(&mut self, now_ms: Option<u64>) {
        if let (Some(t0), Some(now)) = (self.t0, now_ms) {
            let phase = Self::phase_of(now.saturating_sub(t0));
            if phase != self.phase {
                self.phase = phase;
                self.toa_ms = 0;
            }
        }
    }
}
impl Scheduler {
    pub fn new() -> Self {
        Self {
            join: None,
            #[cfg(feature = "certification")]
            certification: None,
            #[cfg(feature = "certification")]
            duty_cycle_enforcement: true,
            #[cfg(feature = "multicast")]
            multicast_setup: None,
            bands: [None; MAX_BANDS],
        }
    }
    /// Stage a certification answer, replacing a previously staged one.
    #[cfg(feature = "certification")]
    pub(crate) fn stage_certification(&mut self, answer: heapless::Vec<u8, 256>) {
        self.certification = Some(answer)
    }

    /// Enable or disable regional duty-cycle enforcement.
    #[cfg(feature = "certification")]
    pub(crate) fn set_duty_cycle_enforcement(&mut self, enabled: bool) {
        self.duty_cycle_enforcement = enabled;
    }

    /// Append a multicast setup answer to the staged answers.
    #[cfg(feature = "multicast")]
    pub(crate) fn stage_multicast_setup(&mut self, answer: &heapless::Vec<u8, 256>) {
        match &mut self.multicast_setup {
            Some(staged) => staged.extend_from_slice(answer).unwrap(),
            None => self.multicast_setup = Some(heapless::Vec::from_slice(answer).unwrap()),
        }
    }

    /// Whether a package answer is pending
    pub(crate) fn has_pending_package_answer(&self) -> bool {
        #[cfg(feature = "certification")]
        if self.certification.is_some() {
            return true;
        }
        #[cfg(feature = "multicast")]
        if self.multicast_setup.is_some() {
            return true;
        }
        false
    }

    /// The payload length of the pending package answer, if any.
    pub(crate) fn pending_package_answer_len(&self) -> Option<usize> {
        #[cfg(feature = "certification")]
        if let Some(data) = &self.certification {
            return Some(data.len());
        }
        #[cfg(feature = "multicast")]
        if let Some(data) = &self.multicast_setup {
            return Some(data.len());
        }
        None
    }

    /// Take the staged certification answer, if any.
    #[cfg(feature = "certification")]
    pub(crate) fn take_due_certification(&mut self) -> Option<heapless::Vec<u8, 256>> {
        self.certification.take()
    }

    /// Take the staged multicast setup answers, if any.
    #[cfg(feature = "multicast")]
    pub(crate) fn take_due_multicast_setup(&mut self) -> Option<heapless::Vec<u8, 256>> {
        self.multicast_setup.take()
    }

    /// Drop the pending package answers on a session reset.
    /// Join budget survives, it is device state, not session state.
    #[cfg(any(test, feature = "certification"))]
    pub(crate) fn reset(&mut self) {
        #[cfg(feature = "certification")]
        self.certification.take();
        #[cfg(feature = "multicast")]
        self.multicast_setup.take();
        if let Some(join) = self.join.as_mut() {
            join.clear_retry();
        }
    }

    /// The ledger slot of `band`, creating it on first use.
    fn band_slot(
        &mut self,
        band: &crate::region::DutyCycleBand,
        now_ms: Option<u64>,
    ) -> &mut BandBudget {
        let index = self
            .bands
            .iter()
            .position(|slot| {
                slot.as_ref().is_some_and(|b| {
                    b.freq_min == band.freq_range.start && b.freq_max == band.freq_range.end
                })
            })
            .or_else(|| self.bands.iter().position(|slot| slot.is_none()))
            .expect("a free band slot");
        self.bands[index].get_or_insert_with(|| BandBudget::new(band, now_ms))
    }

    /// Account a transmission's airtime to the regional budget of `band`.
    pub(crate) fn account_band(
        &mut self,
        band: &crate::region::DutyCycleBand,
        toa_ms: u32,
        now_ms: Option<u64>,
    ) {
        #[cfg(feature = "certification")]
        if !self.duty_cycle_enforcement {
            return;
        }
        let slot = self.band_slot(band, now_ms);
        slot.credit(now_ms);
        if slot.window_start.is_none() {
            slot.window_start = now_ms;
        }
        slot.toa_ms = slot.toa_ms.saturating_add(toa_ms);
    }

    /// How long to wait (ms) before `toa_ms` more airtime fits the band
    /// budget.
    ///
    /// `None` means the transmission may start now.
    pub(crate) fn band_wait_ms(
        &self,
        band: &crate::region::DutyCycleBand,
        toa_ms: u32,
        now_ms: Option<u64>,
    ) -> Option<u32> {
        #[cfg(feature = "certification")]
        if !self.duty_cycle_enforcement {
            return None;
        }
        // Without a clock the application handles the duty cycle.
        let now = now_ms?;
        // No ledger yet: the whole window is free.
        self.bands
            .iter()
            .flatten()
            .find(|b| b.freq_min == band.freq_range.start && b.freq_max == band.freq_range.end)?
            .wait_ms(toa_ms, now)
    }

    /// Account the airtime of an attempted Join-Request, creating the ledger on first use.
    pub(crate) fn account_join_budget(&mut self, toa_ms: u32, now_ms: Option<u64>) {
        let join = self.join.get_or_insert_with(|| JoinBudget::new(now_ms));
        if join.t0.is_none() {
            join.t0 = now_ms;
        }
        // Roll over to a new phase if the clock crossed a phase boundary.
        join.credit(now_ms);
        join.toa_ms = join.toa_ms.saturating_add(toa_ms);
    }

    /// Wait time (ms) until `toa_ms` of join airtime fits the Table 56
    /// budget.
    /// `None` means the transmission may start now (or no join airtime has
    /// been accrued yet, or no clock is available).
    pub(crate) fn join_wait_ms(&mut self, toa_ms: u32, now_ms: Option<u64>) -> Option<u32> {
        let join = self.join.as_mut()?;
        // Check whether epoch t0 is defined.
        // Without a clock, the MAC cannot enforce the airtime budget.
        let (Some(t0), Some(now)) = (join.t0, now_ms) else {
            return None;
        };
        // Roll over to a new phase if the clock crossed a phase boundary.
        join.credit(now_ms);
        let phase = JoinBudget::phase_of(now.saturating_sub(t0));
        if join.toa_ms.saturating_add(toa_ms) <= JoinBudget::cap_ms(phase) {
            return None;
        }
        Some((JoinBudget::phase_end(t0, phase) - now) as u32)
    }
    /// Whether `toa_ms` more airtime fits the band budget of `band`.
    pub(crate) fn band_available(
        &self,
        band: &crate::region::DutyCycleBand,
        toa_ms: u32,
        now_ms: Option<u64>,
    ) -> bool {
        self.band_wait_ms(band, toa_ms, now_ms).is_none()
    }

    /// The airtime accrued in the ledger of `band`.
    #[cfg(test)]
    pub(crate) fn band_toa_ms(&self, band: &crate::region::DutyCycleBand) -> Option<u32> {
        self.bands
            .iter()
            .flatten()
            .find(|b| b.freq_min == band.freq_range.start && b.freq_max == band.freq_range.end)
            .map(|b| b.toa_ms)
    }

    /// The number of bands with a ledger slot.
    #[cfg(test)]
    pub(crate) fn band_ledger_count(&self) -> usize {
        self.bands.iter().flatten().count()
    }

    /// Join completed: the join-cycle state is done.
    pub(crate) fn complete_join(&mut self) {
        self.join = None;
    }

    /// Last join attempt got no JoinAccept: this starts the retransmission
    /// interval. Only while a join cycle is running.
    pub(crate) fn record_join_failure(&mut self, now_ms: Option<u64>) {
        if let Some(join) = self.join.as_mut() {
            join.failed_at = now_ms;
            join.interval_ms = None;
        }
    }

    /// A new join cycle starts: the retransmission interval of the failed
    /// attempt no longer applies.
    pub(crate) fn start_join_cycle(&mut self) {
        if let Some(join) = self.join.as_mut() {
            join.clear_retry();
        }
    }

    /// Wait (ms) before a retransmitted Join-Request may go on the air:
    /// the 5..30 s interval from the last failed attempt, drawn once and
    /// then stable.
    pub(crate) fn join_retry_wait_ms<RNG: RngCore>(
        &mut self,
        rng: &mut RNG,
        now_ms: Option<u64>,
    ) -> Option<u32> {
        let join = self.join.as_mut()?;
        let (Some(at), Some(now)) = (join.failed_at, now_ms) else {
            return None;
        };
        if join.interval_ms.is_none() {
            // 5..30 s, the modulo bias is negligible for a duty-cycle interval.
            join.interval_ms = Some(5_000 + rng.next_u32() % 25_000);
        }
        let until = at.saturating_add(join.interval_ms.unwrap() as u64);
        if now >= until {
            join.clear_retry();
            return None;
        }
        Some((until - now) as u32)
    }
}

#[cfg(test)]
mod test {
    use super::Scheduler;
    #[cfg(any(feature = "certification", feature = "multicast"))]
    use heapless::Vec;
    use rand_core::{Error as RandError, RngCore};

    #[cfg(any(feature = "certification", feature = "multicast"))]
    fn answer(bytes: &[u8]) -> Vec<u8, 256> {
        Vec::from_slice(bytes).unwrap()
    }

    #[cfg(feature = "certification")]
    #[test]
    fn certification_answer_is_staged_and_taken_once() {
        let mut scheduler = Scheduler::new();
        assert!(scheduler.take_due_certification().is_none());
        scheduler.stage_certification(answer(&[1, 2, 3]));
        assert_eq!(scheduler.take_due_certification(), Some(answer(&[1, 2, 3])));
        assert!(scheduler.take_due_certification().is_none());
    }

    #[cfg(feature = "certification")]
    #[test]
    fn certification_answer_replaces_the_previously_staged_one() {
        let mut scheduler = Scheduler::new();
        scheduler.stage_certification(answer(&[1]));
        scheduler.stage_certification(answer(&[2, 3]));
        assert_eq!(scheduler.take_due_certification(), Some(answer(&[2, 3])));
    }

    #[cfg(feature = "multicast")]
    #[test]
    fn multicast_setup_answers_accumulate() {
        let mut scheduler = Scheduler::new();
        scheduler.stage_multicast_setup(&answer(&[1]));
        scheduler.stage_multicast_setup(&answer(&[2, 3]));
        assert_eq!(scheduler.take_due_multicast_setup(), Some(answer(&[1, 2, 3])));
        assert!(scheduler.take_due_multicast_setup().is_none());
    }

    #[cfg(feature = "certification")]
    #[test]
    fn reset_drops_the_pending_answers() {
        let mut scheduler = Scheduler::new();
        #[cfg(feature = "certification")]
        scheduler.stage_certification(answer(&[1]));
        #[cfg(feature = "multicast")]
        scheduler.stage_multicast_setup(&answer(&[2]));
        scheduler.reset();
        #[cfg(feature = "certification")]
        assert!(scheduler.take_due_certification().is_none());
        #[cfg(feature = "multicast")]
        assert!(scheduler.take_due_multicast_setup().is_none());
    }

    #[cfg(feature = "certification")]
    #[test]
    fn band_airtime_does_not_accrue_while_deactivated() {
        let mut scheduler = Scheduler::new();
        let band = band(868_100_000, BandDuty::OnePercent);
        scheduler.set_duty_cycle_enforcement(false);
        scheduler.account_band(&band, 36_000, Some(0));
        assert!(
            scheduler.band_toa_ms(&band).is_none(),
            "airtime must not accrue while enforcement is off"
        );
        scheduler.set_duty_cycle_enforcement(true);
        scheduler.account_band(&band, 1_000, Some(0));
        assert_eq!(scheduler.band_toa_ms(&band), Some(1_000));
    }

    use crate::region::{BandDuty, DutyCycleBand};

    fn band(freq: u32, regulation: BandDuty) -> DutyCycleBand {
        DutyCycleBand { freq_range: freq..freq + 1, regulation }
    }

    const HOUR: u64 = 3_600_000;

    #[test]
    fn phase1_extends_to_hour11() {
        let mut scheduler = Scheduler::new();
        scheduler.account_join_budget(1_000, Some(0)); // t0 = 0
        // Hour 10 is still phase 1: the 36 s cap applies, not the 8.7 s day cap.
        assert_eq!(scheduler.join_wait_ms(30_000, Some(10 * HOUR)), None);
    }

    #[test]
    fn band_budget_allows_airtime_within_the_window() {
        let mut scheduler = Scheduler::new();
        let b = band(1, BandDuty::OnePercent); // 1 %: 36_000 ms per hour
        scheduler.account_band(&b, 1_000, Some(0));
        assert_eq!(scheduler.band_wait_ms(&b, 1_000, Some(0)), None);
        assert_eq!(scheduler.band_wait_ms(&b, 35_000, Some(0)), None);
        assert!(scheduler.band_wait_ms(&b, 36_001, Some(0)).is_some());
    }

    #[test]
    fn the_airtime_is_zero_again_an_hour_after_the_window_started() {
        let mut scheduler = Scheduler::new();
        let b = band(1, BandDuty::ZeroOnePercent); // 0.1 %: 3_600 ms per hour
        scheduler.account_band(&b, 3_000, Some(1_000));
        assert_eq!(scheduler.band_toa_ms(&b), Some(3_000));
        assert_eq!(scheduler.band_wait_ms(&b, 3_000, Some(1_000)), Some(3_600_000));
        // An hour later the window rolls over and the airtime starts from 0.
        assert_eq!(scheduler.band_wait_ms(&b, 3_000, Some(1_000 + HOUR)), None);
        scheduler.account_band(&b, 3_000, Some(1_000 + HOUR));
        assert_eq!(scheduler.band_toa_ms(&b), Some(3_000));
    }

    #[test]
    fn band_budget_is_not_enforced_without_a_clock() {
        let mut scheduler = Scheduler::new();
        let b = band(1, BandDuty::ZeroOnePercent); // 0.1 %: 3_600 ms per hour
        scheduler.account_band(&b, 3_000, None);
        // Nothing is refused without a clock, not even an oversized uplink.
        assert_eq!(scheduler.band_wait_ms(&b, 1_000, None), None);
        assert_eq!(scheduler.band_wait_ms(&b, 10_000, None), None);
        assert_eq!(scheduler.band_toa_ms(&b), Some(3_000));
    }

    #[test]
    fn an_exhausted_band_remains_available_without_a_clock() {
        let mut scheduler = Scheduler::new();
        let b = band(1, BandDuty::ZeroOnePercent); // 0.1 %: 3_600 ms per hour
        scheduler.account_band(&b, 3_600, Some(0));
        // With a clock the exhausted band is unavailable.
        assert!(!scheduler.band_available(&b, 1, Some(0)));
        // Without a clock the application handles the duty cycle.
        assert!(scheduler.band_available(&b, 1, None));
    }

    #[test]
    fn band_budgets_are_kept_separate_per_band() {
        let mut scheduler = Scheduler::new();
        let b1 = band(1, BandDuty::ZeroOnePercent);
        let b2 = band(100, BandDuty::ZeroOnePercent);
        scheduler.account_band(&b1, 3_000, Some(0));
        assert_eq!(scheduler.band_wait_ms(&b2, 3_000, Some(0)), None);
        assert!(scheduler.band_wait_ms(&b1, 1_000, Some(0)).is_some());
    }

    #[test]
    fn join_budget_follows_the_table56_phases() {
        let mut scheduler = Scheduler::new();
        // Phase 0 (first hour): 36 s cap.
        scheduler.account_join_budget(30_000, Some(0));
        assert_eq!(scheduler.join_wait_ms(5_000, Some(0)), None);
        assert_eq!(scheduler.join_wait_ms(7_000, Some(0)), Some(HOUR as u32));
        // Phase 1 (hours 1..11): a fresh 36 s cap.
        assert_eq!(scheduler.join_wait_ms(30_000, Some(HOUR)), None);
        // Day phases (from hour 11): 8.7 s per 24 h.
        scheduler.account_join_budget(8_000, Some(11 * HOUR));
        assert_eq!(scheduler.join_wait_ms(1_000, Some(11 * HOUR)), Some(24 * HOUR as u32));
        // Still the same day phase an hour later.
        assert!(scheduler.join_wait_ms(8_000, Some(12 * HOUR)).is_some());
        // A new day phase starts at hour 35.
        scheduler.account_join_budget(1_000, Some(35 * HOUR));
        assert_eq!(scheduler.join_wait_ms(7_000, Some(35 * HOUR)), None);
    }

    // A deterministic LCG with the PCG constants.
    // https://en.wikipedia.org/wiki/Permuted_congruential_generator
    struct SeqRng(u64);
    impl RngCore for SeqRng {
        fn next_u32(&mut self) -> u32 {
            self.next_u64() as u32
        }
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0
        }
        fn fill_bytes(&mut self, _bytes: &mut [u8]) {}
        fn try_fill_bytes(&mut self, bytes: &mut [u8]) -> core::result::Result<(), RandError> {
            self.fill_bytes(bytes);
            Ok(())
        }
    }

    #[test]
    fn the_join_retransmission_interval_is_5_to_30_s_and_stable() {
        let mut scheduler = Scheduler::new();
        scheduler.account_join_budget(100, Some(0)); // a join cycle is running
        scheduler.record_join_failure(Some(1_000));
        let mut rng = SeqRng(42);
        let wait = scheduler.join_retry_wait_ms(&mut rng, Some(1_000));
        assert!(wait.is_some_and(|w| (5_000..30_000).contains(&w)));
        // Stable: the same interval, one ms later.
        let wait2 = scheduler.join_retry_wait_ms(&mut rng, Some(1_001));
        assert_eq!(wait2, wait.map(|w| w - 1));
        // It elapses.
        let elapsed = scheduler.join_retry_wait_ms(&mut rng, Some(31_000));
        assert_eq!(elapsed, None);
        // No more interval after it has elapsed.
        assert_eq!(scheduler.join_retry_wait_ms(&mut rng, Some(40_000)), None);
    }

    #[test]
    fn a_successful_join_starts_a_fresh_join_budget() {
        let mut scheduler = Scheduler::new();
        scheduler.account_join_budget(36_000, Some(0));
        assert!(scheduler.join_wait_ms(1_000, Some(0)).is_some());
        scheduler.complete_join();
        assert_eq!(scheduler.join_wait_ms(30_000, Some(0)), None);
    }

    #[test]
    fn the_duty_cycle_ledgers_survive_a_session_reset() {
        let mut scheduler = Scheduler::new();
        let b = band(1, BandDuty::ZeroOnePercent);
        scheduler.account_band(&b, 3_500, Some(0));
        scheduler.account_join_budget(35_000, Some(0));
        scheduler.reset();
        assert!(scheduler.band_wait_ms(&b, 200, Some(0)).is_some());
        assert!(scheduler.join_wait_ms(2_000, Some(0)).is_some());
    }

    #[test]
    fn the_join_budget_is_not_enforced_without_a_clock() {
        let mut scheduler = Scheduler::new();
        // No clock: the airtime budget is not enforced in MAC.
        for _ in 0..10 {
            assert_eq!(scheduler.join_wait_ms(1_500, None), None);
            scheduler.account_join_budget(1_500, None);
        }
    }
}
