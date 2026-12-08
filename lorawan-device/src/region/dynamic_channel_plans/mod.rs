use super::*;
use core::marker::PhantomData;
use lorawan::types::DataRateRange;

#[cfg(any(
    feature = "region-as923-1",
    feature = "region-as923-2",
    feature = "region-as923-3",
    feature = "region-as923-4"
))]
pub(crate) mod as923;
#[cfg(feature = "region-eu433")]
pub(crate) mod eu433;
#[cfg(feature = "region-eu868")]
pub(crate) mod eu868;
#[cfg(feature = "region-in865")]
pub(crate) mod in865;
#[cfg(feature = "region-ru864")]
pub(crate) mod ru864;

#[cfg(feature = "region-as923-1")]
pub(crate) use as923::AS923_1;
#[cfg(feature = "region-as923-2")]
pub(crate) use as923::AS923_2;
#[cfg(feature = "region-as923-3")]
pub(crate) use as923::AS923_3;
#[cfg(feature = "region-as923-4")]
pub(crate) use as923::AS923_4;
#[cfg(feature = "region-eu433")]
pub(crate) use eu433::EU433;
#[cfg(feature = "region-eu868")]
pub(crate) use eu868::EU868;
#[cfg(feature = "region-in865")]
pub(crate) use in865::IN865;
#[cfg(feature = "region-ru864")]
pub(crate) use ru864::RU864;

#[derive(Clone, Copy)]
pub(crate) struct Channel {
    frequency: u32,
    datarates: DataRateRange,
    dl_frequency: Option<u32>,
}

impl Channel {
    /// Initialize Channel with frequency and supported minimum and maximum data rates
    fn new(f: u32, dr_min: DR, dr_max: DR) -> Self {
        Self::new_with_dr(f, DataRateRange::new_range(dr_min, dr_max))
    }

    fn new_with_dr(f: u32, dr: DataRateRange) -> Self {
        Self { frequency: f, datarates: dr, dl_frequency: None }
    }

    fn supports(&self, dr: DR) -> bool {
        let dr = dr as u8;
        (self.datarates.min_data_rate()..=self.datarates.max_data_rate()).contains(&dr)
    }

    fn rx1_frequency(&self) -> u32 {
        self.dl_frequency.unwrap_or(self.frequency)
    }

    fn ul_frequency(&self) -> u32 {
        self.frequency
    }
}

type ChannelPlan = [Option<Channel>; NUM_CHANNELS_DYNAMIC as usize];

#[derive(Clone)]
pub(crate) struct DynamicChannelPlan<R: DynamicChannelRegion> {
    channels: ChannelPlan,
    channel_mask: ChannelMask<9>,
    data_channel_selector: ChannelSelector,
    join_channel_selector: ChannelSelector,
    /// Selection snapshot, restored on a backoff refusal so no walk step
    /// is consumed.
    selection_snapshot: Option<(ChannelSelector, ChannelSelector)>,
    _dynamic_channel_region: PhantomData<R>,
    frequency_valid: fn(u32) -> bool,
}

impl<R: DynamicChannelRegion> DynamicChannelPlan<R> {
    fn default_channels() -> ChannelPlan {
        let mut channels = [None; NUM_CHANNELS_DYNAMIC as usize];
        R::init_channels(&mut channels);
        channels
    }

    fn new(freq_fn: fn(u32) -> bool) -> Self {
        Self {
            channels: Self::default_channels(),
            channel_mask: Default::default(),
            data_channel_selector: Default::default(),
            join_channel_selector: Default::default(),
            selection_snapshot: None,
            _dynamic_channel_region: Default::default(),
            frequency_valid: freq_fn,
        }
    }

    /// Set or remove a channel and keep its mask bit in sync.
    fn set_channel(&mut self, index: usize, channel: Option<Channel>) {
        self.channels[index] = channel;
        self.channel_mask.set_channel(index, channel.is_some());
    }

    /// Bitmask of enabled channels that support `datarate`.
    fn eligible_data_channels(&self, datarate: DR) -> u128 {
        let mut eligible = 0u128;
        for (index, channel) in self.channels.iter().enumerate() {
            if self.channel_mask.is_enabled(index).unwrap()
                && channel.as_ref().is_some_and(|ch| ch.supports(datarate))
            {
                eligible |= 1u128 << index;
            }
        }
        eligible
    }

