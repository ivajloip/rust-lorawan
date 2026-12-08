//! LoRaWAN device region definitions (eg: EU868, US915, etc).
use crate::radio::ModulationSupport;
use lora_modulation::{
    Bandwidth, BaseBandModulationParams, CodingRate, LrFhssCodingRate, Modulation, SpreadingFactor,
};
use lorawan::{
    parser::CfList,
    types::{ChannelMask, DataRateRange},
};
use rand_core::RngCore;

use crate::mac::{Frame, Window};
pub(crate) mod constants;
pub(crate) use crate::radio::*;
use constants::*;
// For backward compatibility
pub use lorawan::types::DR;

/// Pseudo-random channel selection that covers every eligible channel once
/// before reusing one.
#[derive(Clone, Default)]
pub(crate) struct ChannelSelector {
    used: u128,
}

impl ChannelSelector {
    /// Select a channel from `eligible`. The cycle restarts only after every
    /// channel in the current eligible set has been used.
    // TODO: Duty-cycle restrictions
    pub(crate) fn select<RNG: RngCore>(&mut self, rng: &mut RNG, eligible: u128) -> Option<usize> {
        if eligible == 0 {
            return None;
        }

        let mut available = eligible & !self.used;
        if available == 0 {
            self.used &= !eligible;
            available = eligible;
        }

        let mut pick = (rng.next_u32() as usize) % available.count_ones() as usize;
        let mut remaining = available;
        while pick > 0 {
            remaining &= remaining - 1;
            pick -= 1;
        }
        let index = remaining.trailing_zeros() as usize;
        self.used |= 1u128 << index;
        Some(index)
    }
}

#[cfg(not(any(
    feature = "region-as923-1",
    feature = "region-as923-2",
    feature = "region-as923-3",
    feature = "region-as923-4",
    feature = "region-eu433",
    feature = "region-eu868",
    feature = "region-in865",
    feature = "region-ru864",
    feature = "region-au915",
    feature = "region-us915"
)))]
compile_error!("You must enable at least one region! eg: `region-eu868`, `region-us915`...");

#[cfg(any(
    feature = "region-as923-1",
    feature = "region-as923-2",
    feature = "region-as923-3",
    feature = "region-as923-4",
    feature = "region-eu433",
    feature = "region-eu868",
    feature = "region-in865",
    feature = "region-ru864"
))]
mod dynamic_channel_plans;
#[cfg(feature = "region-as923-1")]
pub(crate) use dynamic_channel_plans::AS923_1;
#[cfg(feature = "region-as923-2")]
pub(crate) use dynamic_channel_plans::AS923_2;
#[cfg(feature = "region-as923-3")]
pub(crate) use dynamic_channel_plans::AS923_3;
#[cfg(feature = "region-as923-4")]
pub(crate) use dynamic_channel_plans::AS923_4;
#[cfg(feature = "region-eu433")]
pub(crate) use dynamic_channel_plans::EU433;
#[cfg(feature = "region-eu868")]
pub(crate) use dynamic_channel_plans::EU868;
#[cfg(feature = "region-in865")]
pub(crate) use dynamic_channel_plans::IN865;
#[cfg(feature = "region-ru864")]
pub(crate) use dynamic_channel_plans::RU864;

#[cfg(any(feature = "region-us915", feature = "region-au915"))]
mod fixed_channel_plans;
#[cfg(feature = "region-au915")]
pub use fixed_channel_plans::AU915;
#[cfg(any(feature = "region-us915", feature = "region-au915"))]
pub use fixed_channel_plans::Subband;
#[cfg(feature = "region-us915")]
pub use fixed_channel_plans::US915;

pub(crate) trait ChannelRegion {
    const MAX_RX1_DR_OFFSET: u8;
    const DEFAULT_RX2_FREQ: u32;

    fn datarates() -> &'static [Option<Datarate>; NUM_DATARATES as usize];

    /// The sets of datarates an end-device may implement, with minimum
    /// certification set first. Bit *n* of a set is DR*n*.
    fn supported_sets() -> &'static [u16];

    /// Bit *n* is DR*n*: the datarates the region defines and whose
    /// modulation the given support covers (`rx` for receive).
    fn effective_datarates(support: ModulationSupport, rx: bool) -> u16 {
        Self::datarates()
            .iter()
            .enumerate()
            .filter_map(|(i, dr)| {
                dr.as_ref()
                    .filter(|dr| {
                        if rx {
                            support.supports_rx(dr.modulation)
                        } else {
                            support.supports(dr.modulation)
                        }
                    })
                    .map(|_| 1u16 << i)
            })
            .sum()
    }

    /// Which of the region's supported sets the given radio support
    /// satisfies. Returns a mask: bit *i* is set when every DR of set
    /// *i* is defined in the region table and its modulation is in the
    /// support set.
    fn satisfied_sets(support: ModulationSupport) -> u8 {
        let effective = Self::effective_datarates(support, false);
        let mut out: u8 = 0;
        for (i, set) in Self::supported_sets().iter().enumerate() {
            if set & !effective == 0 {
                out |= 1 << i;
            }
        }
        out
    }

    /// The datarates the device is certified for with the given radio
    /// support: bit *n* is DR*n*. A datarate the radio can do but that
    /// lies above the highest satisfied set is not usable.
    ///
    /// With `rx` the receive capability is used: LR-FHSS is uplink-only,
    /// so it is never receivable.
    fn certified_datarates(support: ModulationSupport, rx: bool) -> u16 {
        let effective = Self::effective_datarates(support, rx);
        // The sets are nested, so the union of the satisfied sets is the
        // highest one: the device's certified datarate set.
        let mut out: u16 = 0;
        for set in Self::supported_sets() {
            if set & !effective == 0 {
                out |= set;
            }
        }
        out
    }

    fn duty_cycle_bands() -> &'static [DutyCycleBand] {
        &[]
    }

    fn get_max_payload_length(datarate: DR, repeater_compatible: bool, dwell_time: bool) -> u8 {
        let Some(Some(dr)) = Self::datarates().get(datarate as usize) else {
            return 0;
        };
        let max_size = if dwell_time {
            dr.max_mac_payload_size_with_dwell_time
        } else {
            dr.max_mac_payload_size
        };
        if repeater_compatible && max_size > 230 {
            230
        } else {
            max_size
        }
    }

    fn tx_power_adjust(pw: u8) -> Option<u8>;
}

