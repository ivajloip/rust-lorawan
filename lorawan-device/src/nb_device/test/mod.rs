use super::*;
#[cfg(feature = "certification")]
mod linkadrreq_eu868;
mod util;
use crate::test_util::*;
use util::*;

use crate::nb_device::Event;
use crate::radio::RfConfig;
use core::num::NonZeroU8;
use lorawan::creator::{DataFrame, Payload};
use lorawan::parser::{self, DataFrameType, DecryptedDataPayload, PhyPayload};

/// Build an FPort 224 certification downlink with the given payload bytes.
#[cfg(feature = "certification")]
fn build_cert_downlink(buf: &mut [u8], payload_in_hex: &str, fcnt: u16) -> usize {
    let payload = hex::decode(payload_in_hex).unwrap();
    let frame = DataFrame {
        frame_type: DataFrameType::UnconfirmedDown,
        dev_addr: get_dev_addr(),
        ack: true,
        fcnt: fcnt.into(),
        payload: Payload::Data { f_port: NonZeroU8::new(224).unwrap(), data: &payload },
        ..Default::default()
    };
    let finished = frame.build_into(buf, &get_crypto(), Some(&get_crypto())).unwrap();
    finished.len()
}

/// Build a downlink with regular MAC commands in the FRMPayload (FPort 0).
#[cfg(feature = "certification")]
fn build_mac_downlink(buf: &mut [u8], payload_in_hex: &str, fcnt: u16) -> usize {
    let payload = hex::decode(payload_in_hex).unwrap();
    let frame = DataFrame {
        frame_type: DataFrameType::UnconfirmedDown,
        dev_addr: get_dev_addr(),
        ack: true,
        fcnt: fcnt.into(),
        payload: Payload::MacCommands(&payload),
        ..Default::default()
    };
    let finished = frame.build_into(buf, &get_crypto(), Some(&get_crypto())).unwrap();
    finished.len()
}

/// Send an uplink and return the response to a downlink delivered in RX2.
#[cfg(feature = "certification")]
fn send_and_receive_cert<H: crate::DeviceHandler>(
    device: &mut crate::nb_device::Device<TestRadio, rand_core::OsRng, 255, 1, H>,
    handler: RxTxHandler,
) -> Response {
    let response = device.send(&[0; 1], 1, false).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    device.get_radio().set_rxtx_handler(handler);
    device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap()
}

#[test]
fn test_join_rx1() {
    let mut device = test_device();
    let response = device.join(get_otaa_credentials()).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(5000)));
    // send a timeout for beginning of window
    let response = device.handle_event(Event::TimeoutFired).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(5100)));
    device.get_radio().set_rxtx_handler(handle_join_request::<1>);
    // send a radio event to let the radio device indicate a packet was received
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::JoinSuccess));
    assert!(device.get_session_keys().is_some());
}

#[test]
fn test_join_rx2() {
    let mut device = test_device();
    device.get_radio().set_rxtx_handler(handle_join_request::<2>);
    let response = device.join(get_otaa_credentials()).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(5000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(5100)));
    // send a timeout for end of rx2
    let response = device.handle_event(Event::TimeoutFired).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(6000)));
    // send a timeout for beginning of rx2
    let response = device.handle_event(Event::TimeoutFired).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(6100)));
    // send a radio event to let the radio device indicate a packet was received
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::JoinSuccess));
    assert!(device.get_session_keys().is_some());
}

#[test]
fn test_send_reports_dropped_payload() {
    use lorawan::maccommandcreator::LinkADRAnsCreator;
    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    let session = device.shared.mac.get_session_mut().unwrap();
    for _ in 0..8 {
        session.uplink.add_mac_command(LinkADRAnsCreator::new());
    }
    let response = device.send(&[1, 2, 3], 1, false).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    assert!(device.take_payload_dropped());
    assert!(!device.take_payload_dropped());
}

#[test]
fn test_unconfirmed_uplink_no_downlink() {
    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    let response = device.send(&[0; 1], 1, false).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // being Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx2
    assert!(matches!(response, Response::RxComplete));
}
#[test]
fn test_unconfirmed_uplink_retransmission() {
    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    device.shared.mac.configuration.nb_trans = 2;
    let response = device.send(&[0; 1], 1, false).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let first = device.get_radio().take_last_uplink().unwrap();

    // RX windows of the first transmission time out
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    // End Rx2: NbTrans allows another transmission, so the radio is re-armed
    let response = device.handle_event(Event::TimeoutFired).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));

    // The retransmission resends the exact same frame (same FCntUp)
    let second = device.get_radio().take_last_uplink().unwrap();
    assert_eq!(first.data(), second.data());

    // RX windows of the retransmission time out; the FCntUp is consumed
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx2
    assert!(matches!(response, Response::RxComplete));
    assert_eq!(device.get_fcnt_up(), Some(1));
}