    pub fn get_max_payload_length(datarate: DR, repeater_compatible: bool, dwell_time: bool) -> u8 {
        R::get_max_payload_length(datarate, repeater_compatible, dwell_time)
    }

    pub(crate) fn certified_datarates(support: ModulationSupport, rx: bool) -> u16 {
        R::certified_datarates(support, rx)
    }

    pub(crate) fn supported_sets() -> &'static [u16] {
        R::supported_sets()
    }

    pub(crate) fn satisfied_sets(support: ModulationSupport) -> u8 {
        R::satisfied_sets(support)
    }
}

pub(crate) trait DynamicChannelRegion: ChannelRegion {
    const NUM_JOIN_CHANNELS: u8;
    fn init_channels(channels: &mut ChannelPlan);
    fn get_rx_datarate(tx_datarate: DR, rx1_dr_offset: u8, window: &Window) -> DR;

    fn join_datarate() -> DR {
        DR::_0
    }
}

impl<R: DynamicChannelRegion> RegionHandler for DynamicChannelPlan<R> {
    fn reset(&mut self) {
        self.channels = Self::default_channels();
        self.channel_mask = Default::default();
        self.data_channel_selector = Default::default();
        self.join_channel_selector = Default::default();
        self.selection_snapshot = None;
    }

    fn process_join_accept(&mut self, c_f_list: Option<&CfList>) {
        match c_f_list {
            // Type 0
            Some(CfList::DynamicChannel(cf_list)) => {
                // CfList of Type 0 may contain up to 5 frequencies, which define
                // channels J to (J+4). Data rates for these channels is DR0..=DR5
                for (n, freq) in cf_list.iter().enumerate() {
                    let index = R::NUM_JOIN_CHANNELS as usize + n;
                    let value = freq.hz();
                    // unused channels are set to 0
                    let channel = (value != 0).then(|| Channel::new(value, DR::_0, DR::_5));
                    self.set_channel(index, channel);
                }
            }
            // Type 1
            Some(CfList::FixedChannel(_cf_list)) => {
                // TODO: dynamic channel plans have corresponding fixed channel lists,
                // however, this feature is entirely optional
            }
            None => {}
        }
    }

    fn channel_mask_get(&self) -> ChannelMask<9> {
        self.channel_mask.clone()
    }

    fn channel_mask_set(&mut self, channel_mask: ChannelMask<9>) {
        self.channel_mask = channel_mask;
    }

    fn channel_mask_update(
        &self,
        channel_mask: &mut ChannelMask<9>,
        ch_mask_ctl: u8,
        ch_mask: ChannelMask<2>,
    ) -> Option<()> {
        match ch_mask_ctl {
            0 => {
                channel_mask.set_bank(0, ch_mask.get_index(0));
                channel_mask.set_bank(1, ch_mask.get_index(1));
            }
            6 => {
                // All channels on: enable every channel that is currently
                // defined, independently of the ChMask field.
                for (index, channel) in self.channels.iter().enumerate() {
                    channel_mask.set_channel(index, channel.is_some());
                }
            }
            _ => {
                // RFU for dynamic channel plans.
                return None;
            }
        }
        Some(())
    }

    fn channel_mask_validate(&self, channel_mask: &ChannelMask<9>, dr: Option<DR>) -> bool {
        // LinkADRReq can request a data rate this region does not define, but
        // its ChannelMaskACK and DataRateACK fields must be handled separately.
        // ChannelMaskACK must report independently whether the mask enables at
        // least one configured channel, in this case dr is None.
        (0..NUM_CHANNELS_DYNAMIC).any(|i| {
            channel_mask.is_enabled(i as usize).unwrap()
                && self.channels[i as usize]
                    .is_some_and(|channel| dr.is_none_or(|dr| channel.supports(dr)))
        })
    }

    /// Re-enable the default channels. Channels added with
    /// NewChannelReq are kept as they are, as required by the ADR
    /// backoff procedure.
    fn enable_default_channels(&mut self) {
        let default = Self::default_channels();
        for (i, channel) in default.iter().enumerate() {
            if channel.is_some() {
                self.channel_mask.set_channel(i, true);
            }
        }
    }

