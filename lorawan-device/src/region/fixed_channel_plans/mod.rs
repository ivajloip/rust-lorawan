use super::*;
use core::marker::PhantomData;
use lorawan::maccommands::ChannelMask;

mod join_channels;
use join_channels::JoinChannels;

/// Whether the given datarate uses the wideband (64..71) channel set of the
/// fixed channel plans: the 500 kHz LoRa datarates and LR-FHSS, which hops
/// the whole TX band.
pub(crate) fn is_wideband(datarate: &Datarate) -> bool {
    match datarate.modulation {
        Modulation::LoRa(BaseBandModulationParams { bw, .. }) => {
            matches!(bw, Bandwidth::_500KHz)
        }
        Modulation::Fsk => false,
        Modulation::LrFhss(_) => true,
    }
}

#[cfg(feature = "region-au915")]
pub(crate) mod au915;
#[cfg(feature = "region-us915")]
pub(crate) mod us915;

#[cfg(feature = "region-au915")]
pub use au915::AU915;
#[cfg(feature = "region-us915")]
pub use us915::US915;

/// Subband definitions used to bias the join process for regions with fixed channel plans (ie: [`US915`], [`AU915`]).
///
/// Each Subband holds 8 channels. eg: subband 1 contains: channels 0-7, subband 2: channels 8-15, etc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[repr(usize)]
pub enum Subband {
    _1 = 1,
    _2 = 2,
    _3 = 3,
    _4 = 4,
    _5 = 5,
    _6 = 6,
    _7 = 7,
    _8 = 8,
}

impl From<Subband> for usize {
    fn from(value: Subband) -> Self {
        value as usize
    }
}

#[derive(Clone)]
pub(crate) struct FixedChannelPlan<F: FixedChannelRegion> {
    channel_mask: ChannelMask<9>,
    data_channel_selector: ChannelSelector,
    _fixed_channel_region: PhantomData<F>,
    join_channels: JoinChannels,
    /// Selection snapshot, restored on a backoff refusal so no walk step
    /// is consumed.
    join_snapshot: Option<JoinChannels>,

    frequency_valid: fn(u32) -> bool,
}

impl<F: FixedChannelRegion> FixedChannelPlan<F> {
    pub fn new(freq_fn: fn(u32) -> bool) -> Self {
        Self {
            channel_mask: Default::default(),
            data_channel_selector: Default::default(),
            _fixed_channel_region: Default::default(),
            join_channels: Default::default(),
            join_snapshot: None,
            frequency_valid: freq_fn,
        }
    }

    pub fn set_125k_channels(
        &self,
        channel_mask: &mut ChannelMask<9>,
        enabled: bool,
        extra_mask: ChannelMask<2>,
    ) {
        let mask = if enabled {
            0xFF
        } else {
            0x00
        };
        channel_mask.set_bank(0, mask);
        channel_mask.set_bank(1, mask);
        channel_mask.set_bank(2, mask);
        channel_mask.set_bank(3, mask);
        channel_mask.set_bank(4, mask);
        channel_mask.set_bank(5, mask);
        channel_mask.set_bank(6, mask);
        channel_mask.set_bank(7, mask);

        channel_mask.set_bank(8, extra_mask.get_index(0));
        // Bank 9 is not (yet) used for frequencies
        // channel_mask.set_bank(9, extra_mask.get_index(1));
    }

    #[allow(unused)]
    pub fn get_max_payload_length(datarate: DR, repeater_compatible: bool, dwell_time: bool) -> u8 {
        F::get_max_payload_length(datarate, repeater_compatible, dwell_time)
    }
}

pub(crate) trait FixedChannelRegion: ChannelRegion {
    fn uplink_channels() -> &'static [u32; 72];
    fn downlink_channels() -> &'static [u32; 8];
    fn get_rx_datarate(tx_dr: DR, rx1_dr_offset: u8, window: &Window) -> DR;
}

impl<F: FixedChannelRegion> RegionHandler for FixedChannelPlan<F> {
    fn reset(&mut self) {
        self.channel_mask = Default::default();
        self.data_channel_selector = Default::default();
        self.join_snapshot = None;
    }

