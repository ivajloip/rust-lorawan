use super::*;
use crate::{
    radio::{RxQuality, TxConfig},
    region::{self, DR, EU868},
    test_util::*,
};
use lorawan::maccommands::{UplinkMacCommand, parse_uplink_mac_commands};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

mod timer;
use timer::TestTimer;

mod radio;
use radio::TestRadio;

mod net;
use net::{ExchangeAction, Net, Pkt};

mod util;
pub(crate) use util::{setup, setup_with_session};

#[cfg(feature = "certification")]
mod certification;

mod maccommands;

mod nvm;

#[cfg(feature = "class-c")]
mod class_c;

#[cfg(feature = "multicast")]
mod multicast;

type Device<S = crate::nvm::NoNvm, G = rand_core::OsRng, H = ()> =
    crate::async_device::Device<TestRadio, TestTimer, G, 512, 4, S, H>;

#[derive(Clone)]
pub(crate) struct TestHandler {
    pub battery: u8,
    pub battery_reads: Arc<AtomicUsize>,
    pub reboots: Arc<AtomicUsize>,
}

impl TestHandler {
    pub(crate) fn with_battery(battery: u8) -> Self {
        Self {
            battery,
            battery_reads: Arc::new(AtomicUsize::new(0)),
            reboots: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl Default for TestHandler {
    fn default() -> Self {
        Self::with_battery(255)
    }
}

impl crate::DeviceHandler for TestHandler {
    fn battery_level(&self) -> u8 {
        self.battery_reads.fetch_add(1, Ordering::SeqCst);
        self.battery
    }

    fn reboot(&mut self) {
        self.reboots.fetch_add(1, Ordering::SeqCst);
    }
}

/// The US915 subband (1 to 8) of an uplink sent on a 125 kHz channel.
fn us915_subband(uplink: &Uplink) -> u32 {
    (uplink.tx_config().rf.frequency - 902_300_000) / 200_000 / 8 + 1
}

fn us915_biased_to_subband_2() -> (radio::RadioChannel, timer::TimerChannel, Device) {
    let pending = Arc::new(AtomicUsize::new(0));
    let (radio, mock_radio) = TestRadio::new(pending.clone());
    let (timer, mock_timer) = TestTimer::new(pending);
    let mut us915 = region::US915::default();
    us915.set_join_bias(region::Subband::_2);
    (radio, timer, Device::new(us915.into(), mock_radio, mock_timer, rand_core::OsRng))
}

#[tokio::test]
async fn join_bias_applies_to_every_join_cycle() {
    let (radio, timer, device) = us915_biased_to_subband_2();
    let mut net = Net::new(radio, timer, device).await;

    for _ in 0..3 {
        let r = net.join(ExchangeAction::rx1(Pkt::join_accept())).await;
        r.expect_joined();
        assert_eq!(us915_subband(r.uplink(0)), 2);

        // The first data uplink stays on the subband the join succeeded on.
        let r = net.exchange(&[1], 1, false, ExchangeAction::none()).await;
        r.expect_rx_complete();
        assert_eq!(us915_subband(r.uplink(0)), 2);
    }
}

#[tokio::test]
async fn join_retry_moves_on_from_the_biased_subband() {
    let (radio, timer, device) = us915_biased_to_subband_2();
    let mut net = Net::new(radio, timer, device).await;

    let r = net.join(ExchangeAction::none()).await;
    r.expect_no_join_accept();
    assert_eq!(us915_subband(r.uplink(0)), 2);

    // The immediate retry is refused until the retransmission interval elapses.
    let r = net.join(ExchangeAction::none()).await;
    let remaining = match r.response() {
        Err(crate::async_device::Error::DutyCycleBackoff { remaining_ms }) => *remaining_ms,
        other => panic!("expected the retry interval refusal, got {other:?}"),
    };
    net.timer().advance_ms(remaining as u64 + 1);

    let r = net.join(ExchangeAction::none()).await;
    r.expect_no_join_accept();
    assert_eq!(us915_subband(r.uplink(0)), 3);
}

#[tokio::test]
async fn test_join_rx1() {
    let (radio, timer, device) = setup();
    let mut net = Net::new(radio, timer, device).await;
    let r = net.join(ExchangeAction::rx1(Pkt::join_accept())).await;
    r.expect_joined();
    util::assert_join_request(r.uplink(0));
    assert_eq!(r.windows(), 1);
}

#[tokio::test]
async fn test_join_rx2() {
    let (radio, timer, device) = setup();
    let mut net = Net::new(radio, timer, device).await;
    let r = net.join(ExchangeAction::rx2(Pkt::join_accept())).await;
    r.expect_joined();
    assert_eq!(r.windows(), 2);
}

#[tokio::test]
async fn test_no_join_accept() {
    let (radio, timer, device) = setup();
    let mut net = Net::new(radio, timer, device).await;
    let r = net.join(ExchangeAction::none()).await;
    r.expect_no_join_accept();
    assert_eq!(r.windows(), 2);
}

#[tokio::test]
async fn join_accept_preserves_application_adr_override() {
    let (radio, timer, mut device) = setup();
    device.set_adr(false);
    let mut net = Net::new(radio, timer, device).await;

    let r = net.join(ExchangeAction::rx1(Pkt::join_accept().dl_settings(0x23))).await;
    r.expect_joined();

    assert!(!net.device().get_adr(), "JoinAccept must preserve the application ADR override");
}

#[tokio::test]
async fn join_accept_preserves_application_datarate() {
    let (radio, timer, mut device) = util::session_with_region(EU868::new_eu868().into());
    device.set_adr(false);
    device.set_datarate(DR::_3).unwrap();
    let mut net = Net::new(radio, timer, device).await;

    let r = net.join(ExchangeAction::rx1(Pkt::join_accept())).await;
    r.expect_joined();

    assert_eq!(
        net.device().get_datarate(),
        DR::_3,
        "JoinAccept must preserve the application data rate"
    );
}

#[tokio::test]
async fn join_accept_resets_datarate_after_adr_is_enabled_again() {
    let (radio, timer, mut device) = util::session_with_region(EU868::new_eu868().into());
    device.set_adr(false);
    device.set_datarate(DR::_3).unwrap();
    // The network owns the data rate again, then the application takes ADR
    // off without choosing a data rate.
    device.set_adr(true);
    device.set_adr(false);
    let mut net = Net::new(radio, timer, device).await;

    let r = net.join(ExchangeAction::rx1(Pkt::join_accept())).await;
    r.expect_joined();

    let default_dr = net.device().mac.region.get_default_datarate();
    assert_eq!(net.device().get_datarate(), default_dr);
}

#[tokio::test]
#[cfg(feature = "region-as923-1")]
async fn join_accept_limits_application_datarate_to_default_channels() {
    use crate::radio::ModulationSupport;
    use crate::region::{Configuration, Region};

    // With FSK support the device certifies the AS923 DR0..DR7 set, so
    // DR6 (LoRa) is usable on a channel the network adds.
    let (radio, timer, mut device) = util::session_with_region_and_support(
        Configuration::new(Region::AS923_1),
        ModulationSupport { fsk: true, lr_fhss: false },
    );
    // DR6 is only available on a channel the network added. The AS923 default
    // channels stop at DR5.
    assert_eq!(
        device.mac.region.handle_new_channel(
            2,
            923_600_000,
            Some(lorawan::types::DataRateRange::new_range(DR::_0, DR::_6)),
            ModulationSupport { fsk: true, lr_fhss: false },
        ),
        (true, true)
    );
    device.set_adr(false);
    device.set_datarate(DR::_6).unwrap();
    let mut net = Net::new(radio, timer, device).await;

    // The join drops the added channel.
    let r = net.join(ExchangeAction::rx1(Pkt::join_accept())).await;
    r.expect_joined();

    assert_eq!(net.device().get_datarate(), DR::_5);
}

#[tokio::test]
async fn join_accept_resets_mac_parameters() {
    let (radio, timer, device) = util::session_with_region(EU868::new_eu868().into());
    let mut net = Net::new(radio, timer, device).await;

    let r = net.join(ExchangeAction::rx1(Pkt::join_accept().dl_settings(0x23))).await;
    r.expect_joined();

    // Simulate parameters changed by LinkADRReq, RXParamSetupReq and
    // NewChannelReq after the first join.
    let device = net.device();
    assert_eq!(
        device.mac.region.handle_new_channel(
            3,
            867_100_000,
            Some(lorawan::types::DataRateRange::new_range(DR::_0, DR::_5)),
            crate::radio::ModulationSupport::LORA,
        ),
        (true, true)
    );
    device.mac.configuration.data_rate = DR::_4;
    device.mac.configuration.tx_power = Some(5);
    device.mac.configuration.nb_trans = 7;
    device.mac.configuration.rx2_frequency = Some(869_525_000);
    device.mac.configuration.adr_enabled = false;
    device.mac.configuration.rx1_delay = 7_000;
    device.mac.region.channel_mask_set(
        lorawan::types::ChannelMask::<9>::new(&[0xff, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap(),
    );

    let r = net.join(ExchangeAction::rx1(Pkt::join_accept().dl_settings(0x00))).await;
    r.expect_joined();

    let default_dr = net.device().mac.region.get_default_datarate();
    let config = &net.device().mac.configuration;
    assert_eq!(config.data_rate, default_dr);
    assert_eq!(config.tx_power, None);
    assert_eq!(config.nb_trans, 1);
    assert_eq!(config.rx2_frequency, None);
    assert!(config.adr_enabled);
    assert_eq!(config.rx1_delay, region::constants::RECEIVE_DELAY1);
    assert_eq!(config.rx1_dr_offset, 0);
    assert_eq!(config.rx2_data_rate, Some(DR::_0));
    assert_eq!(net.device().mac.region.channel_mask_get(), Default::default());
}

#[tokio::test]
async fn test_join_accept_dl_settings_applied() {
    let (radio, timer, device) = setup();
    let mut net = Net::new(radio, timer, device).await;
    // JoinAccept with RX1DROffset = 2 and RX2DataRate = DR10 (both valid for US915)
    let r = net.join(ExchangeAction::rx1(Pkt::join_accept().dl_settings(0x2A))).await;
    r.expect_joined();
    assert_eq!(net.device().mac.configuration.rx1_dr_offset, 2);
    assert_eq!(net.device().mac.configuration.rx2_data_rate, Some(DR::_10));
}

#[tokio::test]
async fn test_join_accept_dl_settings_invalid_values_ignored() {
    let (radio, timer, device) = setup();
    let mut net = Net::new(radio, timer, device).await;
    // RX1DROffset = 7 (US915 max is 3) and RX2DataRate = DR7 (RFU in US915)
    let r = net.join(ExchangeAction::rx1(Pkt::join_accept().dl_settings(0x77))).await;
    r.expect_joined();
    // Invalid values are ignored; defaults remain
    assert_eq!(net.device().mac.configuration.rx1_dr_offset, 0);
    assert_eq!(net.device().mac.configuration.rx2_data_rate, None);
}

#[tokio::test]
async fn test_join_accept_bad_mic_changes_nothing() {
    let (radio, timer, device) = setup();
    let rx1_delay_default = device.mac.configuration.rx1_delay;
    let mut net = Net::new(radio, timer, device).await;
    // JoinAccept built with the wrong key; carries RxDelay = 3 and DLSettings = 0x2A
    let accept = Pkt::join_accept().bad_mic().dl_settings(0x2A).rx_delay(3);
    let r = net.join(ExchangeAction::rx1(accept)).await;
    r.expect_no_join_accept();
    assert_eq!(r.windows(), 2);
    // The rejected accept must not have touched the configuration
    let config = &net.device().mac.configuration;
    assert_eq!(config.rx1_delay, rx1_delay_default);
    assert_eq!(config.rx1_dr_offset, 0);
    assert_eq!(config.rx2_data_rate, None);
}

#[tokio::test]
async fn test_unconfirmed_uplink_no_downlink() {
    let (radio, timer, device) = setup_with_session();
    let mut net = Net::new(radio, timer, device).await;
    let r = net.exchange(&[1, 2, 3], 3, false, ExchangeAction::none()).await;
    r.expect_rx_complete();
    // send returns only once both windows have closed
    assert_eq!(r.windows(), 2);
}

/// What the stack does when the radio reports a receive error during RX1:
/// with lora-phy PR 487 that is a downlink whose header CRC failed. Every
/// PhyError from rx_single ends the send, so RX2 never opens.
#[tokio::test]
async fn test_unconfirmed_uplink_phy_error_in_rx1_ends_the_send() {
    let (radio, timer, device) = setup_with_session();
    let mut net = Net::new(radio, timer, device).await;
    let r = net
        .exchange(&[1, 2, 3], 3, false, ExchangeAction::none().phy_error(1, "HeaderError"))
        .await;
    assert!(
        matches!(r.response(), Err(Error::Radio("HeaderError"))),
        "send() after a bad frame in RX1: {:?}",
        r.response()
    );
    // No RX2 window was opened
    assert_eq!(r.windows(), 1);
}

#[tokio::test]
async fn test_unconfirmed_uplink_retransmission() {
    let (radio, timer, mut device) = setup_with_session();
    device.mac.configuration.nb_trans = 2;
    let mut net = Net::new(radio, timer, device).await;

    // Both transmissions: RX1 and RX2 time out
    let r = net.exchange(&[1, 2, 3], 3, false, ExchangeAction::none()).await;
    r.expect_rx_complete();
    assert_eq!(r.uplinks().len(), 2);
    // The retransmission resends the exact same frame (same FCntUp)
    assert_eq!(r.uplink(0).data(), r.uplink(1).data());
    // The FCntUp was consumed only once for the two attempts
    assert_eq!(net.device().get_session().unwrap().fcnt_up, 1);
}

#[tokio::test]
async fn test_unconfirmed_uplink_downlink_stops_retransmission() {
    let (radio, timer, mut device) = setup_with_session();
    device.mac.configuration.nb_trans = 3;
    let mut net = Net::new(radio, timer, device).await;

    // First transmission: RX1 times out, a downlink arrives in RX2
    let r = net.exchange(&[1, 2, 3], 3, false, ExchangeAction::rx2(Pkt::app(4, &[3, 2, 1]))).await;
    r.expect_downlink_received();
    // A single transmission was made
    assert_eq!(r.uplinks().len(), 1);
    assert_eq!(net.device().get_session().unwrap().fcnt_up, 1);
}

#[tokio::test]
async fn test_confirmed_uplink_no_ack_retransmission() {
    let (radio, timer, mut device) = setup_with_session();
    device.mac.configuration.nb_trans = 3;
    let mut net = Net::new(radio, timer, device).await;

    // Three copies, each followed by a RETRANSMIT_TIMEOUT wait
    let r = net.exchange(&[1, 2, 3], 3, true, ExchangeAction::none()).await;
    r.expect_no_ack();
    assert_eq!(r.uplinks().len(), 3);
    assert_eq!(net.device().get_session().unwrap().fcnt_up, 1);
}

#[tokio::test]
async fn test_confirmed_uplink_no_ack() {
    let (radio, timer, device) = setup_with_session();
    let mut net = Net::new(radio, timer, device).await;
    // Both windows time out, then the RETRANSMIT_TIMEOUT runs out
    let r = net.exchange(&[1, 2, 3], 3, true, ExchangeAction::none()).await;
    r.expect_no_ack();
    assert_eq!(r.windows(), 2);
}

#[tokio::test]
async fn test_confirmed_uplink_with_ack_rx1() {
    let (radio, timer, device) = setup_with_session();
    let mut net = Net::new(radio, timer, device).await;
    let r = net.exchange(&[1, 2, 3], 3, true, ExchangeAction::rx1(Pkt::empty().ack())).await;
    r.expect_downlink_received();
    assert_eq!(r.windows(), 1);
}

#[tokio::test]
async fn test_confirmed_uplink_with_ack_rx2() {
    let (radio, timer, device) = setup_with_session();
    let mut net = Net::new(radio, timer, device).await;
    let r = net.exchange(&[1, 2, 3], 3, true, ExchangeAction::rx2(Pkt::empty().ack())).await;
    r.expect_downlink_received();
    assert_eq!(r.windows(), 2);
}

#[tokio::test]
async fn test_link_adr_ans() {
    let (radio, timer, device) = setup_with_session();
    let mut net = Net::new(radio, timer, device).await;

    // Two LinkADRReq (DR0, max power, ChMaskCntl 5 enabling bank 1 then
    // bank 2) piggybacked on an application downlink
    let downlink = Pkt::app(4, &[3, 2, 1]).fopts("03000200500300040050");
    let r = net.exchange(&[1, 2, 3], 3, true, ExchangeAction::rx1(downlink)).await;
    r.expect_downlink_received();

    // The next uplink carries both LinkADRAns
    let r = net.exchange(&[1, 2, 3], 3, true, ExchangeAction::rx1(Pkt::empty().ack())).await;
    r.expect_downlink_received();
    let mut uplink = r.uplink(0).clone();
    let answers: std::vec::Vec<UplinkMacCommand<'_>> =
        parse_uplink_mac_commands(util::decrypt_uplink(&mut uplink).fhdr().f_opts())
            .collect::<Result<_, _>>()
            .unwrap();
    assert_eq!(answers.len(), 2);
    assert!(answers.iter().all(|ans| matches!(ans, UplinkMacCommand::LinkADRAns(_))));
}

#[tokio::test]
async fn invalid_maccommands_in_frmpayload() {
    let (radio, timer, device) = setup_with_session();
    let mut net = Net::new(radio, timer, device).await;
    // A LinkADRReq whose ChMaskCntl (6) is invalid for US915, received in RX2
    let r = net.exchange(&[1, 2, 3], 3, false, ExchangeAction::rx2(Pkt::mac("03c0000000"))).await;
    r.expect_downlink_received();
    // Nothing in downlink as expected
    assert!(net.device().take_downlink().is_none());
}

#[test]
fn set_datarate_requires_adr_disabled() {
    let (_, _, mut device) = util::session_with_region(EU868::new_eu868().into());
    assert_eq!(device.set_datarate(DR::_0), Err(SetDatarateError::AdrEnabled));
}

#[test]
fn set_datarate_rejects_unsupported_datarate() {
    let (_, _, mut device) = util::session_with_region(EU868::new_eu868().into());
    device.set_adr(false);
    // DR12 is RFU in the EU868 table.
    assert_eq!(device.set_datarate(DR::_12), Err(SetDatarateError::UnsupportedDataRate));
}

#[test]
fn set_datarate_rejects_datarate_without_enabled_channel() {
    let (_, _, mut device) = util::session_with_region(EU868::new_eu868().into());
    device.set_adr(false);
    let mut mask = device.mac.region.channel_mask_get();
    for channel in 0..3 {
        mask.set_channel(channel, false);
    }
    device.mac.region.channel_mask_set(mask);
    assert_eq!(device.set_datarate(DR::_0), Err(SetDatarateError::NoEnabledChannel));
}

#[test]
fn set_datarate_accepts_supported_datarate() {
    let (_, _, mut device) = util::session_with_region(EU868::new_eu868().into());
    device.set_adr(false);
    assert_eq!(device.set_datarate(DR::_5), Ok(()));
    assert_eq!(device.get_datarate(), DR::_5);
    // DR6 (LoRa SF7/250k) is defined by the EU868 table, but the test
    // radio is LoRa-only and certifies to the highest set it satisfies
    // (DR0..=DR5), so DR6 is rejected.
    assert_eq!(device.set_datarate(DR::_6), Err(SetDatarateError::UnsupportedDataRate));
    // DR7 (FSK) and DR8 (LR-FHSS) are defined by the EU868 table, but the
    // test radio implements LoRa only, so the MAC rejects them.
    assert_eq!(device.set_datarate(DR::_7), Err(SetDatarateError::UnsupportedDataRate));
    assert_eq!(device.set_datarate(DR::_8), Err(SetDatarateError::UnsupportedDataRate));
    // DR12 is RFU in the EU868 table.
    assert_eq!(device.set_datarate(DR::_12), Err(SetDatarateError::UnsupportedDataRate));
}

/// Leave the default band room for exactly one 16-byte transmission.
fn exhaust_the_default_band(device: &mut Device) {
    let mut rng = rand::rngs::OsRng;
    let (tx_config, _rx) = device.mac.retransmit_config(&mut rng, Some(0));
    let toa_ms = frame_airtime_ms(&tx_config.rf.modulation, 16);
    let band = device.mac.region.duty_cycle_band(tx_config.rf.frequency).unwrap();
    let allowed_ms = 3_600_000 / u32::from(band.regulation);
    device.mac.account_uplink(&tx_config, allowed_ms - toa_ms, Some(0));
}

/// A retry that no longer fits the band budget must not go on air:
/// the cycle ends with the terminal response.
#[tokio::test]
async fn retransmissions_stop_when_the_band_budget_is_exhausted() {
    let (radio, timer, mut device) = util::session_with_region(EU868::new_eu868().into());
    device.mac.configuration.nb_trans = 3;
    exhaust_the_default_band(&mut device);

    let mut net = Net::new(radio, timer, device).await;
    let r = net.exchange(&[1, 2, 3], 3, false, ExchangeAction::none()).await;
    r.expect_rx_complete();
    assert_eq!(r.uplinks().len(), 1, "the band budget must stop the retransmissions");
}

/// A retry of a confirmed frame that no longer fits the band budget
/// ends the cycle with the NoAck.
#[tokio::test]
async fn a_stopped_confirmed_retransmission_reports_no_ack() {
    let (radio, timer, mut device) = util::session_with_region(EU868::new_eu868().into());
    device.mac.configuration.nb_trans = 3;
    exhaust_the_default_band(&mut device);

    let mut net = Net::new(radio, timer, device).await;
    let r = net.exchange(&[1, 2, 3], 3, true, ExchangeAction::none()).await;
    r.expect_no_ack();
    assert_eq!(r.uplinks().len(), 1, "the band budget must stop the retransmissions");
}

/// Frame `0xFFFF_FFFE` is not the final counter value: it must still honor
/// `NbTrans` retransmissions and complete normally before `0xFFFF_FFFF`
/// expires the session.
#[tokio::test]
async fn fcnt_up_penultimate_retransmits_and_does_not_expire() {
    let (radio, timer, mut device) = setup_with_session();
    device.mac.get_session_mut().unwrap().fcnt_up = 0xFFFF_FFFE;
    device.mac.configuration.nb_trans = 2;
    let mut net = Net::new(radio, timer, device).await;

    let r = net.exchange(&[1, 2, 3], 3, false, ExchangeAction::none()).await;
    r.expect_rx_complete();
    assert_eq!(r.uplinks().len(), 2, "FCntUp 0xFFFF_FFFE must still retransmit per NbTrans");

    let r = net.exchange(&[4, 5, 6], 3, false, ExchangeAction::none()).await;
    assert!(
        matches!(r.response(), Ok(SendResponse::SessionExpired)),
        "FCntUp 0xFFFF_FFFF must expire the session, got {:?}",
        r.response()
    );
}

/// A downlink received in RX1 after sending `FCntUp = 0xFFFF_FFFE` must be
/// delivered rather than dropped with `SessionExpired`.
#[tokio::test]
async fn fcnt_up_penultimate_delivers_downlink() {
    let (radio, timer, mut device) = setup_with_session();
    device.mac.get_session_mut().unwrap().fcnt_up = 0xFFFF_FFFE;
    let mut net = Net::new(radio, timer, device).await;

    let r = net.exchange(&[1, 2, 3], 3, false, ExchangeAction::rx1(Pkt::app(4, &[9, 8]))).await;
    r.expect_downlink_received();
    let dl = net.device().take_downlink().expect("downlink on 0xFFFF_FFFE must not be dropped");
    assert_eq!(dl.fport, 4);
    assert_eq!(dl.data.as_slice(), &[9, 8]);
}