#[test]
fn test_unconfirmed_uplink_downlink_stops_retransmission() {
    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    device.shared.mac.configuration.nb_trans = 4;
    let response = device.send(&[0; 1], 1, false).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    device.get_radio().set_rxtx_handler(handle_data_uplink_with_link_adr_req::<0, 0>);
    // A downlink in RX2 acknowledges the uplink: no retransmission
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::DownlinkReceived(0)));
    assert_eq!(device.get_fcnt_up(), Some(1));
}

#[test]
fn test_confirmed_uplink_no_ack_retransmission() {
    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    device.shared.mac.configuration.nb_trans = 2;
    let response = device.send(&[0; 1], 1, true).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let _first = device.get_radio().take_last_uplink().unwrap();
    for attempt in 0..2 {
        let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
        assert!(matches!(response, Response::TimeoutRequest(1100)));
        let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
        assert!(matches!(response, Response::TimeoutRequest(2000)));
        let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
        assert!(matches!(response, Response::TimeoutRequest(2100)));
        let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx2
        // RETRANSMIT_TIMEOUT (1..=3 s) after RX2 closes at t = 2100
        assert!(matches!(response, Response::TimeoutRequest(t) if (3100..=5100).contains(&t)));
        let response = device.handle_event(Event::TimeoutFired).unwrap(); // retransmit timeout
        if attempt == 0 {
            // NbTrans allows one more transmission
            assert!(matches!(response, Response::TimeoutRequest(1000)));
            let _second = device.get_radio().take_last_uplink().unwrap();
        } else {
            // No confirmation after all NbTrans attempts: NoAck is reported
            assert!(matches!(response, Response::NoAck));
        }
    }
    assert_eq!(device.get_fcnt_up(), Some(1));
}

#[test]
fn test_confirmed_uplink_no_ack() {
    let mut device = test_device();
    let response = device.join(get_abp_credentials());
    assert!(matches!(response, Ok(Response::JoinSuccess)));
    let response = device.send(&[0; 1], 1, true).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // being Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx2
    // Unacknowledged confirmed uplink: a random RETRANSMIT_TIMEOUT (1..=3 s)
    // after the RX2 window (closed at t = 2100) before NoAck is reported
    assert!(matches!(response, Response::TimeoutRequest(t) if (3100..=5100).contains(&t)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // retransmit timeout
    assert!(matches!(response, Response::NoAck));
}

#[test]
fn test_confirmed_uplink_with_ack_rx1() {
    let mut device = test_device();
    let response = device.join(get_abp_credentials());
    assert!(matches!(response, Ok(Response::JoinSuccess)));
    let response = device.send(&[0; 1], 1, true).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    device.get_radio().set_rxtx_handler(handle_data_uplink_with_link_adr_req::<0, 0>);
    // send a radio event to let the radio device indicate a packet was received
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::DownlinkReceived(0)));
}

#[test]
fn test_confirmed_uplink_with_ack_rx2() {
    let mut device = test_device();
    let response = device.join(get_abp_credentials());
    assert!(matches!(response, Ok(Response::JoinSuccess)));
    let response = device.send(&[0; 1], 1, true).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // being Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    device.get_radio().set_rxtx_handler(handle_data_uplink_with_link_adr_req::<0, 0>);
    // send a radio event to let the radio device indicate a packet was received
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::DownlinkReceived(0)));
}

#[cfg(feature = "certification")]
#[test]
fn test_certification_dev_status_req_uses_handler_battery() {
    fn dev_status_req(_uplink: Option<Uplink>, _config: RfConfig, buf: &mut [u8]) -> usize {
        build_mac_downlink(buf, "06", 1) // DevStatusReq
    }

    let mut device = test_device_with_handler(TestHandler::with_battery(170));
    device.join(get_abp_credentials()).unwrap();
    let response = send_and_receive_cert(&mut device, dev_status_req);
    assert!(matches!(response, Response::DownlinkReceived(1)));

    let session = device.get_session().expect("device is still joined");
    assert_eq!(session.uplink.mac_commands(), &[0x06, 170, 0]);
}

