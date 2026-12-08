/// EU868 region support (863..870 MHz)
///
/// EU863-870 end-devices SHALL support one of the three following data rate options:
/// 1. DR0 to DR5 (minimum set supported for certification)
/// 2. DR0 to DR7
/// 3. DR0 to DR11 (all data rates implemented)
use super::*;

const MAX_EIRP: u8 = 16;

pub(crate) type EU868 = DynamicChannelPlan<EU868Region>;

#[derive(Default, Clone)]
#[allow(clippy::upper_case_acronyms)]
pub struct EU868Region;

fn eu868_freq_check(f: u32) -> bool {
    (863_000_000..870_000_000).contains(&f)
}

impl<R: DynamicChannelRegion> DynamicChannelPlan<R> {
    pub fn new_eu868() -> Self {
        Self::new(eu868_freq_check)
    }
}

/// EU868 data rate options (RP002-1.0.3):
/// - DR0-DR5 (minimum)
/// - DR0-DR7
/// - DR0-DR11 (all)
pub(crate) const SUPPORTED_SETS: [u16; 3] = [0x003F, 0x00FF, 0x0FFF];

// ETSI EN 300 220-2 V3.3.1 (2025-03) sub-bands.
const BANDS: [DutyCycleBand; 7] = [
    // ETSI K: 863-865 MHz, ≤ 0.1 %
    DutyCycleBand {
        freq_min: 863_000_000,
        freq_max: 865_000_000,
        regulation: BandDuty::ZeroOnePercent,
    },
    // ETSI L: 865-868 MHz, ≤ 1 %
    DutyCycleBand {
        freq_min: 865_000_000,
        freq_max: 868_000_000,
        regulation: BandDuty::OnePercent,
    },
    // ETSI M: 868.0-868.6 MHz, ≤ 1 %
    DutyCycleBand {
        freq_min: 868_000_000,
        freq_max: 868_600_000,
        regulation: BandDuty::OnePercent,
    },
    // ETSI N: 868.7-869.2 MHz, ≤ 0.1 %
    DutyCycleBand {
        freq_min: 868_700_000,
        freq_max: 869_200_000,
        regulation: BandDuty::ZeroOnePercent,
    },
    // ETSI O: 869.4-869.65 MHz, ≤ 10 %
    DutyCycleBand {
        freq_min: 869_400_000,
        freq_max: 869_650_000,
        regulation: BandDuty::TenPercent,
    },
    // ETSI Q: 869.7-870 MHz, ≤ 1 %
    DutyCycleBand {
        freq_min: 869_700_000,
        freq_max: 870_000_000,
        regulation: BandDuty::OnePercent,
    },
    // uncovered gaps: force global 0.1 %
    DutyCycleBand {
        freq_min: 863_000_000,
        freq_max: 870_000_000,
        regulation: BandDuty::ZeroOnePercent,
    },
];
const _: () = assert!(BANDS.len() <= crate::mac::scheduler::MAX_BANDS);

impl ChannelRegion for EU868Region {
    const DEFAULT_RX2_FREQ: u32 = 869_525_000;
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
            0..=7 => Some(MAX_EIRP - (2 * pw)),
            _ => None,
        }
    }
}

impl DynamicChannelRegion for EU868Region {
    const NUM_JOIN_CHANNELS: u8 = 3;

    fn get_rx_datarate(tx_dr: DR, rx1_dr_offset: u8, window: &Window) -> DR {
        match window {
            Window::_1 => {
                let dr = match tx_dr {
                    DR::_0 | DR::_1 | DR::_2 | DR::_3 | DR::_4 | DR::_5 | DR::_6 | DR::_7 => tx_dr,
                    DR::_8 => DR::_1,
                    DR::_9 => DR::_2,
                    DR::_10 => DR::_1,
                    DR::_11 => DR::_2,
                    DR::_12 | DR::_13 | DR::_14 | DR::_15 => DR::_0,
                };
                dr.offset_sub(rx1_dr_offset)
            }
            Window::_2 => DR::_0,
        }
    }

    fn init_channels(channels: &mut ChannelPlan) {
        channels[0] = Some(Channel::new(868_100_000, DR::_0, DR::_5));
        channels[1] = Some(Channel::new(868_300_000, DR::_0, DR::_5));
        channels[2] = Some(Channel::new(868_500_000, DR::_0, DR::_5));
    }
}

use super::{Bandwidth, Datarate, SpreadingFactor};

pub(crate) const DATARATES: [Option<Datarate>; NUM_DATARATES as usize] = [
    // DR0
    Some(Datarate::lora(SpreadingFactor::_12, Bandwidth::_125KHz, 59, 59)),
    // DR1
    Some(Datarate::lora(SpreadingFactor::_11, Bandwidth::_125KHz, 59, 59)),
    // DR2
    Some(Datarate::lora(SpreadingFactor::_10, Bandwidth::_125KHz, 59, 59)),
    // DR3
    Some(Datarate::lora(SpreadingFactor::_9, Bandwidth::_125KHz, 123, 123)),
    // DR4
    Some(Datarate::lora(SpreadingFactor::_8, Bandwidth::_125KHz, 250, 250)),
    // DR5
    Some(Datarate::lora(SpreadingFactor::_7, Bandwidth::_125KHz, 250, 250)),
    // DR6
    Some(Datarate::lora(SpreadingFactor::_7, Bandwidth::_250KHz, 250, 250)),
    // DR7: FSK 50 kbps
    Some(Datarate::fsk(250)),
    // DR8: LR-FHSS CR1/3, 137 kHz BW
    Some(Datarate::lr_fhss(LrFhssCodingRate::_1_3, 58)),
    // DR9: LR-FHSS CR2/3, 137 kHz BW
    Some(Datarate::lr_fhss(LrFhssCodingRate::_2_3, 123)),
    // DR10: LR-FHSS CR1/3, 336 kHz BW
    Some(Datarate::lr_fhss(LrFhssCodingRate::_1_3, 58)),
    // DR11: LR-FHSS CR2/3, 336 kHz BW
    Some(Datarate::lr_fhss(LrFhssCodingRate::_2_3, 123)),
    // DR12..DR14: RFU
    None,
    None,
    None,
];
