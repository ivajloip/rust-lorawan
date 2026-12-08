use super::net::{ExchangeAction, Net, Pkt};
use super::{exhaust_the_default_band, util};

/// An application downlink on FPort 3, as the network sends it in RXC.
fn class_c_downlink() -> Pkt {
    Pkt::app(3, &[1, 2, 3])
}

#[tokio::test]
async fn test_class_c_data_before_rx1() {
    let mut net = util::setup_with_session_class_c().await;
    // A downlink in RXC between the transmission and RX1, then an
    // application downlink in RX1
    let action = ExchangeAction::rx1(Pkt::app(4, &[3, 2, 1])).rxc_after(0, class_c_downlink());
    let r = net.exchange(&[1, 2, 3], 3, true, action).await;
    r.expect_downlink_received();
    // The class C setup consumed FCntUp 0
    assert_eq!(util::uplink_fcnt(r.uplink(0)), 1);
    // Both downlinks reached the application
    let device = net.device();
    let _ = device.take_downlink().unwrap();
    let _ = device.take_downlink().unwrap();
    assert!(device.take_downlink().is_none());
}

#[tokio::test]
async fn test_class_c_data_before_rx2() {
    let mut net = util::setup_with_session_class_c().await;
    // RX1 times out, a downlink in RXC before RX2, then an application
    // downlink in RX2
    let action = ExchangeAction::rx2(Pkt::app(4, &[3, 2, 1])).rxc_after(1, class_c_downlink());
    let r = net.exchange(&[1, 2, 3], 3, true, action).await;
    r.expect_downlink_received();
    assert_eq!(util::uplink_fcnt(r.uplink(0)), 1);
    let device = net.device();
    let _ = device.take_downlink().unwrap();
    let _ = device.take_downlink().unwrap();
    assert!(device.take_downlink().is_none());
}

#[tokio::test]
async fn test_class_c_downlink_during_retransmit_timeout() {
    let mut net = util::setup_with_session_class_c().await;
    // No downlink in RX1 or RX2; class C keeps listening in RXC during the
    // RETRANSMIT_TIMEOUT.
    let action = ExchangeAction::none().rxc_after(2, class_c_downlink());
    let r = net.exchange(&[1, 2, 3], 3, true, action).await;
    // The accepted downlink ends the uplink cycle, as it would in RX1/RX2
    r.expect_downlink_received();
    assert_eq!(r.fcnt_down(), Some(1));
    let downlink = net.device().take_downlink().unwrap();
    assert_eq!(downlink.data, [1, 2, 3]);
    assert_eq!(downlink.fport, 3);
}

#[tokio::test]
async fn test_class_c_downlink_during_confirmed_repetition_wait() {
    let mut net = util::setup_with_session_class_c().await;
    net.device().mac.configuration.nb_trans = 3;
    // No downlink in RX1 or RX2 of the first copy; a downlink in RXC during
    // the RETRANSMIT_TIMEOUT before the second copy ends the retransmission
    // cycle: no second copy is sent.
    let action = ExchangeAction::none().rxc_after(2, class_c_downlink());
    let r = net.exchange(&[1, 2, 3], 3, true, action).await;
    r.expect_downlink_received();
    assert_eq!(r.uplinks().len(), 1);
    let device = net.device();
    let downlink = device.take_downlink().unwrap();
    assert_eq!(downlink.data, [1, 2, 3]);
    assert_eq!(device.get_session().unwrap().fcnt_up, 2);
}

#[tokio::test]
async fn test_class_c_async_down() {
    let mut net = util::setup_with_session_class_c().await;
    let r = net.listen(vec![class_c_downlink()]).await;
    r.expect_downlink_received();
    let _ = net.device().take_downlink().unwrap();
}

/// A confirmed downlink's ACK that no longer fits the band budget stays
/// pending: the listen returns the downlink response.
#[tokio::test]
async fn test_class_c_ack_deferred_by_band_budget() {
    let mut net = util::setup_with_session_class_c_eu868().await;
    exhaust_the_default_band(net.device());
    let r = net.listen(vec![class_c_downlink().confirmed()]).await;
    r.expect_downlink_received();
    let device = net.device();
    assert!(device.mac.has_pending_immediate_ack(), "the ACK must stay pending");
    let downlink = device.take_downlink().unwrap();
    assert_eq!(downlink.data, [1, 2, 3]);
}