    fn start_join_cycle(&mut self) {
        self.join_channels.start_join_cycle();
    }

    fn process_join_accept(&mut self, c_f_list: Option<&CfList>) {
        if let Some(CfList::FixedChannel(channel_mask)) = c_f_list {
            self.channel_mask_set(channel_mask.clone());
        }
    }

    fn channel_mask_get(&self) -> ChannelMask<9> {
        self.channel_mask.clone()
    }

    fn channel_mask_set(&mut self, channel_mask: ChannelMask<9>) {
        self.join_channels.reset();
        self.channel_mask = channel_mask;
    }

    fn channel_mask_update(
        &self,
        channel_mask: &mut ChannelMask<9>,
        ch_mask_ctl: u8,
        ch_mask: ChannelMask<2>,
    ) -> Option<()> {
        match ch_mask_ctl {
            0..=4 => {
                let base_index = ch_mask_ctl as usize * 2;
                channel_mask.set_bank(base_index, ch_mask.get_index(0));
                channel_mask.set_bank(base_index + 1, ch_mask.get_index(1));
            }
            5 => {
                // Each of the 8 LSBs controls a bank of 8 125 kHz channels plus the
                // paired 500 kHz channel: bit i -> channels [8i, 8i+7] and 64+i.
                // The 8 MSBs are RFU. (RP002 2.5.5, Table 19)
                let blocks = ch_mask.get_index(0);
                for i in 0..8 {
                    let bank = if blocks & (1 << i) != 0 {
                        0xFF
                    } else {
                        0x00
                    };
                    channel_mask.set_bank(i, bank);
                }
                channel_mask.set_bank(8, blocks);
            }
            6 => {
                self.set_125k_channels(channel_mask, true, ch_mask);
            }
            7 => {
                self.set_125k_channels(channel_mask, false, ch_mask);
            }
            _ => {
                // RFU
                return None;
            }
        }
        Some(())
    }

    fn channel_mask_validate(&self, channel_mask: &ChannelMask<9>, dr: Option<DR>) -> bool {
        // Fixed plans need the data rate to know which 125/500 kHz channel
        // set the mask refers to, so `None` cannot validate the mask alone.
        if let Some(dr) = dr
            && let Some(dr) = &F::datarates()[dr as usize]
        {
            return if is_wideband(dr) {
                (64..=71).any(|i| channel_mask.is_enabled(i).unwrap())
            } else {
                // Check that at least two channels are enabled
                (0..64).filter(|&i| channel_mask.is_enabled(i).unwrap()).take(2).count() == 2
            };
        }
        false
    }

    /// Enable the default channels. NewChannelReq is not supported,
    /// so there is no need to handle it.
    fn enable_default_channels(&mut self) {
        self.channel_mask = ChannelMask::default();
    }

    fn get_datarate(&self, dr: u8) -> Option<&Datarate> {
        F::datarates().get(dr as usize).and_then(|dr| dr.as_ref())
    }

