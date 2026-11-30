/// IN865 region support (865..867 MHz)
///
/// IN865-867 end-devices SHALL support one of the two following data rate options:
/// 1. DR0 to DR5 (minimum set supported for certification)
/// 2. DR0 to DR5 and DR7
///
/// Current status: DR0..DR5 is supported
use super::*;

const MAX_EIRP: u8 = 30;

pub(crate) type IN865 = DynamicChannelPlan<IN865Region>;

#[derive(Default, Clone)]
pub struct IN865Region;

fn in865_freq_check(f: u32) -> bool {
    (865_000_000..=867_000_000).contains(&f)
}

impl<R: DynamicChannelRegion> DynamicChannelPlan<R> {
    pub fn new_in865() -> Self {
        Self::new(in865_freq_check)
    }
}

/// IN865 data rate options (RP002-1.0.3):
/// - DR0-DR5 (minimum)
/// - DR0-DR7, where DR6 is RFU
pub(crate) const SUPPORTED_SETS: [u16; 2] = [0x003F, 0x00BF];

impl ChannelRegion for IN865Region {
    const DEFAULT_RX2_FREQ: u32 = 866_550_000;
    const MAX_RX1_DR_OFFSET: u8 = 7;

    fn datarates() -> &'static [Option<Datarate>; NUM_DATARATES as usize] {
        &DATARATES
    }

    fn supported_sets() -> &'static [u16] {
        &SUPPORTED_SETS
    }

    fn tx_power_adjust(pw: u8) -> Option<u8> {
        match pw {
            0..=10 => Some(MAX_EIRP - (2 * pw)),
            _ => None,
        }
    }
}

impl DynamicChannelRegion for IN865Region {
    const NUM_JOIN_CHANNELS: u8 = 3;

    fn get_rx_datarate(tx_dr: DR, rx1_dr_offset: u8, window: &Window) -> DR {
        match window {
            Window::_1 => match tx_dr {
                DR::_0 | DR::_1 | DR::_2 | DR::_3 | DR::_4 | DR::_5 | DR::_7 => {
                    if rx1_dr_offset < 6 {
                        tx_dr.offset_sub(rx1_dr_offset)
                    } else {
                        match tx_dr {
                            // DR5 and DR7 are special cases
                            DR::_5 => {
                                if rx1_dr_offset == 6 {
                                    DR::_5
                                } else {
                                    DR::_7
                                }
                            }
                            DR::_7 => DR::_7,
                            _ => u8::into(core::cmp::min(
                                tx_dr as u8 + rx1_dr_offset - 5,
                                DR::_7 as u8,
                            )),
                        }
                    }
                }
                DR::_6
                | DR::_8
                | DR::_9
                | DR::_10
                | DR::_11
                | DR::_12
                | DR::_13
                | DR::_14
                | DR::_15 => DR::_0,
            },
            Window::_2 => DR::_2,
        }
    }

    fn init_channels(channels: &mut ChannelPlan) {
        channels[0] = Some(Channel::new(865_062_500, DR::_0, DR::_5));
        channels[1] = Some(Channel::new(865_402_500, DR::_0, DR::_5));
        channels[2] = Some(Channel::new(865_985_000, DR::_0, DR::_5));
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
    // DR6: RFU
    None,
    // TODO: DR7: FSK: 50 kbps
    None,
    // DR8..DR14: RFU
    None,
    None,
    None,
    None,
    None,
    None,
    None,
];
