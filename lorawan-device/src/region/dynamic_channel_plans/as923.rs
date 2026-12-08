/// AS923 region support (915..928 MHz)
///
/// AS923 end-devices SHALL support one of the two following data rate options:
/// 1. DR0 to DR5 (minimum set supported for certification)
/// 2. DR0 to DR7
use super::*;

const MAX_EIRP: u8 = 16;

pub(crate) type AS923_1 = DynamicChannelPlan<AS923Region<923_200_000, 0>>;
pub(crate) type AS923_2 = DynamicChannelPlan<AS923Region<921_400_000, 1800000>>;
pub(crate) type AS923_3 = DynamicChannelPlan<AS923Region<916_500_000, 6600000>>;
pub(crate) type AS923_4 = DynamicChannelPlan<AS923Region<917_300_000, 5900000>>;

#[derive(Default, Clone)]
#[allow(clippy::upper_case_acronyms)]
pub struct AS923Region<const DEFAULT_RX2: u32, const O: u32>;

/// AS923 data rate options (RP002-1.0.3):
/// - DR0-DR5 (minimum)
/// - DR0-DR7
pub(crate) const SUPPORTED_SETS: [u16; 2] = [0x003F, 0x00FF];

// AS923 band per RP002-1.0.4 §2.10.
// 915-928 MHz, ≤ 1 % (default channels, Tables 55 and 56).
const BANDS: [DutyCycleBand; 1] = [DutyCycleBand {
    freq_min: 915_000_000,
    freq_max: 928_000_000,
    regulation: BandDuty::OnePercent,
}];
const _: () = assert!(BANDS.len() <= crate::mac::scheduler::MAX_BANDS);

impl<const DEFAULT_RX2: u32, const OFFSET: u32> ChannelRegion for AS923Region<DEFAULT_RX2, OFFSET> {
    const DEFAULT_RX2_FREQ: u32 = DEFAULT_RX2;
    const MAX_RX1_DR_OFFSET: u8 = 7;

    fn datarates() -> &'static [Option<Datarate>; NUM_DATARATES as usize] {
        &DATARATES
    }

    fn duty_cycle_bands() -> &'static [DutyCycleBand] {
        &BANDS
    }

    fn supported_sets() -> &'static [u16] {
        &SUPPORTED_SETS
    }

    fn tx_power_adjust(pw: u8) -> Option<u8> {
        match pw {
            0..=7 => Some(MAX_EIRP - (2 * pw)),
            _ => None,
        }
    }
}

fn as924_generic_freq_check(f: u32) -> bool {
    (915_000_000..928_000_000).contains(&f)
}

fn as924_4_freq_check(f: u32) -> bool {
    (917_000_000..920_000_000).contains(&f)
}

impl<R: DynamicChannelRegion> DynamicChannelPlan<R> {
    pub fn new_as924() -> Self {
        Self::new(as924_generic_freq_check)
    }

    pub fn new_as924_4() -> Self {
        Self::new(as924_4_freq_check)
    }
}

impl<const DEFAULT_RX2: u32, const OFFSET: u32> DynamicChannelRegion
    for AS923Region<DEFAULT_RX2, OFFSET>
{
    const NUM_JOIN_CHANNELS: u8 = 2;

    fn join_datarate() -> DR {
        DR::_2
    }

    fn get_rx_datarate(tx_dr: DR, rx1_dr_offset: u8, window: &Window) -> DR {
        // TODO: Handle DwellTime, current values correspond to Dwelltime = 0
        // In case DwellTime is 1, minimum data rate is DR::_2
        match window {
            Window::_1 => match tx_dr {
                DR::_0 | DR::_1 | DR::_2 | DR::_3 | DR::_4 | DR::_5 | DR::_6 | DR::_7 => {
                    if rx1_dr_offset < 6 {
                        tx_dr.offset_sub(rx1_dr_offset)
                    } else {
                        u8::into(core::cmp::min(tx_dr as u8 + rx1_dr_offset - 5, DR::_7 as u8))
                    }
                }
                DR::_8 | DR::_9 | DR::_10 | DR::_11 | DR::_12 | DR::_13 | DR::_14 | DR::_15 => {
                    DR::_0
                }
            },
            Window::_2 => DR::_2,
        }
    }

    // Network gateways listen on the default channels with DR0..=DR5. The
    // Join-Request selection is restricted to DR2..=DR5 separately.
    fn init_channels(channels: &mut ChannelPlan) {
        channels[0] = Some(Channel::new(923200000 - OFFSET, DR::_0, DR::_5));
        channels[1] = Some(Channel::new(923400000 - OFFSET, DR::_0, DR::_5));
    }
}

use super::{Bandwidth, Datarate, SpreadingFactor};

pub(crate) const DATARATES: [Option<Datarate>; NUM_DATARATES as usize] = [
    // DR0
    Some(Datarate::lora(SpreadingFactor::_12, Bandwidth::_125KHz, 59, 0)),
    // DR1
    Some(Datarate::lora(SpreadingFactor::_11, Bandwidth::_125KHz, 59, 0)),
    // DR2
    Some(Datarate::lora(SpreadingFactor::_10, Bandwidth::_125KHz, 123, 19)),
    // DR3
    Some(Datarate::lora(SpreadingFactor::_9, Bandwidth::_125KHz, 123, 61)),
    // DR4
    Some(Datarate::lora(SpreadingFactor::_8, Bandwidth::_125KHz, 250, 133)),
    // DR5
    Some(Datarate::lora(SpreadingFactor::_7, Bandwidth::_125KHz, 250, 250)),
    // DR6
    Some(Datarate::lora(SpreadingFactor::_7, Bandwidth::_250KHz, 250, 250)),
    // DR7: FSK 50 kbps
    Some(Datarate::fsk(250)),
    // DR8..DR14: RFU
    None,
    None,
    None,
    None,
    None,
    None,
    None,
];
