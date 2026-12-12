use super::*;
use crate::async_device::{McAddr, McGroup};
use core::num::NonZeroU8;
use lorawan::creator::{DataFrame, Payload};
use lorawan::default_crypto::{DefaultCrypto, DefaultNetworkCrypto};
use lorawan::keys::{McAppSKey, McKEKey, McKey, McNetSKey};
use lorawan::multicast::Session;
use lorawan::multicast::parse_uplink_multicast_commands;
use lorawan::multicast::{McGroupDeleteReqCreator, McGroupSetupReqCreator, UplinkRemoteSetup};
use lorawan::parser::{DataFrameType, DevAddr, FrmPayload};
use net::{ExchangeAction, Net, Pkt};

/// Remote multicast setup port
const MC_PORT: u8 = 200;

fn mc_addr() -> McAddr {
    McAddr::from_wire_bytes([52, 110, 29, 60])
}

fn mcke_key() -> McKEKey {
    McKEKey::from([0x66; 16])
}

/// A class C device holding the McKEKey.
async fn setup_multicast() -> Net {
    let mut net = util::setup_with_session_class_c().await;
    net.device().mac.multicast.mc_k_e_key = Some(mcke_key());
    net
}

/// A port of the default multicast range.
const MC_DATA_PORT: u8 = 201;

const MIN_MC_FCNT: u32 = 0x12345678;
const MAX_MC_FCNT: u32 = 0x87654321;

fn mc_key() -> McKey {
    McKey::from([0x44; 16])
}

/// McGroupSetupReq for group 1 with a known McKey and FCnt range.
fn mc_group_setup_req() -> Pkt {
    mc_group_setup_req_with(MIN_MC_FCNT, MAX_MC_FCNT)
}

fn mc_group_setup_req_with(min_fcnt: u32, max_fcnt: u32) -> Pkt {
    let mut req = McGroupSetupReqCreator::new();
    req.mc_group_id_header(0x01);
    req.mc_addr(&mc_addr());
    req.mc_key(&DefaultNetworkCrypto::new(mcke_key().inner()), &mc_key());
    req.min_mc_fcount(min_fcnt);
    req.max_mc_fcount(max_fcnt);
    Pkt::app(MC_PORT, req.build())
}

/// The session keys of the group `mc_group_setup_req` sets up.
fn mc_session_keys() -> (McNetSKey, McAppSKey) {
    let crypto = DefaultCrypto::new(mc_key().inner());
    (
        McKey::derive_mc_net_s_key(&crypto, &mc_addr()),
        McKey::derive_mc_app_s_key(&crypto, &mc_addr()),
    )
}

/// Build a downlink of the multicast server to the group. It carries the
/// group's own counter, not the one the network keeps for the device.
fn build_mc_downlink(buf: &mut [u8], fcnt: u32) -> usize {
    let (net_s_key, app_s_key) = mc_session_keys();
    let frame = DataFrame {
        frame_type: DataFrameType::UnconfirmedDown,
        dev_addr: DevAddr::from_wire_bytes(*mc_addr().as_wire_bytes()),
        fcnt,
        payload: Payload::Data { f_port: NonZeroU8::new(MC_DATA_PORT).unwrap(), data: b"OPEN" },
        ..Default::default()
    };
    frame
        .build_into(
            buf,
            &DefaultCrypto::new(net_s_key.inner()),
            Some(&DefaultCrypto::new(app_s_key.inner())),
        )
        .unwrap()
        .len()
}

fn mc_downlink(fcnt: u32) -> Pkt {
    Pkt::custom(move |buf, _| build_mc_downlink(buf, fcnt))
}

/// Listen until the multicast downlink with this counter, the last of
/// `frames`, is reported and its payload handed over. The frames before it
/// must be dropped: the listen panics if it ends on one of them.
async fn listen_for_mc_downlink(net: &mut Net, frames: std::vec::Vec<Pkt>, expected: u32) {
    let r = net.listen(frames).await;
    let Ok(ListenResponse::Multicast(MulticastResponse::DownlinkReceived { group_id, fcnt })) =
        r.response()
    else {
        panic!("expected a multicast downlink, got {:?}", r.response());
    };
    assert_eq!((*group_id, *fcnt), (1, expected));
    assert_mc_payload(net);
}

