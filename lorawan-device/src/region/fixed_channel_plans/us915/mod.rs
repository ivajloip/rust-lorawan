/// US915 region support (902..928 MHz)
///
/// US902-928 end-devices SHALL support one of the two following data rate options:
/// 1. DR0 to DR4 and DR8 to DR13 (minimum set supported for certification)
/// 2. DR0 to DR13 (all data rates implemented)
///
/// Current status: DR5 and DR6 are unimplemented (LR-FHSS)
use super::*;

mod frequencies;
use frequencies::*;

mod datarates;
use datarates::*;

const US_DBM: u8 = 21;
const MAX_EIRP: u8 = 30;

/// State struct for the `US915` region. This struct may be created directly if you wish to fine-tune some parameters.
/// At this time specifying a bias for the subband used during the join process is supported using
/// [`set_join_bias`](Self::set_join_bias) and [`set_join_bias_and_noncompliant_retries`](Self::set_join_bias_and_noncompliant_retries)
/// is suppored. This struct can then be turned into a [`Configuration`] as it implements [`Into<Configuration>`].
///
/// # Note:
///
/// Only [`US915`] and [`AU915`] can be created using this method, because they are the only ones which have
/// parameters that may be fine-tuned at the region level. To create a [`Configuration`] for other regions, use
/// [`Configuration::new`] and specify the region using the [`Region`] enum.
///
/// # Example: Setting up join bias
///
/// ```
/// use lorawan_device::region::{Configuration, US915, Subband};
///
/// let mut us915 = US915::new();
/// // Subband 2 is commonly used for The Things Network.
/// us915.set_join_bias(Subband::_2);
/// let configuration: Configuration = us915.into();
/// ```
#[derive(Clone)]
pub struct US915(pub(crate) FixedChannelPlan<US915Region>);

impl US915 {
    pub fn get_max_payload_length(datarate: DR, repeater_compatible: bool, dwell_time: bool) -> u8 {
        US915Region::get_max_payload_length(datarate, repeater_compatible, dwell_time)
    }

    pub fn certified_datarates(support: ModulationSupport, rx: bool) -> u16 {
        US915Region::certified_datarates(support, rx)
    }

    pub fn supported_sets() -> &'static [u16] {
        US915Region::supported_sets()
    }

    pub fn satisfied_sets(support: ModulationSupport) -> u8 {
        US915Region::satisfied_sets(support)
    }
}

fn us915_default_freq(f: u32) -> bool {
    (902_000_000..=928_000_000).contains(&f)
}

impl Default for US915 {
    fn default() -> US915 {
        US915(FixedChannelPlan::new(us915_default_freq))
    }
}

#[derive(Default, Clone)]
pub(crate) struct US915Region;

/// US915 data rate options (RP002-1.0.3):
/// - DR0-DR4 and DR8-DR13 (minimum)
/// - DR0-DR13 (all), where DR7 is RFU
pub(crate) const SUPPORTED_SETS: [u16; 2] = [0x3F1F, 0x3F7F];

impl ChannelRegion for US915Region {
    const DEFAULT_RX2_FREQ: u32 = 923_300_000;
    const MAX_RX1_DR_OFFSET: u8 = 3;

    fn datarates() -> &'static [Option<Datarate>; NUM_DATARATES as usize] {
        &DATARATES
    }

    fn supported_sets() -> &'static [u16] {
        &SUPPORTED_SETS
    }
    fn tx_power_adjust(pw: u8) -> Option<u8> {
        // Note: FCC regulation requires hopping over at least 50 channels when using
        // maximum output power. This is achieved either when more than 50
        // LoRa/125 kHz channels are enabled and/or when at least one LR-FHSS
        // channel is enabled. It is possible to have end-devices with less channels
        // when limiting the conducted transmit power of the end-device to 21 dBm.
        match pw {
            0..=14 => Some(core::cmp::min(US_DBM, MAX_EIRP - (2 * pw))),
            _ => None,
        }
    }
}

impl FixedChannelRegion for US915Region {
    fn uplink_channels() -> &'static [u32; 72] {
        &UPLINK_CHANNEL_MAP
    }
    fn downlink_channels() -> &'static [u32; 8] {
        &DOWNLINK_CHANNEL_MAP
    }
    fn get_rx_datarate(tx_dr: DR, rx1_dr_offset: u8, window: &Window) -> DR {
        match window {
            Window::_1 => match tx_dr {
                DR::_0 | DR::_1 | DR::_2 | DR::_3 | DR::_4 => {
                    let dr = DR::_10 as u8 + tx_dr as u8 - rx1_dr_offset;
                    u8::into(dr.clamp(DR::_8 as u8, DR::_13 as u8))
                }
                DR::_5 | DR::_6 => {
                    let dr = DR::_5 as u8 + tx_dr as u8 - rx1_dr_offset;
                    u8::into(dr.clamp(DR::_8 as u8, DR::_11 as u8))
                }
                // Fall back to DR::_8 for unimplemented regions
                _ => DR::_8,
            },
            Window::_2 => DR::_8,
        }
    }
}