#[cfg(feature = "certification")]
#[test]
fn test_certification_dut_reset_req_resets_the_stack() {
    fn dut_reset_req(_uplink: Option<Uplink>, _config: RfConfig, buf: &mut [u8]) -> usize {
        build_cert_downlink(buf, "01", 1) // DutResetReq
    }

    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    device.shared.mac.configuration.tx_power = Some(2);

    let response = send_and_receive_cert(&mut device, dut_reset_req);
    assert!(matches!(response, Response::RxComplete));

    assert!(device.get_session().is_none());
    assert_eq!(device.shared.mac.configuration.tx_power, None);
}

#[cfg(feature = "certification")]
#[test]
fn test_certification_answer_uplink() {
    // An RxAppCntReq received in an RX window is answered with a regular
    // uplink: it opens its own RX windows.
    fn fp_rxappcnt_req(_uplink: Option<Uplink>, _config: RfConfig, buf: &mut [u8]) -> usize {
        build_cert_downlink(buf, "09", 1) // RxAppCntReq
    }

    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    let response = device.send(&[0; 1], 1, false).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    device.get_radio().set_rxtx_handler(fp_rxappcnt_req);
    // The RxAppCntReq is answered in place; the answer opens its own RX1
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));

    // The answer is a data frame on FPort 224 carrying the RxAppCntAns;
    // the request downlink itself is counted, so the answer reports 1
    let mut answer = device.get_radio().take_last_uplink().unwrap();
    let uplink = match parser::parse(answer.data_mut()) {
        Ok(PhyPayload::Data(data)) => {
            let fcnt = data.fhdr().fcnt() as u32;
            assert!(data.validate_mic(&get_crypto(), fcnt));
            DecryptedDataPayload::decrypt_in_place(
                answer.data_mut(),
                Some(&get_crypto()),
                Some(&get_crypto()),
                fcnt,
            )
            .unwrap()
        }
        _ => panic!("expected a data frame"),
    };
    // The user uplink was FCntUp 0; the accepted downlink incremented the
    // counter, so the answer is FCntUp 1
    assert_eq!(uplink.fhdr().fcnt(), 1);
    assert_eq!(uplink.f_port(), Some(224));
    assert_eq!(uplink.frm_payload(), lorawan::parser::FrmPayload::Data(&[0x09, 0x01, 0x00]));

    // The answer's RX windows time out; the uplink cycle completes
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin answer Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end answer Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin answer Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end answer Rx2
    assert!(matches!(response, Response::RxComplete));
    assert_eq!(device.get_fcnt_up(), Some(2));
}

#[cfg(feature = "certification")]
#[test]
fn test_certification_answer_retransmission() {
    // A certification answer is retransmitted per NbTrans when its own RX
    // windows time out without a downlink.
    fn fp_rxappcnt_req(_uplink: Option<Uplink>, _config: RfConfig, buf: &mut [u8]) -> usize {
        build_cert_downlink(buf, "09", 1) // RxAppCntReq
    }

    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    device.shared.mac.configuration.nb_trans = 2;
    let response = device.send(&[0; 1], 1, false).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    device.get_radio().set_rxtx_handler(fp_rxappcnt_req);
    // The RxAppCntReq is answered in place; the answer opens its own RX1
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let first = device.get_radio().take_last_uplink().unwrap();

    // The answer's RX windows time out; NbTrans allows one more transmission
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin answer Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end answer Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin answer Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end answer Rx2
    assert!(matches!(response, Response::TimeoutRequest(1000)));

    // The retransmission resends the exact same answer frame (same FCntUp)
    let second = device.get_radio().take_last_uplink().unwrap();
    assert_eq!(first.data(), second.data());

    // No downlink after all NbTrans attempts: the uplink cycle completes
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin answer Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end answer Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin answer Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end answer Rx2
    assert!(matches!(response, Response::RxComplete));
    assert_eq!(device.get_fcnt_up(), Some(2));
}