    fn get_datarate(&self, dr: u8) -> Option<&Datarate> {
        R::datarates().get(dr as usize).and_then(|dr| dr.as_ref())
    }

    fn select_tx_channel<RNG: RngCore>(
        &mut self,
        rng: &mut RNG,
        datarate: DR,
        frame: &Frame,
        band_free: Option<&dyn Fn(&DutyCycleBand) -> bool>,
    ) -> TxChannel {
        match frame {
            Frame::Join => {
                let eligible =
                    (0..R::NUM_JOIN_CHANNELS).fold(0u128, |mask, index| mask | (1u128 << index));
                let index = self
                    .join_channel_selector
                    .select(rng, eligible)
                    .expect("at least one join channel");

                // SAFETY: Join channels SHALL be always present
                let channel = self.channels[index].unwrap();
                TxChannel {
                    datarate: R::datarates()[datarate as usize].unwrap(),
                    dr: datarate,
                    frequency: channel.ul_frequency(),
                    rx1_frequency: channel.rx1_frequency(),
                }
            }
            Frame::Data => {
                let mut eligible = self.eligible_data_channels(datarate);
                if eligible == 0 {
                    // No enabled channel supports this data rate. Fall back to
                    // the power-on channel set.
                    self.enable_default_channels();
                    eligible = self.eligible_data_channels(datarate);
                }
                // Skip channels whose duty-cycle band is exhausted. Keep the
                // original set if every channel is exhausted (the check then
                // reports the wait).
                if let Some(band_free) = band_free {
                    let filtered =
                        self.channels.iter().enumerate().fold(0u128, |mask, (index, channel)| {
                            if eligible & (1u128 << index) != 0
                                && channel.as_ref().is_none_or(|ch| {
                                    self.duty_cycle_band(ch.ul_frequency()).is_none_or(band_free)
                                })
                            {
                                mask | (1u128 << index)
                            } else {
                                mask
                            }
                        });
                    if filtered != 0 {
                        eligible = filtered;
                    }
                }
                let index = self
                    .data_channel_selector
                    .select(rng, eligible)
                    .expect("at least one enabled channel");
                let ch = self.channels[index].unwrap();
                TxChannel {
                    datarate: R::datarates()[datarate as usize].unwrap(),
                    dr: datarate,
                    frequency: ch.ul_frequency(),
                    rx1_frequency: ch.rx1_frequency(),
                }
            }
        }
    }

    fn get_join_datarate(&self) -> DR {
        R::join_datarate()
    }

    fn get_rx2_frequency(&self) -> u32 {
        R::DEFAULT_RX2_FREQ
    }

    fn get_rx_datarate(&self, tx_datarate: DR, rx1_dr_offset: u8, window: &Window) -> DR {
        R::get_rx_datarate(tx_datarate, rx1_dr_offset, window)
    }

    fn check_tx_power(&self, tx_power: u8) -> Option<u8> {
        R::tx_power_adjust(tx_power)
    }

    fn frequency_valid(&self, freq: u32) -> bool {
        (self.frequency_valid)(freq)
    }

    fn duty_cycle_band(&self, freq_hz: u32) -> Option<&DutyCycleBand> {
        R::duty_cycle_bands().iter().find(|band| (band.freq_min..band.freq_max).contains(&freq_hz))
    }

    fn shortest_band_wait(
        &self,
        datarate: DR,
        wait: &dyn Fn(&DutyCycleBand) -> Option<u32>,
    ) -> Option<u32> {
        let eligible = self.eligible_data_channels(datarate);
        self.channels
            .iter()
            .enumerate()
            .filter(|(index, _)| eligible & (1u128 << index) != 0)
            .filter_map(|(_, channel)| channel.as_ref())
            .filter_map(|channel| self.duty_cycle_band(channel.ul_frequency()).and_then(wait))
            .min()
    }

    fn snapshot_selection(&mut self) {
        self.selection_snapshot =
            Some((self.data_channel_selector.clone(), self.join_channel_selector.clone()));
    }