#[derive(Clone)]
/// Contains LoRaWAN region-specific configuration; is required for creating a LoRaWAN Device.
///
/// Generally constructed using the [`Region`] enum, unless You need to do region-specific
/// fine-tuning, like for example [`US915`] or [`AU915`].
pub struct Configuration {
    state: State,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
/// Regions supported by this crate: AS923_1, AS923_2, AS923_3, AS923_4, AU915, EU868, EU433, IN865, RU864, US915.
///
/// Each region is individually feature-gated (eg: `region-eu868`), however, by default, all regions are enabled.
///
pub enum Region {
    #[cfg(feature = "region-as923-1")]
    AS923_1,
    #[cfg(feature = "region-as923-2")]
    AS923_2,
    #[cfg(feature = "region-as923-3")]
    AS923_3,
    #[cfg(feature = "region-as923-4")]
    AS923_4,
    #[cfg(feature = "region-au915")]
    AU915,
    #[cfg(feature = "region-eu868")]
    EU868,
    #[cfg(feature = "region-eu433")]
    EU433,
    #[cfg(feature = "region-in865")]
    IN865,
    #[cfg(feature = "region-ru864")]
    RU864,
    #[cfg(feature = "region-us915")]
    US915,
}

#[derive(Clone)]
enum State {
    #[cfg(feature = "region-as923-1")]
    AS923_1(AS923_1),
    #[cfg(feature = "region-as923-2")]
    AS923_2(AS923_2),
    #[cfg(feature = "region-as923-3")]
    AS923_3(AS923_3),
    #[cfg(feature = "region-as923-4")]
    AS923_4(AS923_4),
    #[cfg(feature = "region-au915")]
    AU915(AU915),
    #[cfg(feature = "region-eu868")]
    EU868(EU868),
    #[cfg(feature = "region-eu433")]
    EU433(EU433),
    #[cfg(feature = "region-in865")]
    IN865(IN865),
    #[cfg(feature = "region-ru864")]
    RU864(RU864),
    #[cfg(feature = "region-us915")]
    US915(US915),
}

impl State {
    pub fn new(region: Region) -> State {
        match region {
            #[cfg(feature = "region-as923-1")]
            Region::AS923_1 => State::AS923_1(AS923_1::new_as924()),
            #[cfg(feature = "region-as923-2")]
            Region::AS923_2 => State::AS923_2(AS923_2::new_as924()),
            #[cfg(feature = "region-as923-3")]
            Region::AS923_3 => State::AS923_3(AS923_3::new_as924()),
            #[cfg(feature = "region-as923-4")]
            Region::AS923_4 => State::AS923_4(AS923_4::new_as924_4()),
            #[cfg(feature = "region-au915")]
            Region::AU915 => State::AU915(AU915::default()),
            #[cfg(feature = "region-eu868")]
            Region::EU868 => State::EU868(EU868::new_eu868()),
            #[cfg(feature = "region-eu433")]
            Region::EU433 => State::EU433(EU433::new_eu433()),
            #[cfg(feature = "region-in865")]
            Region::IN865 => State::IN865(IN865::new_in865()),
            #[cfg(feature = "region-ru864")]
            Region::RU864 => State::RU864(RU864::new_ru864()),
            #[cfg(feature = "region-us915")]
            Region::US915 => State::US915(US915::default()),
        }
    }

    #[allow(dead_code)]
    pub fn region(&self) -> Region {
        match self {
            #[cfg(feature = "region-as923-1")]
            Self::AS923_1(_) => Region::AS923_1,
            #[cfg(feature = "region-as923-2")]
            Self::AS923_2(_) => Region::AS923_2,
            #[cfg(feature = "region-as923-3")]
            Self::AS923_3(_) => Region::AS923_3,
            #[cfg(feature = "region-as923-4")]
            Self::AS923_4(_) => Region::AS923_4,
            #[cfg(feature = "region-au915")]
            Self::AU915(_) => Region::AU915,
            #[cfg(feature = "region-eu433")]
            Self::EU433(_) => Region::EU433,
            #[cfg(feature = "region-eu868")]
            Self::EU868(_) => Region::EU868,
            #[cfg(feature = "region-in865")]
            Self::IN865(_) => Region::IN865,
            #[cfg(feature = "region-ru864")]
            Self::RU864(_) => Region::RU864,
            #[cfg(feature = "region-us915")]
            Self::US915(_) => Region::US915,
        }
    }
}

/// A duty-cycled sub-band of the region (ETSI or other regulatory limits).
/// A frequency is governed by the first band it falls into (first match
/// wins).
/// Uncovered frequencies are unrestricted.
///
/// The span is half-open, `[freq_min, freq_max)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DutyCycleBand {
    pub(crate) freq_min: u32,
    pub(crate) freq_max: u32,
    /// The maximum average transmit duty cycle of the band.
    pub(crate) regulation: BandDuty,
}

/// The maximum average transmit duty cycle, as set by a regulation.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BandDuty {
    /// 0.1 %
    ZeroOnePercent,
    /// 1 %
    OnePercent,
    /// 10 %
    TenPercent,
}

impl BandDuty {
    /// The airtime the duty cycle allows per hour, in ms.
    pub(crate) fn allowed_ms(self) -> u32 {
        match self {
            BandDuty::ZeroOnePercent => 3_600,
            BandDuty::OnePercent => 36_000,
            BandDuty::TenPercent => 360_000,
        }
    }
}

/// This datarate type is used internally for defining the modulation and payload limits per
/// region.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Datarate {
    pub(crate) modulation: Modulation,
    pub(crate) max_mac_payload_size: u8,
    max_mac_payload_size_with_dwell_time: u8,
}

impl Datarate {
    /// LoRa datarate. All LoRaWAN LoRa datarates use 4/5 coding rate.
    pub(crate) const fn lora(
        sf: SpreadingFactor,
        bw: Bandwidth,
        max_mac_payload_size: u8,
        max_mac_payload_size_with_dwell_time: u8,
    ) -> Self {
        Self {
            modulation: Modulation::LoRa(BaseBandModulationParams::new(sf, bw, CodingRate::_4_5)),
            max_mac_payload_size,
            max_mac_payload_size_with_dwell_time,
        }
    }

    /// FSK datarate. LoRaWAN uses single fixed FSK profile.
    pub(crate) const fn fsk(max_mac_payload_size: u8) -> Self {
        Self {
            modulation: Modulation::Fsk,
            max_mac_payload_size,
            max_mac_payload_size_with_dwell_time: max_mac_payload_size,
        }
    }

    /// LR-FHSS datarate
    pub(crate) const fn lr_fhss(coding_rate: LrFhssCodingRate, max_mac_payload_size: u8) -> Self {
        Self {
            modulation: Modulation::LrFhss(coding_rate),
            max_mac_payload_size,
            max_mac_payload_size_with_dwell_time: max_mac_payload_size,
        }
    }
}