#[test]
fn test_link_adr_ans() {
    let mut device = test_device();
    let response = device.join(get_abp_credentials());
    assert!(matches!(response, Ok(Response::JoinSuccess)));
    let response = device.send(&[0; 1], 1, true).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    device.get_radio().set_rxtx_handler(handle_data_uplink_with_link_adr_req::<0, 0>);
    // send a radio event to let the radio device indicate a packet was received
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::DownlinkReceived(0)));
    // send another uplink which should carry the LinkAdrAns
    let response = device.send(&[0; 1], 1, true).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    device.get_radio().set_rxtx_handler(handle_data_uplink_with_link_adr_ans);
    // send a radio event to let the radio device indicate a packet was received
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::DownlinkReceived(1)));
}

#[test]
fn test_retransmission_uplink_sending_reports_frame_fcnt() {
    let mut device = test_device();
    device.get_radio().set_async_tx(true);
    device.join(get_abp_credentials()).unwrap();
    device.shared.mac.configuration.nb_trans = 2;

    let response = device.send(&[0; 1], 1, false).unwrap();
    assert!(matches!(response, Response::UplinkSending(0)));
    let _ = device.get_radio().take_last_uplink().unwrap();
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let _ = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    let _ = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    let _ = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
    // End Rx2: NbTrans retransmits the same frame (FCntUp 0).
    let response = device.handle_event(Event::TimeoutFired).unwrap();
    assert!(
        matches!(response, Response::UplinkSending(0)),
        "retransmission must report FCntUp 0, got {:?}",
        response
    );
}

#[cfg(feature = "certification")]
#[test]
fn test_certification_answer_uplink_sending_reports_frame_fcnt() {
    fn fp_rxappcnt_req(_uplink: Option<Uplink>, _config: RfConfig, buf: &mut [u8]) -> usize {
        build_cert_downlink(buf, "09", 1) // RxAppCntReq
    }

    let mut device = test_device();
    device.get_radio().set_async_tx(true);
    device.join(get_abp_credentials()).unwrap();

    let response = device.send(&[0; 1], 1, false).unwrap();
    assert!(matches!(response, Response::UplinkSending(0)));
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let _ = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    let _ = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    let _ = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
    device.get_radio().set_rxtx_handler(fp_rxappcnt_req);
    // The answer frame uses FCntUp 1 (following the user uplink's FCntUp 0).
    let response = device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap();
    assert!(
        matches!(response, Response::UplinkSending(1)),
        "certification answer must report FCntUp 1, got {:?}",
        response
    );
}

/// A prepare failure at the terminal FCntUp counter reports
/// `SessionExpired` instead of a mac error, and the device stays idle.
#[test]
fn test_send_at_terminal_counter_reports_session_expired() {
    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    device.shared.mac.get_session_mut().unwrap().fcnt_up = 0xFFFF_FFFF;
    let response = device.send(&[1, 2, 3], 1, false).unwrap();
    assert!(matches!(response, Response::SessionExpired));
    let response = device.handle_event(Event::TimeoutFired).unwrap();
    assert!(matches!(response, Response::NoUpdate));
}

/// A data frame on FPort `PORT` from a network this device is not part of:
/// neither the address nor the MIC are its own.
fn foreign_frame<const PORT: u8>(
    _uplink: Option<Uplink>,
    _config: RfConfig,
    buf: &mut [u8],
) -> usize {
    let frame = [0x60, 0xde, 0xad, 0xbe, 0xef, 0x00, 0x00, 0x00, PORT, 1, 2, 3, 4, 5, 6];
    buf[..frame.len()].copy_from_slice(&frame);
    frame.len()
}

/// An application downlink for this device on FPort `PORT`.
fn unicast_frame<const PORT: u8>(
    _uplink: Option<Uplink>,
    _config: RfConfig,
    buf: &mut [u8],
) -> usize {
    let frame = DataFrame {
        frame_type: DataFrameType::UnconfirmedDown,
        dev_addr: get_dev_addr(),
        fcnt: 0,
        payload: Payload::Data { f_port: NonZeroU8::new(PORT).unwrap(), data: &[3, 2, 1] },
        ..Default::default()
    };
    frame.build_into(buf, &get_crypto(), Some(&get_crypto())).unwrap().len()
}