    fn restore_selection(&mut self) {
        if let Some((data, join)) = self.selection_snapshot.take() {
            self.data_channel_selector = data;
            self.join_channel_selector = join;
        }
    }

    fn has_fixed_channel_plan(&self) -> bool {
        false
    }

    /// Update channel's downlink frequency for RX1 slot
    fn channel_dl_update(&mut self, index: u8, freq: u32) -> (bool, bool) {
        let freq_valid = self.frequency_valid(freq);
        // A crafted DlChannelReq can carry any index in 0..=255; reject anything
        // past the channel plan before indexing self.channels (len NUM_CHANNELS_DYNAMIC).
        if index >= NUM_CHANNELS_DYNAMIC {
            return (freq_valid, false);
        }
        if self.channel_mask.is_enabled(index as usize).is_ok()
            && self.channel_mask.is_enabled(index as usize).unwrap()
            && let Some(mut channel) = self.channels[index as usize]
            && channel.frequency != 0
        {
            channel.dl_frequency = if freq == channel.frequency {
                // Reset downlink frequency
                None
            } else {
                // Update downlink frequency
                Some(freq)
            };
            self.channels[index as usize] = Some(channel);
            return (freq_valid, true);
        }
        (freq_valid, false)
    }

    fn handle_new_channel(
        &mut self,
        index: u8,
        freq: u32,
        dr: Option<DataRateRange>,
        support: ModulationSupport,
    ) -> (bool, bool) {
        // Join channels are readonly - these cannot be modified!
        if index < R::NUM_JOIN_CHANNELS {
            return (false, false);
        }
        // A crafted NewChannelReq can carry any index in 0..=255; reject anything
        // past the channel plan before indexing self.channels (len NUM_CHANNELS_DYNAMIC).
        if index >= NUM_CHANNELS_DYNAMIC {
            return (false, false);
        }
        // Disable channel if frequency is 0
        if freq == 0 {
            self.set_channel(index as usize, None);
            return (true, true);
        }
        let freq_valid = self.frequency_valid(freq);

        // Check if DataRateRange is valid and supported
        if let Some(r) = dr {
            // max_data_rate() comes from a received NewChannelReq and can be up to 15
            // (DR15 / RFU). Reject a range reaching past the datarates the device is
            // certified for with this radio.
            let certified = R::certified_datarates(support, false);
            let dr_supported = r.max_data_rate() < NUM_DATARATES
                && (r.min_data_rate()..=r.max_data_rate()).all(|c| certified & (1u16 << c) != 0);

            if freq_valid && dr_supported {
                self.set_channel(index as usize, Some(Channel::new_with_dr(freq, r)));
            }
            return (freq_valid, dr_supported);
        }
        (freq_valid, false)
    }

    fn rx1_dr_offset_validate(&self, value: u8) -> Option<u8> {
        if value <= R::MAX_RX1_DR_OFFSET {
            Some(value)
        } else {
            None
        }
    }
}

#[cfg(all(test, feature = "region-eu868"))]
mod tests {
    use super::*;
    use crate::mac::Frame;
    use crate::region::{Configuration, Region};
    use lorawan::parser::Frequency;
    use rand_core::RngCore;

    // A valid EU868 channel frequency (863..870 MHz), used to reach the indexing paths.
    const VALID_FREQ: u32 = 868_100_000;
    const VALID_INDEX: u8 = 5;

    #[test]
    fn cf_list_enables_channel_mask_bit() {
        let mut config = Configuration::new(Region::EU868);
        let mut mask = config.channel_mask_get();
        mask.set_channel(3, false);
        config.channel_mask_set(mask);

        // CFList type 0: five additional channel frequencies.
        config.process_join_accept(Some(&CfList::DynamicChannel([
            Frequency::from_hz(867_700_000),
            Frequency::from_hz(0),
            Frequency::from_hz(0),
            Frequency::from_hz(0),
            Frequency::from_hz(0),
        ])));

        assert!(config.channel_mask_get().is_enabled(3).unwrap(), "CFList channel must be enabled");
    }

    struct SeqRng(u32);