/// `listen()` requires the runtime class C flag: the radio is only set up
/// for RXC in class C mode.
#[tokio::test]
async fn test_listen_without_class_c_flag_errors() {
    let (radio, timer, device) = util::setup_with_session();
    let mut net = Net::new(radio, timer, device).await;
    let r = net.listen(vec![class_c_downlink().confirmed()]).await;
    assert!(r.response().is_err(), "listen() requires class C mode (radio in RXC)");
}

/// A confirmed downlink received in RXC must be acknowledged immediately,
/// without waiting for the next periodic uplink
/// (TP_C_EU868_ED_MAC_104_BV_000: "downlinks on RXC just before RX1/RX2").
#[tokio::test]
async fn test_class_c_confirmed_downlink_in_rxc_is_acknowledged() {
    let mut net = util::setup_with_session_class_c().await;
    let action = ExchangeAction::none().rxc_after(0, class_c_downlink().confirmed());
    let r = net.exchange(&[1, 2, 3], 3, false, action).await;

    r.expect_rx_complete();
    assert_eq!(r.uplinks().len(), 2, "confirmed downlink must be acknowledged");

    let mut ack = r.uplink(1).clone();
    let dl = util::decrypt_uplink(&mut ack);
    assert!(dl.fhdr().fctrl().ack(), "ACK bit must be set");
    assert_eq!(dl.f_port(), None, "ACK-only uplink has no FPort");
}

/// A downlink accepted in the RXC gap must still advance FCntUp exactly once
/// before the next application uplink
/// (TP_C_EU868_ED_MAC_104_BV_000: "downlinks on RXC just before RX1/RX2").
#[tokio::test]
async fn test_class_c_rxc_uplink_advances_fcnt() {
    let mut net = util::setup_with_session_class_c().await;
    let action = ExchangeAction::none().rxc_after(0, class_c_downlink());
    let r = net.exchange(&[1, 2, 3], 3, false, action).await;

    r.expect_rx_complete();
    let first_fcnt = util::uplink_fcnt(r.uplink(0));

    let r = net.exchange(&[4, 5, 6], 3, false, ExchangeAction::none()).await;
    r.expect_rx_complete();
    assert_eq!(util::uplink_fcnt(r.uplink(0)), first_fcnt + 1, "next uplink must advance FCntUp");
}

/// An ACK is an uplink, so the device must open RX1/RX2 after sending it.
/// A reply sent in RX1 would otherwise be lost.
#[tokio::test]
async fn test_class_c_ack_opens_rx_windows() {
    let mut net = util::setup_with_session_class_c().await;
    let r = net.listen(vec![class_c_downlink().confirmed()]).await;

    r.expect_downlink_received();
    assert_eq!(r.uplinks().len(), 1, "confirmed downlink must be acknowledged");
    assert!(r.windows() > 0, "ACK must open RX1/RX2");
}

/// A confirmed downlink received in RXC after the session's FCntUp is
/// exhausted must expire the session without transmitting an ACK that
/// reuses 0xFFFF_FFFF.
#[tokio::test]
async fn test_class_c_confirmed_downlink_when_session_expired_does_not_transmit_ack() {
    let mut net = util::setup_with_session_class_c().await;
    net.device().mac.get_session_mut().unwrap().fcnt_up = 0xFFFF_FFFF;

    let r = net.listen(vec![class_c_downlink().confirmed()]).await;
    assert!(matches!(r.response(), Ok(crate::async_device::ListenResponse::SessionExpired)));
    assert!(r.uplinks().is_empty(), "must not transmit an ACK after SessionExpired");
}

/// A Class C downlink shall not carry MAC commands: a frame received in
/// RXC with one is silently discarded and never answered.
#[tokio::test]
async fn test_class_c_mac_command_in_rxc_is_discarded() {
    let mut net = util::setup_with_session_class_c().await;
    // DevStatusReq in the RXC gap before RX1.
    let action = ExchangeAction::none().rxc_after(0, Pkt::mac("06"));
    let r = net.exchange(&[1, 2, 3], 3, false, action).await;
    r.expect_rx_complete();

    let device = net.device();
    let session = device.mac.get_session().unwrap();
    assert!(
        session.uplink.mac_commands().is_empty(),
        "a Class C downlink carrying a MAC command must be silently discarded",
    );
}