/// The result of TX channel selection. Carries the DR actually used for the uplink (which may
/// differ from the requested DR, eg: fixed-plan join frames force DR0/DR4 by channel) and the
/// RX1 frequency paired with the selected channel, so RX windows can be derived from the
/// transmission itself rather than recalled from region state at RX time.
pub(crate) struct TxChannel {
    pub(crate) datarate: Datarate,
    pub(crate) dr: DR,
    pub(crate) frequency: u32,
    pub(crate) rx1_frequency: u32,
}
macro_rules! mut_region_dispatch {
  ($s:expr, $t:tt) => {
      match &mut $s.state {
        #[cfg(feature = "region-as923-1")]
        State::AS923_1(state) => state.$t(),
        #[cfg(feature = "region-as923-2")]
        State::AS923_2(state) => state.$t(),
        #[cfg(feature = "region-as923-3")]
        State::AS923_3(state) => state.$t(),
        #[cfg(feature = "region-as923-4")]
        State::AS923_4(state) => state.$t(),
        #[cfg(feature = "region-au915")]
        State::AU915(state) => state.0.$t(),
        #[cfg(feature = "region-eu868")]
        State::EU868(state) => state.$t(),
        #[cfg(feature = "region-eu433")]
        State::EU433(state) => state.$t(),
        #[cfg(feature = "region-in865")]
        State::IN865(state) => state.$t(),
        #[cfg(feature = "region-ru864")]
        State::RU864(state) => state.$t(),
        #[cfg(feature = "region-us915")]
        State::US915(state) => state.0.$t(),
    }
  };
  ($s:expr, $t:tt, $($arg:tt)*) => {
      match &mut $s.state {
        #[cfg(feature = "region-as923-1")]
        State::AS923_1(state) => state.$t($($arg)*),
        #[cfg(feature = "region-as923-2")]
        State::AS923_2(state) => state.$t($($arg)*),
        #[cfg(feature = "region-as923-3")]
        State::AS923_3(state) => state.$t($($arg)*),
        #[cfg(feature = "region-as923-4")]
        State::AS923_4(state) => state.$t($($arg)*),
        #[cfg(feature = "region-au915")]
        State::AU915(state) => state.0.$t($($arg)*),
        #[cfg(feature = "region-eu868")]
        State::EU868(state) => state.$t($($arg)*),
        #[cfg(feature = "region-eu433")]
        State::EU433(state) => state.$t($($arg)*),
        #[cfg(feature = "region-in865")]
        State::IN865(state) => state.$t($($arg)*),
        #[cfg(feature = "region-ru864")]
        State::RU864(state) => state.$t($($arg)*),
        #[cfg(feature = "region-us915")]
        State::US915(state) => state.0.$t($($arg)*),
    }
  };
}

macro_rules! region_dispatch {
  ($s:expr, $t:tt) => {
      match &$s.state {
        #[cfg(feature = "region-as923-1")]
        State::AS923_1(state) => state.$t(),
        #[cfg(feature = "region-as923-2")]
        State::AS923_2(state) => state.$t(),
        #[cfg(feature = "region-as923-3")]
        State::AS923_3(state) => state.$t(),
        #[cfg(feature = "region-as923-4")]
        State::AS923_4(state) => state.$t(),
        #[cfg(feature = "region-au915")]
        State::AU915(state) => state.0.$t(),
        #[cfg(feature = "region-eu868")]
        State::EU868(state) => state.$t(),
        #[cfg(feature = "region-eu433")]
        State::EU433(state) => state.$t(),
        #[cfg(feature = "region-in865")]
        State::IN865(state) => state.$t(),
        #[cfg(feature = "region-ru864")]
        State::RU864(state) => state.$t(),
        #[cfg(feature = "region-us915")]
        State::US915(state) => state.0.$t(),
    }
  };
  ($s:expr, $t:tt, $($arg:tt)*) => {
      match &$s.state {
        #[cfg(feature = "region-as923-1")]
        State::AS923_1(state) => state.$t($($arg)*),
        #[cfg(feature = "region-as923-2")]
        State::AS923_2(state) => state.$t($($arg)*),
        #[cfg(feature = "region-as923-3")]
        State::AS923_3(state) => state.$t($($arg)*),
        #[cfg(feature = "region-as923-4")]
        State::AS923_4(state) => state.$t($($arg)*),
        #[cfg(feature = "region-au915")]
        State::AU915(state) => state.0.$t($($arg)*),
        #[cfg(feature = "region-eu868")]
        State::EU868(state) => state.$t($($arg)*),
        #[cfg(feature = "region-eu433")]
        State::EU433(state) => state.$t($($arg)*),
        #[cfg(feature = "region-in865")]
        State::IN865(state) => state.$t($($arg)*),
        #[cfg(feature = "region-ru864")]
        State::RU864(state) => state.$t($($arg)*),
        #[cfg(feature = "region-us915")]
        State::US915(state) => state.0.$t($($arg)*),
    }
  };
}

macro_rules! region_static_dispatch {
  ($s:expr, $t:tt) => {
      match &$s.state {
        #[cfg(feature = "region-as923-1")]
        State::AS923_1(_) => dynamic_channel_plans::AS923_1::$t(),
        #[cfg(feature = "region-as923-2")]
        State::AS923_2(_) => dynamic_channel_plans::AS923_2::$t(),
        #[cfg(feature = "region-as923-3")]
        State::AS923_3(_) => dynamic_channel_plans::AS923_3::$t(),
        #[cfg(feature = "region-as923-4")]
        State::AS923_4(_) => dynamic_channel_plans::AS923_4::$t(),
        #[cfg(feature = "region-au915")]
        State::AU915(_) => fixed_channel_plans::AU915::$t(),
        #[cfg(feature = "region-eu868")]
        State::EU868(_) => dynamic_channel_plans::EU868::$t(),
        #[cfg(feature = "region-eu433")]
        State::EU433(_) => dynamic_channel_plans::EU433::$t(),
        #[cfg(feature = "region-in865")]
        State::IN865(_) => dynamic_channel_plans::IN865::$t(),
        #[cfg(feature = "region-ru864")]
        State::RU864(_) => dynamic_channel_plans::RU864::$t(),
        #[cfg(feature = "region-us915")]
        State::US915(_) => fixed_channel_plans::US915::$t(),
    }
  };
  ($s:expr, $t:tt, $($arg:tt)*) => {
      match &$s.state {
        #[cfg(feature = "region-as923-1")]
        State::AS923_1(_) => dynamic_channel_plans::AS923_1::$t($($arg)*),
        #[cfg(feature = "region-as923-2")]
        State::AS923_2(_) => dynamic_channel_plans::AS923_2::$t($($arg)*),
        #[cfg(feature = "region-as923-3")]
        State::AS923_3(_) => dynamic_channel_plans::AS923_3::$t($($arg)*),
        #[cfg(feature = "region-as923-4")]
        State::AS923_4(_) => dynamic_channel_plans::AS923_4::$t($($arg)*),
        #[cfg(feature = "region-au915")]
        State::AU915(_) => fixed_channel_plans::AU915::$t($($arg)*),
        #[cfg(feature = "region-eu868")]
        State::EU868(_) => dynamic_channel_plans::EU868::$t($($arg)*),
        #[cfg(feature = "region-eu433")]
        State::EU433(_) => dynamic_channel_plans::EU433::$t($($arg)*),
        #[cfg(feature = "region-in865")]
        State::IN865(_) => dynamic_channel_plans::IN865::$t($($arg)*),
        #[cfg(feature = "region-ru864")]
        State::RU864(_) => dynamic_channel_plans::RU864::$t($($arg)*),
        #[cfg(feature = "region-us915")]
        State::US915(_) => fixed_channel_plans::US915::$t($($arg)*),
    }
  };
}

impl Configuration {
    pub fn new(region: Region) -> Configuration {
        Configuration::with_state(State::new(region))
    }

    fn with_state(state: State) -> Configuration {
        Configuration { state }
    }

    pub fn get_max_payload_length(
        &self,
        datarate: DR,
        repeater_compatible: bool,
        dwell_time: bool,
    ) -> u8 {
        region_static_dispatch!(
            self,
            get_max_payload_length,
            datarate,
            repeater_compatible,
            dwell_time
        )
    }