    fn select_tx_channel<RNG: RngCore>(
        &mut self,
        rng: &mut RNG,
        datarate: DR,
        frame: &Frame,
        _band_free: Option<&dyn Fn(&DutyCycleBand) -> bool>,
    ) -> TxChannel {
        let (dr, channel) = match frame {
            Frame::Join => {
                let channel = self.join_channels.get_next_channel(rng);
                let dr = if channel < 64 {
                    DR::_0
                } else {
                    DR::_4
                };
                (dr, channel)
            }
            Frame::Data => {
                // The join bias gets reset after receiving CFList in Join Frame
                // or ChannelMask in the LinkADRReq in Data Frame.
                // If it has not been reset yet, we continue to use the bias for the data frames.
                // We hope to acquire ChannelMask via LinkADRReq.
                if self.join_channels.has_bias_and_not_exhausted() {
                    let channel = self.join_channels.get_next_channel(rng);
                    let dr = if channel < 64 {
                        DR::_0
                    } else {
                        DR::_4
                    };
                    (dr, channel)
                // Alternatively, we will ask JoinChannel logic to determine a channel from the
                // subband that  the join succeeded on.
                } else if let Some(channel) = self.join_channels.first_data_channel(rng) {
                    (datarate, channel)
                } else {
                    // For the data frame, the datarate impacts which channel sets we can choose
                    // from. If the datarate uses the wideband channel set,
                    // we must use channels 64..=71. Else, we must use 0-63
                    let wideband = is_wideband(F::datarates()[datarate as usize].as_ref().unwrap());
                    let (start, end) = if wideband {
                        (64, 72)
                    } else {
                        (0, 64)
                    };
                    let eligible = (start..end)
                        .filter(|&channel| self.channel_mask.is_enabled(channel).unwrap())
                        .fold(0u128, |mask, channel| mask | (1u128 << channel));
                    let eligible = if eligible == 0 {
                        // No enabled channel supports this data rate. Fall back
                        // to the power-on channel set.
                        self.enable_default_channels();
                        (start..end)
                            .filter(|&channel| self.channel_mask.is_enabled(channel).unwrap())
                            .fold(0u128, |mask, channel| mask | (1u128 << channel))
                    } else {
                        eligible
                    };
                    let channel = self
                        .data_channel_selector
                        .select(rng, eligible)
                        .expect("at least one enabled channel for the data rate")
                        as u8;
                    (datarate, channel)
                }
            }
        };
        TxChannel {
            datarate: F::datarates()[dr as usize].unwrap(),
            dr,
            frequency: F::uplink_channels()[channel as usize],
            rx1_frequency: F::downlink_channels()[(channel % 8) as usize],
        }
    }

    fn get_rx2_frequency(&self) -> u32 {
        F::DEFAULT_RX2_FREQ
    }

    fn get_rx_datarate(&self, tx_dr: DR, rx1_dr_offset: u8, window: &Window) -> DR {
        F::get_rx_datarate(tx_dr, rx1_dr_offset, window)
    }

    fn check_tx_power(&self, tx_power: u8) -> Option<u8> {
        F::tx_power_adjust(tx_power)
    }

    fn frequency_valid(&self, freq: u32) -> bool {
        (self.frequency_valid)(freq)
    }

    fn duty_cycle_band(&self, _freq_hz: u32) -> Option<&DutyCycleBand> {
        None
    }

    fn shortest_band_wait(
        &self,
        _datarate: DR,
        _wait: &dyn Fn(&DutyCycleBand) -> Option<u32>,
    ) -> Option<u32> {
        None
    }

    fn snapshot_selection(&mut self) {
        self.join_snapshot = Some(self.join_channels.clone());
    }

    fn restore_selection(&mut self) {
        if let Some(join_channels) = self.join_snapshot.take() {
            self.join_channels = join_channels;
        }
    }

    fn has_fixed_channel_plan(&self) -> bool {
        true
    }

    fn channel_dl_update(&mut self, _: u8, _: u32) -> (bool, bool) {
        unreachable!()
    }

    fn handle_new_channel(
        &mut self,
        _: u8,
        _: u32,
        _: Option<DataRateRange>,
        _: ModulationSupport,
    ) -> (bool, bool) {
        unreachable!()
    }

    fn rx1_dr_offset_validate(&self, value: u8) -> Option<u8> {
        if value <= F::MAX_RX1_DR_OFFSET {
            Some(value)
        } else {
            None
        }
    }
}

#[cfg(all(test, feature = "region-us915"))]
mod tests {
    use super::*;
    use crate::mac::Frame;
    use crate::region::{Configuration, Region};
    use rand_core::RngCore;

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
    fn restore_selection_rolls_back_the_channel_walk() {
        let mut config = Configuration::new(Region::US915);
        let mut rng = ZeroRng;
        config.snapshot_selection();
        let advanced = config.select_tx_channel(&mut rng, DR::_0, &Frame::Join, None).frequency;
        // The refusal rolls the selection back to the snapshot.
        config.restore_selection();
        assert_eq!(
            config.select_tx_channel(&mut rng, DR::_0, &Frame::Join, None).frequency,
            advanced
        );
    }
}