/// A joined device that has sent an uplink and opened RX1.
fn device_in_rx1() -> Device<TestRadio, rand_core::OsRng, 255> {
    let mut device = test_device();
    device.join(get_abp_credentials()).unwrap();
    let response = device.send(&[0; 1], 1, false).unwrap();
    assert!(matches!(response, Response::TimeoutRequest(1000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx1
    assert!(matches!(response, Response::TimeoutRequest(1100)));
    device
}

/// A joined device that has sent an uplink, heard nothing in RX1 and opened RX2.
fn device_in_rx2() -> Device<TestRadio, rand_core::OsRng, 255> {
    let mut device = device_in_rx1();
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
    assert!(matches!(response, Response::TimeoutRequest(2000)));
    let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
    assert!(matches!(response, Response::TimeoutRequest(2100)));
    device
}

/// The radio receives the frame `handler` builds.
fn receive(
    device: &mut Device<TestRadio, rand_core::OsRng, 255>,
    handler: RxTxHandler,
) -> Response {
    device.get_radio().set_rxtx_handler(handler);
    device.handle_event(Event::RadioEvent(radio::Event::Phy(()))).unwrap()
}

/// The ports the `multicast` feature knows about: remote setup (200) and the
/// default range of the group frames (201..=205). nb_device has no multicast
/// support, so with or without the feature a frame from elsewhere on one of
/// them is dropped like on any other port.
#[test]
fn test_foreign_frame_on_multicast_ports_is_dropped() {
    let foreign_frames: [RxTxHandler; 4] =
        [foreign_frame::<200>, foreign_frame::<201>, foreign_frame::<205>, foreign_frame::<1>];
    for frame in foreign_frames {
        let response = receive(&mut device_in_rx1(), frame);
        assert!(matches!(response, Response::NoUpdate));
        let response = receive(&mut device_in_rx2(), frame);
        assert!(matches!(response, Response::NoUpdate));
    }
}

/// With or without the `multicast` feature, a downlink for this device on one
/// of the multicast ports is an application downlink like any other.
#[test]
fn test_unicast_downlink_on_multicast_ports_is_delivered() {
    let unicast_frames: [(RxTxHandler, u8); 4] = [
        (unicast_frame::<200>, 200),
        (unicast_frame::<201>, 201),
        (unicast_frame::<205>, 205),
        (unicast_frame::<1>, 1),
    ];
    for (frame, port) in unicast_frames {
        for mut device in [device_in_rx1(), device_in_rx2()] {
            let response = receive(&mut device, frame);
            assert!(matches!(response, Response::DownlinkReceived(0)));
            let downlink = device.take_downlink().unwrap();
            assert_eq!((downlink.fport, downlink.data.as_slice()), (port, [3, 2, 1].as_slice()));
        }
    }
}

/// A frame the MAC rejects does not close RX1: a downlink that follows in the
/// same window is received.
#[test]
fn test_rejected_frame_keeps_rx1_open() {
    let rejected_frames: [RxTxHandler; 2] = [foreign_frame::<1>, foreign_frame::<201>];
    for rejected in rejected_frames {
        let mut device = device_in_rx1();
        let response = receive(&mut device, rejected);
        assert!(matches!(response, Response::NoUpdate));
        let response = receive(&mut device, unicast_frame::<1>);
        assert!(matches!(response, Response::DownlinkReceived(0)));
    }
}

/// After a rejected frame in RX1, RX2 opens as usual and receives.
#[test]
fn test_rejected_frame_in_rx1_is_followed_by_rx2() {
    let rejected_frames: [RxTxHandler; 2] = [foreign_frame::<1>, foreign_frame::<201>];
    for rejected in rejected_frames {
        let mut device = device_in_rx1();
        let response = receive(&mut device, rejected);
        assert!(matches!(response, Response::NoUpdate));
        let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx1
        assert!(matches!(response, Response::TimeoutRequest(2000)));
        let response = device.handle_event(Event::TimeoutFired).unwrap(); // begin Rx2
        assert!(matches!(response, Response::TimeoutRequest(2100)));
        let response = receive(&mut device, unicast_frame::<1>);
        assert!(matches!(response, Response::DownlinkReceived(0)));
    }
}

/// After a rejected frame in RX2, the end of the window completes the uplink.
#[test]
fn test_rejected_frame_in_rx2_does_not_end_the_uplink() {
    let rejected_frames: [RxTxHandler; 2] = [foreign_frame::<1>, foreign_frame::<201>];
    for rejected in rejected_frames {
        let mut device = device_in_rx2();
        let response = receive(&mut device, rejected);
        assert!(matches!(response, Response::NoUpdate));
        assert!(!device.ready_to_send_data());
        let response = device.handle_event(Event::TimeoutFired).unwrap(); // end Rx2
        assert!(matches!(response, Response::RxComplete));
        assert!(device.ready_to_send_data());
    }
}