    pub(crate) fn create_tx_config<RNG: RngCore>(
        &mut self,
        rng: &mut RNG,
        datarate: DR,
        frame: &Frame,
        band_free: Option<&dyn Fn(&DutyCycleBand) -> bool>,
    ) -> (TxConfig, TxChannel) {
        let tx_channel = self.select_tx_channel(rng, datarate, frame, band_free);
        let tx_config = TxConfig {
            // We can do this safely, as default output power will be positive
            pw: self.check_tx_power(0).unwrap().unwrap() as i8,
            rf: RfConfig {
                frequency: tx_channel.frequency,
                modulation: tx_channel.datarate.modulation,
                max_payload_len: tx_channel.datarate.max_mac_payload_size,
            },
        };
        (tx_config, tx_channel)
    }

    pub(crate) fn get_datarate(&self, dr: u8) -> Option<&Datarate> {
        region_dispatch!(self, get_datarate, dr)
    }

    /// The datarates the device is certified for with the given radio
    /// support: bit *n* of the result is DR*n* (`rx` for receive). A
    /// datarate the radio can do but that lies above the highest satisfied
    /// set is not usable, so this is the set the application may actually
    /// use.
    pub fn certified_datarates(&self, support: ModulationSupport, rx: bool) -> u16 {
        region_static_dispatch!(self, certified_datarates, support, rx)
    }

    /// The sets of datarates an end-device in this region may implement,
    /// minimum certification set first. Bit *n* of a set is DR*n*
    pub fn supported_sets(&self) -> &'static [u16] {
        region_static_dispatch!(self, supported_sets)
    }

    /// Which of the region's supported sets the given radio support
    /// satisfies: bit *i* is set when every DR of set *i* is defined in
    /// the region table and its modulation is in the support set.
    pub fn satisfied_sets(&self, support: ModulationSupport) -> u8 {
        region_static_dispatch!(self, satisfied_sets, support)
    }

    pub(crate) fn check_tx_power(&self, tx_power: u8) -> Option<Option<u8>> {
        region_dispatch!(self, check_tx_power, tx_power).map(Some)
    }

    fn select_tx_channel<RNG: RngCore>(
        &mut self,
        rng: &mut RNG,
        datarate: DR,
        frame: &Frame,
        band_free: Option<&dyn Fn(&DutyCycleBand) -> bool>,
    ) -> TxChannel {
        mut_region_dispatch!(self, select_tx_channel, rng, datarate, frame, band_free)
    }

    pub(crate) fn snapshot_selection(&mut self) {
        mut_region_dispatch!(self, snapshot_selection)
    }

    pub(crate) fn restore_selection(&mut self) {
        mut_region_dispatch!(self, restore_selection)
    }

    pub(crate) fn duty_cycle_band(&self, freq_hz: u32) -> Option<&DutyCycleBand> {
        region_dispatch!(self, duty_cycle_band, freq_hz)
    }

    /// The shortest wait `wait` reports among the duty-cycle bands of the
    /// channels usable at `datarate`.
    pub(crate) fn shortest_band_wait(
        &self,
        datarate: DR,
        wait: &dyn Fn(&DutyCycleBand) -> Option<u32>,
    ) -> Option<u32> {
        region_dispatch!(self, shortest_band_wait, datarate, wait)
    }

    pub(crate) fn reset(&mut self) {
        mut_region_dispatch!(self, reset)
    }

    /// To be called before the first Join-Request of a join cycle.
    pub(crate) fn start_join_cycle(&mut self) {
        mut_region_dispatch!(self, start_join_cycle)
    }

    pub(crate) fn process_join_accept(&mut self, c_f_list: Option<&CfList>) {
        mut_region_dispatch!(self, process_join_accept, c_f_list)
    }

    pub(crate) fn channel_mask_get(&self) -> ChannelMask<9> {
        region_dispatch!(self, channel_mask_get)
    }

    pub(crate) fn channel_mask_set(&mut self, channel_mask: ChannelMask<9>) {
        mut_region_dispatch!(self, channel_mask_set, channel_mask)
    }

    pub(crate) fn channel_mask_update(
        &self,
        channel_mask: &mut ChannelMask<9>,
        ch_mask_ctl: u8,
        ch_mask: ChannelMask<2>,
    ) -> Option<()> {
        region_dispatch!(self, channel_mask_update, channel_mask, ch_mask_ctl, ch_mask)
    }

    pub(crate) fn channel_mask_validate(
        &self,
        channel_mask: &ChannelMask<9>,
        dr: Option<DR>,
    ) -> bool {
        region_dispatch!(self, channel_mask_validate, channel_mask, dr)
    }

    /// Validate a `LinkADRReq` channel mask.
    ///
    /// ChannelMaskACK is data-rate dependent for fixed channel plans, where
    /// the mask selects the 125/500 kHz channel set, but independent for
    /// dynamic plans.
    pub(crate) fn channel_mask_validate_for_link_adr(
        &self,
        channel_mask: &ChannelMask<9>,
        dr: Option<DR>,
    ) -> bool {
        if self.has_fixed_channel_plan() {
            self.channel_mask_validate(channel_mask, dr)
        } else {
            self.channel_mask_validate(channel_mask, None)
        }
    }

    /// Return the highest data rate at or below `max` that is supported by
    /// at least one channel enabled in `channel_mask`.
    pub(crate) fn highest_supported_datarate(
        &self,
        channel_mask: &ChannelMask<9>,
        max: DR,
    ) -> Option<DR> {
        (0..=max as u8)
            .rev()
            .map(DR::from)
            .find(|dr| self.channel_mask_validate(channel_mask, Some(*dr)))
    }

    pub(crate) fn enable_default_channels(&mut self) {
        mut_region_dispatch!(self, enable_default_channels)
    }

    pub(crate) fn get_rx_datarate(&self, tx_dr: DR, rx1_dr_offset: u8, window: &Window) -> DR {
        region_dispatch!(self, get_rx_datarate, tx_dr, rx1_dr_offset, window)
    }

    pub(crate) fn get_rx2_frequency(&self) -> u32 {
        region_dispatch!(self, get_rx2_frequency)
    }

    pub(crate) fn get_default_datarate(&self) -> DR {
        region_dispatch!(self, get_default_datarate)
    }

    pub(crate) fn get_join_datarate(&self) -> DR {
        region_dispatch!(self, get_join_datarate)
    }

    pub(crate) fn frequency_valid(&self, f: u32) -> bool {
        region_dispatch!(self, frequency_valid, f)
    }

    #[allow(dead_code)]
    pub(crate) fn get_current_region(&self) -> super::region::Region {
        self.state.region()
    }

    pub(crate) fn has_fixed_channel_plan(&self) -> bool {
        region_dispatch!(self, has_fixed_channel_plan)
    }

    pub(crate) fn channel_dl_update(&mut self, index: u8, freq: u32) -> (bool, bool) {
        mut_region_dispatch!(self, channel_dl_update, index, freq)
    }

    pub(crate) fn handle_new_channel(
        &mut self,
        index: u8,
        freq: u32,
        data_rates: Option<DataRateRange>,
        support: ModulationSupport,
    ) -> (bool, bool) {
        mut_region_dispatch!(self, handle_new_channel, index, freq, data_rates, support)
    }

    pub(crate) fn rx1_dr_offset_validate(&self, value: u8) -> Option<u8> {
        region_dispatch!(self, rx1_dr_offset_validate, value)
    }
}

