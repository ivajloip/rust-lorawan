//! EU868 duty-cycle band budget testcases.

use super::{decrypt_uplink, exhaust_the_default_band, net, util};
use crate::region::EU868;
use lorawan::parser::FrmPayload;
use net::{ExchangeAction, Net, Pkt};

/// A staged answer that no longer fits the band budget stays pending and
/// goes out on a later uplink once the window rolls over.
#[tokio::test]
async fn a_deferred_answer_goes_out_on_a_later_uplink() {
    let (radio, timer, mut device) = util::session_with_region(EU868::new_eu868().into());
    exhaust_the_default_band(&mut device);
    let mut net = Net::new(radio, timer, device).await;

    // Step 1: the band budget defers the staged answer, so the exchange
    // returns the app frame's own result.
    let r = net.exchange(&[1, 2, 3], 3, false, ExchangeAction::rx1(Pkt::cp_cmd("09"))).await;
    r.expect_rx_complete();
    assert_eq!(r.uplinks().len(), 1, "the deferred answer must not go on air");

    // Step 2: after the rollover, the next uplink carries the answer.
    net.timer().advance_ms(3_600_000);
    let r = net.exchange(&[4, 5, 6], 3, false, ExchangeAction::none()).await;
    r.expect_rx_complete();
    let mut uplink = r.uplink(0).clone();
    let dl = decrypt_uplink(&mut uplink);
    assert_eq!(dl.fhdr().fcnt() as u32, 1, "FCntUp");
    assert_eq!(dl.f_port(), Some(224), "FPort");
    let expected: &[u8] = &[0x09, 0x01, 0x00];
    match dl.frm_payload() {
        FrmPayload::Data(data) => assert_eq!(data, expected, "FRMPayload"),
        _ => panic!("expected a data payload"),
    }
}

/// An uplink goes out despite a full band once enforcement is deactivated.
#[tokio::test]
async fn deactivating_enforcement_lets_an_uplink_out_on_a_full_band() {
    let (radio, timer, device) = util::session_with_region(EU868::new_eu868().into());
    let mut net = Net::new(radio, timer, device).await;

    // Deactivate regional duty-cycle enforcement (CID 0x05, payload 0x00).
    let r = net.exchange(&[1, 2, 3], 3, false, ExchangeAction::rx1(Pkt::cp_cmd("0500"))).await;
    r.expect_downlink_received();

    exhaust_the_default_band(net.device());

    let r = net.exchange(&[4, 5, 6], 3, false, ExchangeAction::none()).await;
    r.expect_rx_complete();
    assert!(!r.uplinks().is_empty(), "deactivated enforcement must not defer the uplink");
}