    impl RngCore for SeqRng {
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
    fn restore_selection_rolls_back_the_channel_walk() {
        let mut config = Configuration::new(Region::EU868);
        let mut rng = ZeroRng;
        config.snapshot_selection();
        let advanced_join =
            config.select_tx_channel(&mut rng, DR::_5, &Frame::Join, None).frequency;
        let advanced_data =
            config.select_tx_channel(&mut rng, DR::_5, &Frame::Data, None).frequency;
        // The refusal rolls the selection back to the snapshot.
        config.restore_selection();
        assert_eq!(
            config.select_tx_channel(&mut rng, DR::_5, &Frame::Join, None).frequency,
            advanced_join
        );
        assert_eq!(
            config.select_tx_channel(&mut rng, DR::_5, &Frame::Data, None).frequency,
            advanced_data
        );
    }

    #[test]
    fn reset_removes_channels_added_after_join() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        assert_eq!(
            config.handle_new_channel(3, 867_100_000, dr, ModulationSupport::LORA),
            (true, true)
        );

        config.reset();

        let crate::region::State::EU868(plan) = &config.state else {
            panic!("expected EU868 configuration");
        };
        assert!(plan.channels[3].is_none(), "channel added after join must be removed");
        assert!(plan.channels[0].is_some(), "default channels must remain");
    }

    #[test]
    fn disabling_channel_keeps_coverage_for_enabled_channels() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        assert_eq!(
            config.handle_new_channel(3, 867_100_000, dr, ModulationSupport::LORA),
            (true, true)
        );
        assert_eq!(
            config.handle_new_channel(4, 867_300_000, dr, ModulationSupport::LORA),
            (true, true)
        );

        let mut rng = ZeroRng;
        let (tx, _) = config.create_tx_config(&mut rng, DR::_5, &Frame::Data, None);
        assert_eq!(tx.rf.frequency, 868_100_000);
        let (tx, _) = config.create_tx_config(&mut rng, DR::_5, &Frame::Data, None);
        assert_eq!(tx.rf.frequency, 868_300_000);

        // A NewChannelReq with frequency 0 disables the channel.
        assert_eq!(config.handle_new_channel(3, 0, None, ModulationSupport::LORA), (true, true));