macro_rules! from_region {
    ($r:tt) => {
        impl From<$r> for Configuration {
            fn from(region: $r) -> Configuration {
                Configuration::with_state(State::$r(region))
            }
        }
    };
}

#[cfg(feature = "region-as923-1")]
from_region!(AS923_1);
#[cfg(feature = "region-as923-2")]
from_region!(AS923_2);
#[cfg(feature = "region-as923-3")]
from_region!(AS923_3);
#[cfg(feature = "region-as923-4")]
from_region!(AS923_4);
#[cfg(feature = "region-in865")]
from_region!(IN865);
#[cfg(feature = "region-ru864")]
from_region!(RU864);
#[cfg(feature = "region-au915")]
from_region!(AU915);
#[cfg(feature = "region-eu868")]
from_region!(EU868);
#[cfg(feature = "region-eu433")]
from_region!(EU433);
#[cfg(feature = "region-us915")]
from_region!(US915);

pub(crate) trait RegionHandler {
    fn process_join_accept(&mut self, c_f_list: Option<&CfList>);

    /// Restore the region to its power-on channel configuration.
    fn reset(&mut self);

    /// To be called before the first Join-Request of a join cycle.
    fn start_join_cycle(&mut self) {}

    fn channel_mask_get(&self) -> ChannelMask<9>;
    fn channel_mask_set(&mut self, channel_mask: ChannelMask<9>);

    // TODO: Switch return type to Result
    fn channel_mask_update(
        &self,
        channel_mask: &mut ChannelMask<9>,
        ch_mask_ctl: u8,
        ch_mask: ChannelMask<2>,
    ) -> Option<()>;

    fn channel_mask_validate(&self, channel_mask: &ChannelMask<9>, dr: Option<DR>) -> bool;

    /// Enable the region's default channels.
    /// Used by the last ADR backoff step.
    fn enable_default_channels(&mut self);

    fn channel_dl_update(&mut self, index: u8, freq: u32) -> (bool, bool);

    fn handle_new_channel(
        &mut self,
        index: u8,
        freq: u32,
        data_rates: Option<DataRateRange>,
        support: ModulationSupport,
    ) -> (bool, bool);

    fn get_datarate(&self, dr: u8) -> Option<&Datarate>;

    fn get_default_datarate(&self) -> DR {
        DR::_0
    }

    fn get_join_datarate(&self) -> DR {
        self.get_default_datarate()
    }

    fn select_tx_channel<RNG: RngCore>(
        &mut self,
        rng: &mut RNG,
        datarate: DR,
        frame: &Frame,
        band_free: Option<&dyn Fn(&DutyCycleBand) -> bool>,
    ) -> TxChannel;

    fn snapshot_selection(&mut self);
    fn restore_selection(&mut self);
    fn duty_cycle_band(&self, freq_hz: u32) -> Option<&DutyCycleBand>;
    fn shortest_band_wait(
        &self,
        datarate: DR,
        wait: &dyn Fn(&DutyCycleBand) -> Option<u32>,
    ) -> Option<u32>;

    fn get_rx_datarate(&self, datarate: DR, rx1_dr_offset: u8, window: &Window) -> DR;
    fn get_rx2_frequency(&self) -> u32;
    fn check_tx_power(&self, tx_power: u8) -> Option<u8>;

    fn frequency_valid(&self, freq: u32) -> bool;

    /// Whether region supports modifying channel plan
    /// with `NewChannelReq`/`DlSettingsReq` MAC commands
    fn has_fixed_channel_plan(&self) -> bool;

    fn rx1_dr_offset_validate(&self, value: u8) -> Option<u8>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CyclingRng(u32);