/// Check the device holds exactly the payload of one `mc_downlink`.
fn assert_mc_payload(net: &mut Net) {
    let downlink = net.device().take_downlink().expect("the multicast payload");
    assert_eq!((downlink.fport, downlink.data.as_slice()), (MC_DATA_PORT, b"OPEN".as_slice()));
    assert!(net.device().take_downlink().is_none());
}

fn mc_group_delete_req(group_id: u8) -> Pkt {
    let mut req = McGroupDeleteReqCreator::new();
    req.mc_group_id_header(group_id);
    Pkt::app(MC_PORT, req.build())
}

/// Check the uplink carries exactly one remote multicast setup answer and
/// hand it to `check`.
fn assert_multicast_answer(uplink: &Uplink, check: impl FnOnce(UplinkRemoteSetup<'_>)) {
    let mut uplink = uplink.clone();
    let decrypted = util::decrypt_uplink(&mut uplink);
    assert_eq!(decrypted.f_port(), Some(MC_PORT));
    let FrmPayload::Data(ans_data) = decrypted.frm_payload() else {
        panic!("expected data payload");
    };
    let mut msgs = parse_uplink_multicast_commands(ans_data);
    check(msgs.next().expect("a multicast answer").unwrap());
    assert!(msgs.next().is_none());
}

fn assert_mc_group_setup_ans(uplink: &Uplink) {
    assert_multicast_answer(uplink, |msg| {
        let UplinkRemoteSetup::McGroupSetupAns(ans) = msg else {
            panic!("expected McGroupSetupAns");
        };
        assert_eq!(ans.mc_group_id_header(), 0x01);
    });
}

/// Check the uplink carries the app data sent with the exchange.
fn assert_app_data(uplink: &Uplink) {
    let mut uplink = uplink.clone();
    let decrypted = util::decrypt_uplink(&mut uplink);
    assert_eq!(decrypted.f_port(), Some(1));
    let FrmPayload::Data(data) = decrypted.frm_payload() else {
        panic!("expected data payload");
    };
    assert_eq!(data, [1, 2, 3]);
}

#[tokio::test]
async fn test_multicast_remote_setup() {
    let mut net = setup_multicast().await;

    // The setup downlink stages the answer; it is sent right away during
    // the listen.
    let r = net.listen(vec![mc_group_setup_req()]).await;
    let Ok(ListenResponse::Multicast(MulticastResponse::NewSession { group_id })) = r.response()
    else {
        panic!("expected NewSession response, got {:?}", r.response());
    };
    assert_eq!(*group_id, 1); // Group ID from the setup request
    assert_eq!(r.uplinks().len(), 1);
    assert_mc_group_setup_ans(r.uplink(0));

    // The app data is not dropped to carry the answer.
    let r = net.exchange(&[1, 2, 3], 1, false, ExchangeAction::none()).await;
    r.expect_rx_complete();
    assert_eq!(r.uplinks().len(), 1);
    assert_app_data(r.uplink(0));

    // Verify the session was created correctly
    let (fetched_group_id, stored_session) =
        net.device().mac.multicast.matching_session(mc_addr()).unwrap();
    assert_eq!(stored_session.multicast_addr(), mc_addr());
    assert_eq!(stored_session.next_fcnt_down, Some(0x12345678));
    assert_eq!(stored_session.max_fcnt_down(), 0x87654321);
    assert_eq!(fetched_group_id, 1);
}

/// McGroupSetupReq arriving during RX1 window should send correct NewSession response.
#[tokio::test]
async fn test_multicast_setup_in_rx1_reports_new_session() {
    let mut net = setup_multicast().await;
    let r = net.exchange(&[1, 2, 3], 1, false, ExchangeAction::rx1(mc_group_setup_req())).await;
    let Ok(SendResponse::Multicast(MulticastResponse::NewSession { group_id })) = r.response()
    else {
        panic!("expected NewSession response, got {:?}", r.response());
    };
    assert_eq!(*group_id, 1);
    assert_eq!(r.uplinks().len(), 2, "the answer is sent right after the app uplink");
    assert_mc_group_setup_ans(r.uplink(1));
}

/// A PackageVersionReq in the app uplink's RX2 window is answered right
/// away: the exchange transmits the app data, then the answer.
#[tokio::test]
async fn test_multicast_package_version_answered_immediately() {
    let mut net = setup_multicast().await;
    let r =
        net.exchange(&[1, 2, 3], 1, false, ExchangeAction::rx2(Pkt::app(MC_PORT, &[0x00]))).await;
    r.expect_rx_complete();
    assert_eq!(r.uplinks().len(), 2, "the answer is sent right after the app uplink");
    assert_multicast_answer(r.uplink(1), |msg| {
        let UplinkRemoteSetup::PackageVersionAns(ans) = msg else {
            panic!("expected PackageVersionAns");
        };
        assert_eq!(ans.package_identifier(), 2);
        assert_eq!(ans.package_version(), 2);
    });
}

#[tokio::test]
async fn test_multicast_group_delete() {
    let mut net = setup_multicast().await;
    // The setup answer is sent right away during the listen.
    let r = net.listen(vec![mc_group_setup_req()]).await;
    assert_eq!(r.uplinks().len(), 1);
    assert_mc_group_setup_ans(r.uplink(0));

    // Delete the group: the delete answer is staged and sent right away.
    let r = net.listen(vec![mc_group_delete_req(0x01), Pkt::app(1, &[1, 2, 3])]).await;
    r.expect_downlink_received();
    assert_eq!(r.uplinks().len(), 1);
    assert_multicast_answer(r.uplink(0), |msg| {
        let UplinkRemoteSetup::McGroupDeleteAns(ans) = msg else {
            panic!("expected McGroupDeleteAns");
        };
        assert_eq!(ans.mc_group_id_header(), 0x01);
        assert!(!ans.mc_group_undefined());
    });
    assert!(net.device().mac.multicast.matching_session(mc_addr()).is_none());
}

#[tokio::test]
async fn test_multicast_invalid_group_delete() {
    let mut net = setup_multicast().await;
    // The setup answer is sent right away during the listen.
    let r = net.listen(vec![mc_group_setup_req()]).await;
    assert_eq!(r.uplinks().len(), 1);
    assert_mc_group_setup_ans(r.uplink(0));

    // Delete an unknown group: the delete answer is staged and sent right away.
    let r = net.listen(vec![mc_group_delete_req(0x03), Pkt::app(1, &[1, 2, 3])]).await;
    r.expect_downlink_received();
    assert_eq!(r.uplinks().len(), 1);
    assert_multicast_answer(r.uplink(0), |msg| {
        let UplinkRemoteSetup::McGroupDeleteAns(ans) = msg else {
            panic!("expected McGroupDeleteAns");
        };
        assert_eq!(ans.mc_group_id_header(), 0x00);
        assert!(ans.mc_group_undefined());
    });
    // Group 1 is untouched
    assert!(net.device().mac.multicast.matching_session(mc_addr()).is_some());
}

/// DutResetReq stands in for an MCU reset, which keeps no multicast state.
#[cfg(feature = "certification")]
#[tokio::test]
async fn test_multicast_state_dropped_on_dut_reset_req() {
    let mut net = setup_multicast().await;
    net.listen(vec![mc_group_setup_req()]).await;
    assert!(net.device().mac.multicast.matching_session(mc_addr()).is_some());

    let r = net.exchange(&[1, 2, 3], 1, false, ExchangeAction::rx1(Pkt::cp_cmd("01"))).await;
    r.expect_rx_complete();

    assert!(net.device().mac.multicast.matching_session(mc_addr()).is_none());
    assert!(net.device().mac.multicast.mc_k_e_key.is_none());
}

/// A remote setup request at the terminal counter is staged, but the answer
/// cannot be sent right away: the listen reports SessionExpired.
#[tokio::test]
async fn test_multicast_setup_expired_reports_session_expired() {
    let mut net = setup_multicast().await;
    let session = net.device().mac.get_session_mut().unwrap();
    session.fcnt_up = 0xFFFF_FFFF;
    session.retransmissions = 1;

    // The setup is staged, but answer cannot be prepared at the terminal
    // counter, so the listen reports SessionExpired.
    let r = net.listen(vec![mc_group_setup_req()]).await;
    assert!(
        matches!(r.response(), Ok(ListenResponse::SessionExpired)),
        "the answer frame cannot be prepared at the terminal counter, got {:?}",
        r.response()
    );
}

/// Answers to requests that report nothing to the application are sent right
/// away during the listen too, one uplink per request, and do not wait for a
/// later frame.
#[tokio::test]
async fn test_multicast_silent_answers_sent_right_away_in_listen() {
    let mut net = setup_multicast().await;
    let package_version_req = || Pkt::app(MC_PORT, &[0x00]);
    let r = net.listen(vec![package_version_req(), package_version_req(), Pkt::app(1, &[9])]).await;
    r.expect_downlink_received();
    assert_eq!(r.uplinks().len(), 2, "one answer uplink per PackageVersionReq");
    for uplink in r.uplinks() {
        assert_multicast_answer(uplink, |msg| {
            assert!(matches!(msg, UplinkRemoteSetup::PackageVersionAns(_)));
        });
    }
}

/// A group set up over the air accepts each frame once, from minMcFCnt on.
#[tokio::test]
async fn test_multicast_downlink_is_accepted_once() {
    let mut net = setup_multicast().await;
    net.listen(vec![mc_group_setup_req()]).await;

    listen_for_mc_downlink(
        &mut net,
        vec![mc_downlink(MIN_MC_FCNT - 1), mc_downlink(MIN_MC_FCNT)],
        MIN_MC_FCNT,
    )
    .await;
    // Neither the frame just received nor an older one is taken again.
    listen_for_mc_downlink(
        &mut net,
        vec![mc_downlink(MIN_MC_FCNT), mc_downlink(MIN_MC_FCNT - 1), mc_downlink(MIN_MC_FCNT + 1)],
        MIN_MC_FCNT + 1,
    )
    .await;
}

/// The frame at maxMcFCnt is delivered and reported as the end of the session.
#[tokio::test]
async fn test_multicast_last_frame_is_delivered_with_session_expired() {
    let mut net = setup_multicast().await;
    net.listen(vec![mc_group_setup_req_with(5, 6)]).await;

    let r = net.listen(vec![mc_downlink(7), mc_downlink(6)]).await;
    assert!(
        matches!(
            r.response(),
            Ok(ListenResponse::Multicast(MulticastResponse::SessionExpired { group_id: 1 }))
        ),
        "got {:?}",
        r.response()
    );
    assert_mc_payload(&mut net);

    // The expired session takes nothing more, unicast traffic carries on.
    let r = net.listen(vec![mc_downlink(6), mc_downlink(5), Pkt::app(1, &[9])]).await;
    r.expect_downlink_received();
}

/// A McGroupSetupReq for a group that exists replaces its session: the
/// counter starts from the new minMcFCnt.
#[tokio::test]
async fn test_multicast_setup_replaces_the_session() {
    let mut net = setup_multicast().await;
    net.listen(vec![mc_group_setup_req()]).await;
    listen_for_mc_downlink(&mut net, vec![mc_downlink(MIN_MC_FCNT)], MIN_MC_FCNT).await;

    net.listen(vec![mc_group_setup_req_with(MIN_MC_FCNT + 10, MAX_MC_FCNT)]).await;
    listen_for_mc_downlink(
        &mut net,
        vec![
            mc_downlink(MIN_MC_FCNT + 1),
            mc_downlink(MIN_MC_FCNT + 9),
            mc_downlink(MIN_MC_FCNT + 10),
        ],
        MIN_MC_FCNT + 10,
    )
    .await;
}

/// The frames of a deleted group are dropped.
#[tokio::test]
async fn test_multicast_deleted_group_drops_its_frames() {
    let mut net = setup_multicast().await;
    net.listen(vec![mc_group_setup_req()]).await;
    listen_for_mc_downlink(&mut net, vec![mc_downlink(MIN_MC_FCNT)], MIN_MC_FCNT).await;

    let r = net
        .listen(vec![mc_group_delete_req(0x01), mc_downlink(MIN_MC_FCNT + 1), Pkt::app(1, &[9])])
        .await;
    r.expect_downlink_received();
}

/// The application continues a session after a reset from one past the last
/// counter it was given: what was received before the reset stays rejected.
#[tokio::test]
async fn test_multicast_session_restored_by_the_application() {
    let last_received = MIN_MC_FCNT + 3;
    let mut net = setup_multicast().await;
    let (net_s_key, app_s_key) = mc_session_keys();
    net.device().set_multicast_session(
        McGroup::_1,
        Session::new(mc_addr(), net_s_key, app_s_key, last_received + 1, MAX_MC_FCNT),
    );
    listen_for_mc_downlink(
        &mut net,
        vec![mc_downlink(MIN_MC_FCNT), mc_downlink(last_received), mc_downlink(last_received + 1)],
        last_received + 1,
    )
    .await;
}

/// A data frame on a multicast port from a network this device is not part
/// of: neither the address nor the MIC are its own.
fn foreign_frame() -> Pkt {
    Pkt::custom(|buf, _| {
        let frame =
            [0x60, 0xde, 0xad, 0xbe, 0xef, 0x00, 0x00, 0x00, MC_DATA_PORT, 1, 2, 3, 4, 5, 6];
        buf[..frame.len()].copy_from_slice(&frame);
        frame.len()
    })
}

/// A frame to the address of the group by someone who does not hold its keys.
fn forged_mc_downlink(fcnt: u32) -> Pkt {
    Pkt::custom(move |buf, _| {
        let len = build_mc_downlink(buf, fcnt);
        buf[len - 1] ^= 0x01;
        len
    })
}

/// Frames the device must drop do not end the exchange: the downlink that
/// follows in RX2 is received.
#[tokio::test]
async fn test_rejected_frames_on_multicast_port_do_not_end_reception() {
    let mut net = setup_multicast().await;
    net.listen(vec![mc_group_setup_req()]).await;
    for rejected in [foreign_frame(), forged_mc_downlink(MIN_MC_FCNT), mc_downlink(MIN_MC_FCNT - 1)]
    {
        let action = ExchangeAction::rx1(rejected).in_window(2, Pkt::app(1, &[9]));
        let r = net.exchange(&[1, 2, 3], 1, false, action).await;
        r.expect_downlink_received();
        assert_eq!(net.device().take_downlink().unwrap().fport, 1);
    }
    // The forged frame at minMcFCnt did not use the counter up.
    listen_for_mc_downlink(&mut net, vec![mc_downlink(MIN_MC_FCNT)], MIN_MC_FCNT).await;
}

/// The same frames in RX2: the exchange ends without a downlink.
#[tokio::test]
async fn test_rejected_frames_on_multicast_port_in_rx2() {
    let mut net = setup_multicast().await;
    net.listen(vec![mc_group_setup_req()]).await;
    for rejected in [foreign_frame(), forged_mc_downlink(MIN_MC_FCNT)] {
        let r = net.exchange(&[1, 2, 3], 1, false, ExchangeAction::rx2(rejected)).await;
        r.expect_rx_complete();
    }
}

/// A multicast frame is received in the RX windows of an uplink too.
#[tokio::test]
async fn test_multicast_downlink_in_rx_windows() {
    let mut net = setup_multicast().await;
    net.listen(vec![mc_group_setup_req()]).await;
    for (window, fcnt) in [(1, MIN_MC_FCNT), (2, MIN_MC_FCNT + 1)] {
        let action = ExchangeAction::none().in_window(window, mc_downlink(fcnt));
        let r = net.exchange(&[1, 2, 3], 1, false, action).await;
        let Ok(SendResponse::Multicast(MulticastResponse::DownlinkReceived {
            group_id: 1,
            fcnt: f,
        })) = r.response()
        else {
            panic!("expected a multicast downlink, got {:?}", r.response());
        };
        assert_eq!(*f, fcnt);
        assert_mc_payload(&mut net);
    }
}

/// Without a McKEKey and without a group, the multicast layer takes no frame:
/// downlinks on its ports reach the application.
#[tokio::test]
async fn test_unicast_on_multicast_ports_without_multicast_setup() {
    let mut net = util::setup_with_session_class_c().await;
    for port in [MC_PORT, MC_DATA_PORT, 205] {
        for action in
            [ExchangeAction::rx1(Pkt::app(port, &[7])), ExchangeAction::rx2(Pkt::app(port, &[7]))]
        {
            let r = net.exchange(&[1, 2, 3], 1, false, action).await;
            r.expect_downlink_received();
            let downlink = net.device().take_downlink().unwrap();
            assert_eq!((downlink.fport, downlink.data.as_slice()), (port, [7].as_slice()));
        }
    }
}

/// A downlink to the device's own address on a port of the multicast range
/// is not a multicast frame, also while the device is in a group.
#[tokio::test]
async fn test_unicast_on_multicast_data_port_with_a_group() {
    let mut net = setup_multicast().await;
    net.listen(vec![mc_group_setup_req()]).await;

    let r = net.listen(vec![Pkt::app(MC_DATA_PORT, &[7])]).await;
    r.expect_downlink_received();
    let downlink = net.device().take_downlink().unwrap();
    assert_eq!((downlink.fport, downlink.data.as_slice()), (MC_DATA_PORT, [7].as_slice()));

    listen_for_mc_downlink(&mut net, vec![mc_downlink(MIN_MC_FCNT)], MIN_MC_FCNT).await;
}