        // Disabling a channel must not reset coverage of the remaining channels.
        let (tx, _) = config.create_tx_config(&mut rng, DR::_5, &Frame::Data, None);
        assert_eq!(tx.rf.frequency, 868_500_000, "disabling a channel must not reset coverage");
        let (tx, _) = config.create_tx_config(&mut rng, DR::_5, &Frame::Data, None);
        assert_eq!(tx.rf.frequency, 867_300_000);
    }

    #[test]
    fn disabling_last_unused_channel_restarts_remaining_coverage() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        assert_eq!(
            config.handle_new_channel(3, 867_100_000, dr, ModulationSupport::LORA),
            (true, true)
        );

        let mut rng = ZeroRng;
        for freq in [868_100_000, 868_300_000, 868_500_000] {
            let (tx, _) = config.create_tx_config(&mut rng, DR::_5, &Frame::Data, None);
            assert_eq!(tx.rf.frequency, freq);
        }

        // Disable the only channel that has not been used yet.
        assert_eq!(config.handle_new_channel(3, 0, None, ModulationSupport::LORA), (true, true));

        // Every remaining channel is already used, so the reduced set wraps
        // and starts a new cycle at channel 0.
        let (tx, _) = config.create_tx_config(&mut rng, DR::_5, &Frame::Data, None);
        assert_eq!(tx.rf.frequency, 868_100_000);
    }

    #[test]
    fn data_frames_cover_enabled_channels_before_reuse() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        for (offset, freq) in
            [867_100_000, 867_300_000, 867_500_000, 867_700_000].into_iter().enumerate()
        {
            let index = 3 + offset as u8;
            assert_eq!(
                config.handle_new_channel(index, freq, dr, ModulationSupport::LORA),
                (true, true)
            );
        }

        let mut rng = SeqRng(0);
        let mut seen = [false; 7];
        for packet in 0..7 {
            let (tx, _) = config.create_tx_config(&mut rng, DR::_5, &Frame::Data, None);
            let index = match tx.rf.frequency {
                868_100_000 => 0,
                868_300_000 => 1,
                868_500_000 => 2,
                867_100_000 => 3,
                867_300_000 => 4,
                867_500_000 => 5,
                867_700_000 => 6,
                freq => panic!("unexpected frequency {freq}"),
            };
            assert!(
                !seen[index],
                "all enabled channels must be used before reuse (packet {packet})"
            );
            seen[index] = true;
        }
        assert!(seen.iter().all(|&used| used));
    }

    /// LCTT TP_A_EU868_ED_MAC_104_BV_006, "Checking channel usage 12 to 15":
    /// a channel whose DrRange excludes the current DR must not be selected.
    #[test]
    fn data_rate_restricted_channel_is_not_selected() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_5, DR::_5));
        assert_eq!(
            config.handle_new_channel(3, 867_100_000, dr, ModulationSupport::LORA),
            (true, true)
        );

        // Force the first channel selection to channel 3.
        let mut rng = SeqRng(3);
        let (tx, _) = config.create_tx_config(&mut rng, DR::_2, &Frame::Data, None);
        assert_ne!(tx.rf.frequency, 867_100_000, "channel 3 only supports DR5");
    }

    #[test]
    fn channels_in_an_exhausted_band_are_skipped() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        // A channel in band K (863-865 MHz), away from the defaults in band M.
        assert_eq!(
            config.handle_new_channel(3, 864_500_000, dr, ModulationSupport::LORA),
            (true, true)
        );

        // Band M (868.0-868.6 MHz) is exhausted.
        let band_free = |band: &DutyCycleBand| band.freq_min != 868_000_000;
        let mut rng = ZeroRng;
        let (tx, _) = config.create_tx_config(&mut rng, DR::_5, &Frame::Data, Some(&band_free));

        // Selection skipped the exhausted band and landed on band K.
        assert_eq!(tx.rf.frequency, 864_500_000);
    }

    #[test]
    fn selection_keeps_the_original_set_when_all_bands_are_exhausted() {
        let mut config = Configuration::new(Region::EU868);

        // Every band is exhausted.
        let band_free = |_: &DutyCycleBand| false;
        let mut rng = ZeroRng;
        let (tx, _) = config.create_tx_config(&mut rng, DR::_5, &Frame::Data, Some(&band_free));

        // Selection fell back to the original set instead of failing.
        assert!(
            matches!(tx.rf.frequency, 868_100_000 | 868_300_000 | 868_500_000),
            "unexpected channel {} Hz",
            tx.rf.frequency
        );
    }

    #[test]
    fn fallback_to_default_channels_when_none_support_datarate() {
        let mut config = Configuration::new(Region::EU868);

        // Disable every default channel (0, 1 and 2).
        let mut mask = config.channel_mask_get();
        mask.set_channel(0, false);
        mask.set_channel(1, false);
        mask.set_channel(2, false);
        config.channel_mask_set(mask);

        let mut rng = SeqRng(0);
        let (tx, _) = config.create_tx_config(&mut rng, DR::_0, &Frame::Data, None);

        // Selection fell back to the power-on channels instead of panicking.
        assert!(
            matches!(tx.rf.frequency, 868_100_000 | 868_300_000 | 868_500_000),
            "unexpected channel {} Hz",
            tx.rf.frequency
        );
    }

    // NewChannelReq carries a raw u8 channel index. Indices beyond the channel plan
    // (NUM_CHANNELS_DYNAMIC) must be rejected, not used to index self.channels.
    #[test]
    fn new_channel_index_out_of_range_is_rejected() {
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        for index in NUM_CHANNELS_DYNAMIC..=u8::MAX {
            let mut config = Configuration::new(Region::EU868);
            // create path (freq != 0) must not panic and must NAK
            assert_eq!(
                config.handle_new_channel(index, VALID_FREQ, dr, ModulationSupport::LORA),
                (false, false)
            );
            // disable path (freq == 0) must not panic and must NAK
            assert_eq!(
                config.handle_new_channel(index, 0, dr, ModulationSupport::LORA),
                (false, false)
            );
        }
    }

    // DlChannelReq shares the same raw u8 index; an out-of-range index must not
    // index self.channels either.
    #[test]
    fn channel_dl_update_index_out_of_range_is_rejected() {
        for index in NUM_CHANNELS_DYNAMIC..=u8::MAX {
            let mut config = Configuration::new(Region::EU868);
            // frequency-valid flag may be true, but the update flag must be false
            let (_freq_ack, updated) = config.channel_dl_update(index, VALID_FREQ);
            assert!(!updated);
        }
    }

    // In-range indices past the join channels still work as before.
    #[test]
    fn new_channel_in_range_index_is_accepted() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        let index = NUM_CHANNELS_DYNAMIC - 1;
        assert_eq!(
            config.handle_new_channel(index, VALID_FREQ, dr, ModulationSupport::LORA),
            (true, true)
        );
    }

    // NewChannelReq encodes the DR range in one byte; the high nibble (max DR) can be
    // up to 15, but datarates() only has NUM_DATARATES entries. A range reaching 15
    // must be NAK'd, not used to index datarates().
    #[test]
    fn new_channel_out_of_range_data_rate_is_rejected() {
        // 0xFF => min DR 15, max DR 15. DataRateRange::new accepts it (max >= min), and
        // the range 15..=15 indexes datarates()[15] directly, past its length.
        let dr = Some(DataRateRange::new_from_raw(0xFF));
        let mut config = Configuration::new(Region::EU868);
        // Must not panic; frequency is valid but the DR range is not supported.
        assert_eq!(
            config.handle_new_channel(VALID_INDEX, VALID_FREQ, dr, ModulationSupport::LORA),
            (true, false)
        );
    }

    // DR6 and DR7 are only usable when the radio also does FSK: a range
    // reaching them is NAK'd on a LoRa-only radio.
    #[test]
    fn new_channel_data_rate_range_follows_the_radio_modulation_support() {
        let fsk = ModulationSupport { fsk: true, lr_fhss: false };
        for max in [DR::_6, DR::_7] {
            let dr = Some(DataRateRange::new_range(DR::_0, max));
            let mut config = Configuration::new(Region::EU868);
            assert_eq!(
                config.handle_new_channel(VALID_INDEX, VALID_FREQ, dr, ModulationSupport::LORA),
                (true, false)
            );
            assert_eq!(config.handle_new_channel(VALID_INDEX, VALID_FREQ, dr, fsk), (true, true));
        }
        // LR-FHSS datarates need the radio to do LR-FHSS as well.
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_11));
        let mut config = Configuration::new(Region::EU868);
        assert_eq!(config.handle_new_channel(VALID_INDEX, VALID_FREQ, dr, fsk), (true, false));
    }

    // A supported DR range is still accepted and creates the channel.
    #[test]
    fn new_channel_in_range_data_rate_is_accepted() {
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        let mut config = Configuration::new(Region::EU868);
        assert_eq!(
            config.handle_new_channel(VALID_INDEX, VALID_FREQ, dr, ModulationSupport::LORA),
            (true, true)
        );
    }

    // The region's default channels come back without changing a
    // dynamically configured channel.
    #[test]
    fn enable_default_channels_keeps_dynamic_channel_configuration() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        assert_eq!(
            config.handle_new_channel(VALID_INDEX, VALID_FREQ, dr, ModulationSupport::LORA),
            (true, true)
        );

        let before = match &config.state {
            crate::region::State::EU868(plan) => {
                let channel = plan.channels[VALID_INDEX as usize].unwrap();
                (channel.frequency, channel.datarates, channel.dl_frequency)
            }
            _ => unreachable!(),
        };
        assert!(config.channel_mask_get().is_enabled(VALID_INDEX as usize).unwrap());

        let mut mask = config.channel_mask_get();
        mask.set_channel(0, false);
        mask.set_channel(1, false);
        config.channel_mask_set(mask);

        config.enable_default_channels();

        let after = match &config.state {
            crate::region::State::EU868(plan) => {
                let channel = plan.channels[VALID_INDEX as usize].unwrap();
                (channel.frequency, channel.datarates, channel.dl_frequency)
            }
            _ => unreachable!(),
        };
        assert_eq!(after, before);
        let mask = config.channel_mask_get();
        assert!(mask.is_enabled(0).unwrap());
        assert!(mask.is_enabled(1).unwrap());
        assert!(mask.is_enabled(VALID_INDEX as usize).unwrap());
    }

    // The region's default channels come back; a channel added with
    // NewChannelReq is not a default and stays off.
    #[test]
    fn enable_default_channels_reenables_defaults() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        assert_eq!(
            config.handle_new_channel(VALID_INDEX, VALID_FREQ, dr, ModulationSupport::LORA),
            (true, true)
        );
        let mut mask = config.channel_mask_get();
        mask.set_channel(0, false);
        mask.set_channel(1, false);
        mask.set_channel(VALID_INDEX as usize, false);
        config.channel_mask_set(mask);

        config.enable_default_channels();

        let mask = config.channel_mask_get();
        assert!(mask.is_enabled(0).unwrap());
        assert!(mask.is_enabled(1).unwrap());
        assert!(!mask.is_enabled(VALID_INDEX as usize).unwrap());
    }

    #[test]
    fn chmaskcntl6_enables_only_defined_channels() {
        let mut config = Configuration::new(Region::EU868);
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        assert_eq!(
            config.handle_new_channel(3, 867_100_000, dr, ModulationSupport::LORA),
            (true, true)
        );

        let mut mask = ChannelMask::<9>::default();
        let ch_mask = ChannelMask::<2>::new(&[0x00, 0x00]).unwrap();
        assert!(config.channel_mask_update(&mut mask, 6, ch_mask).is_some());

        for channel in 0..4 {
            assert!(mask.is_enabled(channel).unwrap(), "defined channel {channel} must be enabled");
        }
        assert!(!mask.is_enabled(4).unwrap(), "ChMaskCntl 6 must enable only defined channels");
    }

    #[test]
    fn chmaskcntl_accepts_only_0_and_6() {
        let config = Configuration::new(Region::EU868);
        let ch_mask = ChannelMask::<2>::new(&[0xFF, 0xFF]).unwrap();
        let mut mask = ChannelMask::<9>::default();

        assert!(config.channel_mask_update(&mut mask, 0, ch_mask.clone()).is_some());
        assert!(config.channel_mask_update(&mut mask, 6, ch_mask.clone()).is_some());

        for ctl in 1..=5 {
            assert!(
                config.channel_mask_update(&mut mask, ctl, ch_mask.clone()).is_none(),
                "ChMaskCntl {ctl} must be rejected"
            );
        }
        for ctl in 7..=u8::MAX {
            assert!(
                config.channel_mask_update(&mut mask, ctl, ch_mask.clone()).is_none(),
                "ChMaskCntl {ctl} must be rejected"
            );
        }
    }
}