    impl RngCore for CyclingRng {
        fn next_u32(&mut self) -> u32 {
            let value = self.0 % 4;
            self.0 += 1;
            value
        }
        fn next_u64(&mut self) -> u64 {
            self.next_u32() as u64
        }
        fn fill_bytes(&mut self, dest: &mut [u8]) {
            for byte in dest {
                *byte = self.next_u32() as u8;
            }
        }
        fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
            self.fill_bytes(dest);
            Ok(())
        }
    }

    struct ZeroRng;

    impl RngCore for ZeroRng {
        fn next_u32(&mut self) -> u32 {
            0
        }
        fn next_u64(&mut self) -> u64 {
            0
        }
        fn fill_bytes(&mut self, dest: &mut [u8]) {
            dest.fill(0);
        }
        fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
            self.fill_bytes(dest);
            Ok(())
        }
    }

    #[test]
    fn disjoint_eligible_sets_keep_independent_coverage() {
        let mut selector = ChannelSelector::default();
        let mut rng = ZeroRng;
        let low = 0b1111;
        let high = 0b1111_0000;

        assert_eq!(selector.select(&mut rng, low), Some(0));
        assert_eq!(selector.select(&mut rng, low), Some(1));
        assert_eq!(selector.select(&mut rng, high), Some(4));
        assert_eq!(
            selector.select(&mut rng, low),
            Some(2),
            "channel 0 was reused before the low set completed"
        );
        assert_eq!(selector.select(&mut rng, high), Some(5));
    }

    #[test]
    #[cfg(feature = "region-as923-1")]
    fn as923_join_datarate_is_dr2() {
        let r = Configuration::new(Region::AS923_1);
        assert_eq!(r.get_join_datarate(), DR::_2);
    }

    // Data rate options, checked against the radio's modulation support:
    // bit *i* of the result is set when every DR of supported set
    // *i* is defined in the region table and supported by the radio.
    #[test]
    #[cfg(feature = "region-eu868")]
    fn eu868_satisfied_sets() {
        use crate::region::dynamic_channel_plans::eu868::EU868Region;
        // LoRa only: the minimum set only.
        assert_eq!(EU868Region::satisfied_sets(ModulationSupport::LORA), 0b001);
        // LoRa + FSK (DR0-DR7): the first two sets.
        assert_eq!(
            EU868Region::satisfied_sets(ModulationSupport { fsk: true, lr_fhss: false }),
            0b011
        );
        // All modulations (DR0-DR11): every set.
        assert_eq!(
            EU868Region::satisfied_sets(ModulationSupport { fsk: true, lr_fhss: true }),
            0b111
        );
    }

    #[test]
    #[cfg(feature = "region-in865")]
    fn in865_satisfied_sets() {
        use crate::region::dynamic_channel_plans::in865::IN865Region;
        // DR6 is RFU in the IN865 table: LoRa only covers the minimum set
        // FSK adds the second option (DR0-DR5 + DR7).
        assert_eq!(IN865Region::satisfied_sets(ModulationSupport::LORA), 0b001);
        assert_eq!(
            IN865Region::satisfied_sets(ModulationSupport { fsk: true, lr_fhss: false }),
            0b11
        );
    }

    #[test]
    #[cfg(feature = "region-us915")]
    fn us915_satisfied_sets() {
        use crate::region::fixed_channel_plans::us915::US915Region;
        // DR7 is RFU in the US915 table:
        // - LoRa only (DR0-DR4, DR8-DR13) covers the minimum set
        // - the full option needs the LR-FHSS DR5/DR6
        assert_eq!(US915Region::satisfied_sets(ModulationSupport::LORA), 0b001);
        assert_eq!(
            US915Region::satisfied_sets(ModulationSupport { fsk: true, lr_fhss: false }),
            0b001
        );
        assert_eq!(
            US915Region::satisfied_sets(ModulationSupport { fsk: true, lr_fhss: true }),
            0b11
        );
    }

    #[test]
    #[cfg(feature = "region-au915")]
    fn au915_satisfied_sets() {
        use crate::region::fixed_channel_plans::au915::AU915Region;
        // DR7 is a defined (FHSS) datarate in AU915:
        // - LoRa only (DR0-DR6, DR8-DR13) covers the minimum set
        // - the full option needs DR7
        assert_eq!(AU915Region::satisfied_sets(ModulationSupport::LORA), 0b001);
        assert_eq!(
            AU915Region::satisfied_sets(ModulationSupport { fsk: true, lr_fhss: true }),
            0b11
        );
    }

    #[test]
    #[cfg(feature = "region-eu433")]
    fn eu433_satisfied_sets() {
        use crate::region::dynamic_channel_plans::eu433::EU433Region;
        // DR7 is FSK: LoRa-only covers the minimum set, FSK adds the
        // second option (DR0-DR7).
        assert_eq!(EU433Region::satisfied_sets(ModulationSupport::LORA), 0b01);
        assert_eq!(
            EU433Region::satisfied_sets(ModulationSupport { fsk: true, lr_fhss: false }),
            0b11
        );
    }

    #[test]
    #[cfg(feature = "region-as923-1")]
    fn as923_satisfied_sets() {
        use crate::region::dynamic_channel_plans::as923::AS923Region;
        // DR7 is FSK: LoRa-only covers the minimum set, FSK adds the
        // second option (DR0-DR7).
        assert_eq!(AS923Region::<923_200_000, 0>::satisfied_sets(ModulationSupport::LORA), 0b01);
        assert_eq!(
            AS923Region::<923_200_000, 0>::satisfied_sets(ModulationSupport {
                fsk: true,
                lr_fhss: false
            }),
            0b11
        );
    }

    #[test]
    #[cfg(feature = "region-ru864")]
    fn ru864_satisfied_sets() {
        use crate::region::dynamic_channel_plans::ru864::RU864Region;
        // DR7 is FSK: LoRa-only covers the minimum set, FSK adds the
        // second option (DR0-DR7).
        assert_eq!(RU864Region::satisfied_sets(ModulationSupport::LORA), 0b01);
        assert_eq!(
            RU864Region::satisfied_sets(ModulationSupport { fsk: true, lr_fhss: false }),
            0b11
        );
    }

    #[test]
    #[cfg(feature = "region-eu868")]
    fn eu868_join_datarate_is_dr0() {
        let r = Configuration::new(Region::EU868);
        assert_eq!(r.get_join_datarate(), DR::_0);
    }

    #[test]
    #[cfg(feature = "region-eu868")]
    fn eu868_fsk_and_fhss_datarates() {
        // DR7 is the FSK datarate
        // DR8-DR11 are LR-FHSS
        let r = Configuration::new(Region::EU868);
        assert!(!fixed_channel_plans::is_wideband(r.get_datarate(6).unwrap()));
        assert_eq!(r.get_datarate(7).unwrap().modulation, Modulation::Fsk);
        assert!(!fixed_channel_plans::is_wideband(r.get_datarate(7).unwrap()));
        assert_eq!(r.get_datarate(7).unwrap().max_mac_payload_size, 250);
        assert_eq!(
            r.get_datarate(8).unwrap().modulation,
            Modulation::LrFhss(LrFhssCodingRate::_1_3)
        );
        assert!(fixed_channel_plans::is_wideband(r.get_datarate(8).unwrap()));
        assert_eq!(r.get_datarate(9).unwrap().max_mac_payload_size, 123);
        assert_eq!(
            r.get_datarate(10).unwrap().modulation,
            Modulation::LrFhss(LrFhssCodingRate::_1_3)
        );
        assert_eq!(r.get_datarate(11).unwrap().max_mac_payload_size, 123);
        // DR12..DR14 are RFU.
        assert!(r.get_datarate(12).is_none());
    }

    // RP002-1.0.3 Table 97: without a repeater DR7 (FSK) carries 250 bytes,
    // like DR4 and DR5; with one it is limited to 230.
    #[test]
    #[cfg(feature = "region-in865")]
    fn in865_fsk_max_payload_length() {
        let r = Configuration::new(Region::IN865);
        assert_eq!(r.get_datarate(7).unwrap().modulation, Modulation::Fsk);
        assert_eq!(r.get_max_payload_length(DR::_7, false, false), 250);
        assert_eq!(r.get_max_payload_length(DR::_7, true, false), 230);
        assert_eq!(
            r.get_max_payload_length(DR::_7, false, false),
            r.get_max_payload_length(DR::_5, false, false)
        );
    }

    #[test]
    #[cfg(feature = "region-as923-1")]
    fn test_rx1_dr_offset_as923() {
        let r = Configuration::new(Region::AS923_1);
        assert_eq!(r.get_rx_datarate(DR::_0, 5, &Window::_1), DR::_0);
        assert_eq!(r.get_rx_datarate(DR::_1, 0, &Window::_1), DR::_1);
        assert_eq!(r.get_rx_datarate(DR::_1, 1, &Window::_1), DR::_0);
        assert_eq!(r.get_rx_datarate(DR::_2, 0, &Window::_1), DR::_2);
        assert_eq!(r.get_rx_datarate(DR::_2, 2, &Window::_1), DR::_0);
        assert_eq!(r.get_rx_datarate(DR::_3, 0, &Window::_1), DR::_3);
        assert_eq!(r.get_rx_datarate(DR::_3, 2, &Window::_1), DR::_1);
        assert_eq!(r.get_rx_datarate(DR::_4, 0, &Window::_1), DR::_4);
        assert_eq!(r.get_rx_datarate(DR::_4, 2, &Window::_1), DR::_2);
        assert_eq!(r.get_rx_datarate(DR::_5, 0, &Window::_1), DR::_5);
        assert_eq!(r.get_rx_datarate(DR::_5, 2, &Window::_1), DR::_3);
        assert_eq!(r.get_rx_datarate(DR::_6, 0, &Window::_1), DR::_6);
        assert_eq!(r.get_rx_datarate(DR::_6, 2, &Window::_1), DR::_4);
        assert_eq!(r.get_rx_datarate(DR::_7, 0, &Window::_1), DR::_7);
        assert_eq!(r.get_rx_datarate(DR::_7, 5, &Window::_1), DR::_2);
        // Extra rates for offsets 6 and 7
        assert_eq!(r.get_rx_datarate(DR::_0, 6, &Window::_1), DR::_1);
        assert_eq!(r.get_rx_datarate(DR::_0, 7, &Window::_1), DR::_2);
        assert_eq!(r.get_rx_datarate(DR::_6, 6, &Window::_1), DR::_7);
        assert_eq!(r.get_rx_datarate(DR::_6, 7, &Window::_1), DR::_7);
        assert_eq!(r.get_rx_datarate(DR::_7, 6, &Window::_1), DR::_7);
        assert_eq!(r.get_rx_datarate(DR::_7, 7, &Window::_1), DR::_7);
    }

    #[test]
    #[cfg(feature = "region-eu433")]
    fn test_rx1_dr_offset_eu433() {
        let r = Configuration::new(Region::EU433);
        assert_eq!(r.get_rx_datarate(DR::_0, 4, &Window::_1), DR::_0);
        assert_eq!(r.get_rx_datarate(DR::_5, 4, &Window::_1), DR::_1);
    }

    #[test]
    #[cfg(feature = "region-eu868")]
    fn test_duty_cycle_band_eu868() {
        let r = Configuration::new(Region::EU868);
        // ETSI sub-bands
        assert_eq!(r.duty_cycle_band(863_500_000).unwrap().regulation, BandDuty::ZeroOnePercent);
        assert_eq!(r.duty_cycle_band(868_100_000).unwrap().regulation, BandDuty::OnePercent);
        assert_eq!(r.duty_cycle_band(868_500_000).unwrap().regulation, BandDuty::OnePercent);
        assert_eq!(r.duty_cycle_band(869_000_000).unwrap().regulation, BandDuty::ZeroOnePercent);
        // the RX2 frequency 869.525 is in the 10 % band
        assert_eq!(r.duty_cycle_band(869_525_000).unwrap().regulation, BandDuty::TenPercent);
        assert_eq!(r.duty_cycle_band(869_900_000).unwrap().regulation, BandDuty::OnePercent);
        // uncovered gaps fall to the global band
        assert_eq!(r.duty_cycle_band(868_650_000).unwrap().regulation, BandDuty::ZeroOnePercent);
        assert_eq!(r.duty_cycle_band(869_300_000).unwrap().regulation, BandDuty::ZeroOnePercent);
        assert_eq!(r.duty_cycle_band(869_675_000).unwrap().regulation, BandDuty::ZeroOnePercent);
        // outside the band table: no duty cycle tracked, but restrictions
        // are (hopefully) handled by other means
        assert!(r.duty_cycle_band(871_000_000).is_none());
    }

    #[test]
    #[cfg(feature = "region-eu868")]
    fn test_dynamic_region_frequency_range() {
        let r = Configuration::new(Region::EU868);
        assert!(r.frequency_valid(863_000_000));
        assert!(r.frequency_valid(868_000_000));
        assert!(!r.frequency_valid(870_000_000));

        assert!(!r.frequency_valid(862_900_000));
        assert!(!r.frequency_valid(870_000_001));

        // Invalid in default eu868 frequency range, but valid in some areas
        assert!(!r.frequency_valid(872_000_000));
    }

    #[test]
    #[cfg(feature = "region-eu868")]
    fn test_rx1_dr_offset_eu868() {
        let r = Configuration::new(Region::EU868);
        assert_eq!(r.get_rx_datarate(DR::_0, 4, &Window::_1), DR::_0);
        assert_eq!(r.get_rx_datarate(DR::_5, 4, &Window::_1), DR::_1);
        assert_eq!(r.get_rx_datarate(DR::_11, 0, &Window::_1), DR::_2);
        assert_eq!(r.get_rx_datarate(DR::_11, 1, &Window::_1), DR::_1);
        // Invalid DR should return DR::_0
        assert_eq!(r.get_rx_datarate(DR::_12, 0, &Window::_1), DR::_0);
    }

    #[test]
    #[cfg(feature = "region-in865")]
    fn test_rx1_dr_offset_in865() {
        let r = Configuration::new(Region::IN865);
        assert_eq!(r.get_rx_datarate(DR::_0, 5, &Window::_1), DR::_0);
        assert_eq!(r.get_rx_datarate(DR::_1, 0, &Window::_1), DR::_1);
        assert_eq!(r.get_rx_datarate(DR::_1, 1, &Window::_1), DR::_0);
        assert_eq!(r.get_rx_datarate(DR::_2, 0, &Window::_1), DR::_2);
        assert_eq!(r.get_rx_datarate(DR::_2, 2, &Window::_1), DR::_0);
        assert_eq!(r.get_rx_datarate(DR::_3, 0, &Window::_1), DR::_3);
        assert_eq!(r.get_rx_datarate(DR::_3, 2, &Window::_1), DR::_1);
        assert_eq!(r.get_rx_datarate(DR::_4, 0, &Window::_1), DR::_4);
        assert_eq!(r.get_rx_datarate(DR::_4, 2, &Window::_1), DR::_2);
        assert_eq!(r.get_rx_datarate(DR::_5, 0, &Window::_1), DR::_5);
        assert_eq!(r.get_rx_datarate(DR::_5, 2, &Window::_1), DR::_3);
        // No DR6 in this region
        assert_eq!(r.get_rx_datarate(DR::_7, 0, &Window::_1), DR::_7);
        assert_eq!(r.get_rx_datarate(DR::_7, 5, &Window::_1), DR::_2);
        // Extra rates for offsets 6 and 7
        assert_eq!(r.get_rx_datarate(DR::_0, 6, &Window::_1), DR::_1);
        assert_eq!(r.get_rx_datarate(DR::_0, 7, &Window::_1), DR::_2);
        assert_eq!(r.get_rx_datarate(DR::_5, 6, &Window::_1), DR::_5);
        assert_eq!(r.get_rx_datarate(DR::_5, 7, &Window::_1), DR::_7);
        assert_eq!(r.get_rx_datarate(DR::_7, 6, &Window::_1), DR::_7);
        assert_eq!(r.get_rx_datarate(DR::_7, 7, &Window::_1), DR::_7);
    }

    #[test]
    #[cfg(feature = "region-ru864")]
    fn test_dynamic_region_frequency_range_ru864() {
        let r = Configuration::new(Region::RU864);
        assert!(r.frequency_valid(864_000_000));
        assert!(r.frequency_valid(868_900_000));
        assert!(!r.frequency_valid(870_000_000));

        assert!(!r.frequency_valid(863_900_000));
        assert!(!r.frequency_valid(870_000_001));
    }

    #[test]
    #[cfg(feature = "region-ru864")]
    fn test_rx1_dr_offset_ru864() {
        let r = Configuration::new(Region::RU864);
        assert_eq!(r.get_rx_datarate(DR::_0, 5, &Window::_1), DR::_0);
        assert_eq!(r.get_rx_datarate(DR::_3, 2, &Window::_1), DR::_1);
        assert_eq!(r.get_rx_datarate(DR::_5, 0, &Window::_1), DR::_5);
        assert_eq!(r.get_rx_datarate(DR::_5, 5, &Window::_1), DR::_0);
        // No LR-FHSS rates in this region, DR8 and up map to DR0
        assert_eq!(r.get_rx_datarate(DR::_8, 0, &Window::_1), DR::_0);
        // RX2 is DR0 on 869.1 MHz
        assert_eq!(r.get_rx_datarate(DR::_5, 0, &Window::_2), DR::_0);
        assert_eq!(r.get_rx2_frequency(), 869_100_000);
        assert_eq!(r.rx1_dr_offset_validate(5), Some(5));
        assert_eq!(r.rx1_dr_offset_validate(6), None);
    }

    #[test]
    #[cfg(feature = "region-ru864")]
    fn test_tx_power_ru864() {
        let r = Configuration::new(Region::RU864);
        // TXPower 0..7 is MaxEIRP (16 dBm) minus 2 dB per step
        assert_eq!(r.check_tx_power(0), Some(Some(16)));
        assert_eq!(r.check_tx_power(7), Some(Some(2)));
        assert_eq!(r.check_tx_power(8), None);
    }

    #[test]
    #[cfg(feature = "region-au915")]
    fn test_fixed_au915_frequency_range() {
        let r = Configuration::new(Region::AU915);
        assert!(r.frequency_valid(915_000_000));
        assert!(!r.frequency_valid(928_000_000));

        assert!(!r.frequency_valid(902_900_000));
        assert!(!r.frequency_valid(930_000_001));
    }

    #[test]
    #[cfg(feature = "region-au915")]
    fn test_rx1_dr_offset_au915() {
        let r = Configuration::new(Region::AU915);
        assert_eq!(r.get_rx_datarate(DR::_0, 4, &Window::_1), DR::_8);
        assert_eq!(r.get_rx_datarate(DR::_1, 0, &Window::_1), DR::_9);
        assert_eq!(r.get_rx_datarate(DR::_6, 0, &Window::_1), DR::_13);
        assert_eq!(r.get_rx_datarate(DR::_6, 1, &Window::_1), DR::_13);
        assert_eq!(r.get_rx_datarate(DR::_6, 2, &Window::_1), DR::_12);
        assert_eq!(r.get_rx_datarate(DR::_7, 0, &Window::_1), DR::_9);
        assert_eq!(r.get_rx_datarate(DR::_7, 1, &Window::_1), DR::_8);
        // Invalid DR should return DR::_8
        assert_eq!(r.get_rx_datarate(DR::_12, 0, &Window::_1), DR::_8);
    }

    #[test]
    #[cfg(feature = "region-us915")]
    fn test_us915_chmaskcntl5_single_block() {
        // ChMaskCntl=5: each of the 8 LSBs controls a bank of 8 125 kHz channels
        // plus the paired 500 kHz channel: bit i -> channels [8i, 8i+7] and 64+i
        // (RP002 2.5.5, Table 19)
        let r = Configuration::new(Region::US915);
        let mut mask = ChannelMask::<9>::default();
        r.channel_mask_update(&mut mask, 5, ChannelMask::<2>::new(&[0b0000_0010, 0x00]).unwrap())
            .unwrap();
        for ch in 0..72 {
            let expected = (8..=15).contains(&ch) || ch == 65;
            assert_eq!(mask.is_enabled(ch).unwrap(), expected, "channel {ch}");
        }
    }

    #[test]
    #[cfg(feature = "region-us915")]
    fn test_us915_chmaskcntl5_multiple_blocks() {
        let r = Configuration::new(Region::US915);
        let mut mask = ChannelMask::<9>::default();
        r.channel_mask_update(&mut mask, 5, ChannelMask::<2>::new(&[0b1000_0001, 0x00]).unwrap())
            .unwrap();
        for ch in 0..72 {
            let expected = (0..=7).contains(&ch) || (56..=63).contains(&ch) || ch == 64 || ch == 71;
            assert_eq!(mask.is_enabled(ch).unwrap(), expected, "channel {ch}");
        }
    }

    #[test]
    #[cfg(feature = "region-us915")]
    fn test_us915_chmaskcntl5_rfu_msbs_ignored() {
        // the 8 MSBs of the ChMask are RFU and must not affect the result
        let r = Configuration::new(Region::US915);
        let mut with_rfu = ChannelMask::<9>::default();
        let mut without_rfu = ChannelMask::<9>::default();
        r.channel_mask_update(&mut with_rfu, 5, ChannelMask::<2>::new(&[0x05, 0xFF]).unwrap())
            .unwrap();
        r.channel_mask_update(&mut without_rfu, 5, ChannelMask::<2>::new(&[0x05, 0x00]).unwrap())
            .unwrap();
        for ch in 0..72 {
            assert_eq!(with_rfu.is_enabled(ch).unwrap(), without_rfu.is_enabled(ch).unwrap());
        }
    }

    #[test]
    #[cfg(feature = "region-us915")]
    fn test_us915_data_frames_cover_enabled_channels_before_reuse() {
        let mut config = Configuration::new(Region::US915);
        let mut mask = ChannelMask::<9>::default();
        for bank in 0..9 {
            mask.set_bank(bank, 0);
        }
        for channel in 0..5 {
            mask.set_channel(channel, true);
        }
        config.channel_mask_set(mask);

        let mut rng = CyclingRng(0);
        let mut seen = [None; 5];
        for packet in 0..5 {
            let (tx, _) = config.create_tx_config(&mut rng, DR::_0, &Frame::Data, None);
            assert!(
                !seen.contains(&Some(tx.rf.frequency)),
                "all enabled channels must be used before reuse (packet {packet})"
            );
            seen[packet] = Some(tx.rf.frequency);
        }
        assert!(seen.iter().all(Option::is_some));
    }

    #[test]
    #[cfg(feature = "region-us915")]
    fn test_enable_default_channels_us915() {
        let mut r = Configuration::new(Region::US915);
        let mut mask = ChannelMask::<9>::default();
        mask.set_bank(0, 0x00);
        mask.set_channel(70, false);
        r.channel_mask_set(mask);

        r.enable_default_channels();

        let mask = r.channel_mask_get();
        for ch in 0..72 {
            assert!(mask.is_enabled(ch).unwrap(), "channel {ch}");
        }
    }

    #[test]
    #[cfg(feature = "region-us915")]
    fn test_fixed_us915_frequency_range() {
        let r = Configuration::new(Region::US915);
        assert!(r.frequency_valid(902_000_000));
        assert!(r.frequency_valid(915_000_000));
        assert!(!r.frequency_valid(928_000_000));

        assert!(!r.frequency_valid(901_900_000));
        assert!(!r.frequency_valid(928_000_001));
    }

    #[test]
    #[cfg(feature = "region-us915")]
    fn test_rx1_dr_offset_us915() {
        let r = Configuration::new(Region::US915);
        assert_eq!(r.get_rx_datarate(DR::_0, 3, &Window::_1), DR::_8);
        assert_eq!(r.get_rx_datarate(DR::_1, 0, &Window::_1), DR::_11);
        assert_eq!(r.get_rx_datarate(DR::_4, 0, &Window::_1), DR::_13);
        assert_eq!(r.get_rx_datarate(DR::_4, 1, &Window::_1), DR::_13);
        assert_eq!(r.get_rx_datarate(DR::_4, 2, &Window::_1), DR::_12);
        assert_eq!(r.get_rx_datarate(DR::_5, 0, &Window::_1), DR::_10);
        assert_eq!(r.get_rx_datarate(DR::_5, 1, &Window::_1), DR::_9);
        assert_eq!(r.get_rx_datarate(DR::_6, 0, &Window::_1), DR::_11);
        assert_eq!(r.get_rx_datarate(DR::_6, 1, &Window::_1), DR::_10);
        // Invalid DR should return DR::_8
        assert_eq!(r.get_rx_datarate(DR::_12, 0, &Window::_1), DR::_8);
    }
}
