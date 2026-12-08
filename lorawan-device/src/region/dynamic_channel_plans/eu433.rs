/// EU433 region support (433.05..434.79 MHz)
///
/// EU433 end-devices SHALL support one of the two following data rate options:
/// 1. DR0 to DR5 (minimum set supported for certification)
/// 2. DR0 to DR7
use super::*;

const MAX_EIRP: u8 = 16;

pub(crate) type EU433 = DynamicChannelPlan<EU433Region>;

#[derive(Default, Clone)]
#[allow(clippy::upper_case_acronyms)]
pub struct EU433Region;

fn eu433_freq_check(f: u32) -> bool {
    (433_050_000..434_790_000).contains(&f)
}

impl<R: DynamicChannelRegion> DynamicChannelPlan<R> {
    pub fn new_eu433() -> Self {
        Self::new(eu433_freq_check)
    }
}

/// EU433 data rate options (RP002-1.0.3):
/// - DR0-DR5 (minimum)
/// - DR0-DR7
pub(crate) const SUPPORTED_SETS: [u16; 2] = [0x003F, 0x00FF];

// ETSI EN 300 220-2 V3.3.1 (2025-03) band H (RP002-1.0.4).
// 433.05-434.79 MHz, ≤ 10 %
const BANDS: [DutyCycleBand; 1] = [DutyCycleBand {
    freq_min: 433_050_000,
    freq_max: 434_790_000,
    regulation: BandDuty::TenPercent,
}];
const _: () = assert!(BANDS.len() <= crate::mac::scheduler::MAX_BANDS);

impl ChannelRegion for EU433Region {
    const DEFAULT_RX2_FREQ: u32 = 434_665_000;
    const MAX_RX1_DR_OFFSET: u8 = 5;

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
            0..=5 => Some(MAX_EIRP - (2 * pw)),
            _ => None,
        }
    }
}

impl DynamicChannelRegion for EU433Region {
    const NUM_JOIN_CHANNELS: u8 = 3;

    fn get_rx_datarate(tx_dr: DR, rx1_dr_offset: u8, window: &Window) -> DR {
        match window {
            Window::_1 => {
                let dr = match tx_dr {
                    DR::_0 | DR::_1 | DR::_2 | DR::_3 | DR::_4 | DR::_5 | DR::_6 | DR::_7 => tx_dr,
                    DR::_8 | DR::_9 | DR::_10 | DR::_11 | DR::_12 | DR::_13 | DR::_14 | DR::_15 => {
                        DR::_0
                    }
                };
                dr.offset_sub(rx1_dr_offset)
            }
            Window::_2 => DR::_0,
        }
    }

    fn init_channels(channels: &mut ChannelPlan) {
        channels[0] = Some(Channel::new(433_175_000, DR::_0, DR::_5));
        channels[1] = Some(Channel::new(433_375_000, DR::_0, DR::_5));
        channels[2] = Some(Channel::new(433_575_000, DR::_0, DR::_5));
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