#[cfg(all(test, feature = "region-ru864"))]
mod tests_ru864 {
    use super::*;
    use crate::mac::Frame;
    use crate::region::{Configuration, Region};
    use lorawan::parser::Frequency;

    // RU864 has two join channels, fewer than the other dynamic regions.
    #[test]
    fn join_uses_only_default_channels() {
        let mut config = Configuration::new(Region::RU864);
        let (mut low, mut high) = (false, false);
        for _ in 0..200 {
            let (tx, _) =
                config.create_tx_config(&mut rand::rngs::OsRng, DR::_0, &Frame::Join, None);
            match tx.rf.frequency {
                868_900_000 => low = true,
                869_100_000 => high = true,
                f => panic!("join on {f} Hz"),
            }
        }
        assert!(low && high);
    }

    // CFList type 0 channels follow the two default channels, at indices 2..=6.
    #[test]
    fn cf_list_adds_channels_after_defaults() {
        let mut config = Configuration::new(Region::RU864);
        let cf_list = [864_100_000, 864_300_000, 864_500_000, 864_700_000, 864_900_000];
        config.process_join_accept(Some(&CfList::DynamicChannel(cf_list.map(Frequency::from_hz))));
        let mut expected = vec![868_900_000, 869_100_000];
        expected.extend_from_slice(&cf_list);
        let mut seen = [false; 7];
        for _ in 0..500 {
            let (tx, _) =
                config.create_tx_config(&mut rand::rngs::OsRng, DR::_5, &Frame::Data, None);
            let n = expected.iter().position(|&f| f == tx.rf.frequency);
            seen[n.unwrap_or_else(|| panic!("uplink on {} Hz", tx.rf.frequency))] = true;
        }
        assert_eq!(seen, [true; 7]);
    }
}
