/*

This state machine creates a non-blocking and no-async structure for coordinating radio events with
the mac state.

In this implementation, each state (eg: "Idle", "Txing") is a struct. When an event is handled
(eg: "SendData", "TxComplete"), a transition may or may not occur. Regardless, a response is always
given to the client, and those are indicated here in parenthesis (ie: "(Sending)"). If nothing is
indicated in this diagram, the response is "NoUpdate".

O
│
╔═══════════════════╗                                ╔════════════════════╗
║ Idle              ║                                ║ Txing              ║
║          SendData ║       if async       (Sending) ║                    ║
║          ─────────╫───────────────┬───────────────>║                    ║
║                   ║               │                ║         TxComplete ║
╚═══════════════════╝               │                ║          ──────────╫───┐
      ^                             │                ╚════════════════════╝   │
      │                             │                                         │
      │                             │                                         │
┌─────┘    ╔═══════════════════╗    │          ╔════════════════════╗         │
│          ║ WaitingForRx      ║    │          ║ WaitingForRxWindow ║         │
│          ║ ╔═════════════╗   ║    │else sync ║  ╔═════════════╗   ║         │
│          ║ ║ RxWindow1   ║   ║    └──────────╫─>║ RxWindow1   ║<──╫─────────┘
│(DataDown)║ ║    Rx       ║   ║   (TimeoutReq)║  ║             ║   ║(TimeoutReq)
├──────────╫─╫───────      ║   ║(TimeoutReq)   ║  ║    Timeout  ║   ║
│          ║ ║    Timeout  ║<──╫───────────────╫──╫──────────── ║   ║
│          ║ ║    ─────────╫───╫──┐            ║  ╚═════════════╝   ║
│          ║ ╚═════════════╝   ║  │            ║                    ║
│          ║ ╔═════════════╗   ║  │(TimeoutReq)║   ╔═════════════╗  ║
│(DataDown)║ ║ RxWindow2   ║   ║  └────────────╫─> ║ RxWindow2   ║  ║
├──────────╫─╫──┐ Rx       ║   ║               ║   ║             ║  ║
│          ║ ║  └───       ║   ║(TimeoutReq)   ║   ║    Timeout  ║  ║
│ if conf  ║ ║    Timeout  ║<──╫───────────────╫───╫──────────── ║  ║
│ (NoACK)  ║ ║   ┌──────── ║   ║               ║   ╚═════════════╝  ║
└──────────╫─╫───┘         ║   ║               ║                    ║
else(Ready)║ ╚═════════════╝   ║               ║                    ║
           ╚═══════════════════╝               ╚════════════════════╝
 */
use super::super::*;
use super::{
    Event, RadioBuffer, Response, Timings,
    mac::{Frame, Mac, RxWindows, Window, frame_airtime_ms},
    radio,
};

#[derive(Copy, Clone)]
pub enum State {
    Idle(Idle),
    SendingData(SendingData),
    WaitingForRxWindow(WaitingForRxWindow),
    WaitingForRx(WaitingForRx),
    WaitingForRetransmitTimeout(WaitingForRetransmitTimeout),
}

macro_rules! into_state {
    ($($from:tt),*) => {
    $(
        impl From<$from> for State
        {
            fn from(s: $from) -> State {
                State::$from(s)
            }
        }
    )*};
}

into_state!(Idle, SendingData, WaitingForRxWindow, WaitingForRx, WaitingForRetransmitTimeout);

impl Default for State {
    fn default() -> Self {
        State::Idle(Idle)
    }
}

impl From<Rx> for Window {
    fn from(val: Rx) -> Window {
        match val {
            Rx::_1(_) => Window::_1,
            Rx::_2(_) => Window::_2,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    RadioEventWhileIdle,
    RadioEventWhileWaitingForRxWindow,
    NewSessionWhileWaitingForRxWindow,
    SendDataWhileWaitingForRxWindow,
    TxRequestDuringTx,
    NewSessionWhileWaitingForRx,
    SendDataWhileWaitingForRx,
    RadioEventWhileWaitingForRetransmitTimeout,
    NewSessionWhileWaitingForRetransmitTimeout,
    SendDataWhileWaitingForRetransmitTimeout,
    BufferTooSmall,
    UnexpectedRadioResponse,
}

impl<R: radio::PhyRxTx> From<Error> for super::Error<R> {
    fn from(error: Error) -> super::Error<R> {
        super::Error::State(error)
    }
}

impl State {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_event<
        R: radio::PhyRxTx + Timings,
        RNG: RngCore,
        const N: usize,
        const D: usize,
        H: crate::DeviceHandler,
    >(
        self,
        mac: &mut Mac,
        radio: &mut R,
        rng: &mut RNG,
        buf: &mut RadioBuffer<N>,
        retransmit_buf: &mut RadioBuffer<N>,
        dl: &mut Vec<Downlink, D>,
        handler: &mut H,
        event: Event<'_, R>,
    ) -> (Self, Result<Response, super::Error<R>>) {
        match self {
            State::Idle(s) => {
                s.handle_event::<R, RNG, N>(mac, radio, rng, buf, retransmit_buf, event)
            }
            State::SendingData(s) => s.handle_event::<R, N>(mac, radio, event),
            State::WaitingForRxWindow(s) => s.handle_event::<R, N>(mac, radio, event),
            State::WaitingForRx(s) => s.handle_event::<R, RNG, N, D, H>(
                mac,
                radio,
                rng,
                buf,
                retransmit_buf,
                handler,
                event,
                dl,
            ),
            State::WaitingForRetransmitTimeout(s) => {
                s.handle_event::<R, RNG, N>(mac, radio, rng, retransmit_buf, event)
            }
        }
    }
}

#[derive(Copy, Clone)]
pub struct Idle;

impl Idle {
    pub(crate) fn handle_event<R: radio::PhyRxTx + Timings, RNG: RngCore, const N: usize>(
        self,
        mac: &mut Mac,
        radio: &mut R,
        rng: &mut RNG,
        buf: &mut RadioBuffer<N>,
        retransmit_buf: &mut RadioBuffer<N>,
        event: Event<'_, R>,
    ) -> (State, Result<Response, super::Error<R>>) {
        enum IntermediateResponse<R: radio::PhyRxTx> {
            RadioTx((Frame, radio::TxConfig, RxWindows, u32)),
            EarlyReturn(Result<Response, super::Error<R>>),
        }

        let response = match event {
            // tolerate unexpected timeout
            Event::Join(creds) => match mac.join_otaa::<RNG, N>(rng, creds, buf, None) {
                Err(e) => IntermediateResponse::EarlyReturn(Err(e.into())),
                Ok((tx_config, rx_windows, dev_nonce)) => IntermediateResponse::RadioTx((
                    Frame::Join,
                    tx_config,
                    rx_windows,
                    dev_nonce as u32,
                )),
            },
            Event::TimeoutFired => IntermediateResponse::EarlyReturn(Ok(Response::NoUpdate)),
            Event::RadioEvent(_radio_event) => {
                IntermediateResponse::EarlyReturn(Err(Error::RadioEventWhileIdle.into()))
            }
            Event::SendDataRequest(send_data) => {
                let tx_config = mac.send::<RNG, N>(rng, buf, &send_data);
                match tx_config {
                    Err(mac::Error::SessionExpired) => {
                        IntermediateResponse::EarlyReturn(Ok(Response::SessionExpired))
                    }
                    Err(e) => IntermediateResponse::EarlyReturn(Err(e.into())),
                    Ok((tx_config, rx_windows, fcnt_up)) => {
                        // Retain a copy of the built frame for NbTrans
                        // retransmissions; the radio buffer is reused for
                        // received packets.
                        retransmit_buf.clear();
                        retransmit_buf.extend_from_slice(buf.as_ref_for_read()).unwrap();
                        IntermediateResponse::RadioTx((Frame::Data, tx_config, rx_windows, fcnt_up))
                    }
                }
            }
        };
        match response {
            IntermediateResponse::EarlyReturn(response) => (State::Idle(self), response),
            IntermediateResponse::RadioTx((frame, tx_config, rx_windows, fcnt_up)) => {
                let frame_len = buf.as_ref_for_read().len();
                let event: radio::Event<'_, R> =
                    radio::Event::TxRequest(tx_config, buf.as_ref_for_read());
                match radio.handle_event(event) {
                    Ok(response) => {
                        // The nb device has no clock or measured airtime, so
                        // the frame estimate is what gets accounted.
                        let toa_ms =
                            frame_airtime_ms(&tx_config.rf.modulation, frame_len.min(255) as u8);
                        match frame {
                            Frame::Join => mac.account_join(&tx_config, None),
                            Frame::Data => mac.account_uplink(&tx_config, toa_ms, None),
                        }
                        match response {
                            // intermediate state where we wait for Join to complete sending
                            // allows for asynchronous sending
                            radio::Response::Txing => (
                                State::SendingData(SendingData { frame, rx_windows, fcnt_up }),
                                Ok(Response::UplinkSending(fcnt_up)),
                            ),
                            // directly jump to waiting for RxWindow
                            // allows for synchronous sending
                            radio::Response::TxDone(ms) => data_rxwindow1_timeout::<R, N>(
                                frame, rx_windows, fcnt_up, mac, radio, ms,
                            ),
                            _ => (State::Idle(self), Err(Error::UnexpectedRadioResponse.into())),
                        }
                    }
                    Err(e) => (State::Idle(self), Err(super::Error::Radio(e))),
                }
            }
        }
    }
}

#[derive(Copy, Clone)]
pub struct SendingData {
    frame: Frame,
    rx_windows: RxWindows,
    /// The FCntUp of the prepared uplink frame
    fcnt_up: u32,
}

impl SendingData {
    pub(crate) fn handle_event<R: radio::PhyRxTx + Timings, const N: usize>(
        self,
        mac: &mut Mac,
        radio: &mut R,
        event: Event<'_, R>,
    ) -> (State, Result<Response, super::Error<R>>) {
        match event {
            // we are waiting for the async tx to complete
            Event::RadioEvent(radio_event) => {
                // send the transmit request to the radio
                match radio.handle_event(radio_event) {
                    Ok(response) => {
                        match response {
                            // expect a complete transmit
                            radio::Response::TxDone(ms) => data_rxwindow1_timeout::<R, N>(
                                self.frame,
                                self.rx_windows,
                                self.fcnt_up,
                                mac,
                                radio,
                                ms,
                            ),
                            // anything other than TxComplete is unexpected
                            _ => {
                                panic!("SendingData: Unexpected radio response");
                            }
                        }
                    }
                    Err(e) => (State::SendingData(self), Err(super::Error::Radio(e))),
                }
            }
            // tolerate unexpected timeout
            Event::TimeoutFired => (State::SendingData(self), Ok(Response::NoUpdate)),
            // anything other than a RadioEvent is unexpected
            Event::Join(_) | Event::SendDataRequest(_) => {
                (self.into(), Err(Error::TxRequestDuringTx.into()))
            }
        }
    }
}

#[derive(Copy, Clone)]
pub struct WaitingForRxWindow {
    frame: Frame,
    rx_windows: RxWindows,
    window: Rx,
    fcnt_up: u32,
}

impl WaitingForRxWindow {
    pub(crate) fn handle_event<R: radio::PhyRxTx + Timings, const N: usize>(
        self,
        mac: &mut Mac,
        radio: &mut R,
        event: Event<'_, R>,
    ) -> (State, Result<Response, super::Error<R>>) {
        match event {
            // we are waiting for a Timeout
            Event::TimeoutFired => {
                let rf_config = self.rx_windows.get(&self.window.into());
                let window_start = mac.get_rx_delay(&self.frame, &self.window.into());
                // configure the radio for the RX
                match radio.handle_event(radio::Event::RxRequest(rf_config)) {
                    Ok(_) => {
                        let window_close: u32 = match self.window {
                            // RxWindow1 one must timeout before RxWindow2
                            Rx::_1(time) => {
                                let time_between_windows =
                                    mac.get_rx_delay(&self.frame, &Window::_2) - window_start;
                                if time_between_windows > radio.get_rx_window_duration_ms() {
                                    time + radio.get_rx_window_duration_ms()
                                } else {
                                    time + time_between_windows
                                }
                            }
                            // RxWindow2 can last however long
                            Rx::_2(time) => time + radio.get_rx_window_duration_ms(),
                        };
                        (
                            State::WaitingForRx(WaitingForRx {
                                frame: self.frame,
                                rx_windows: self.rx_windows,
                                window: self.window,
                                rf_config,
                                fcnt_up: self.fcnt_up,
                            }),
                            Ok(Response::TimeoutRequest(window_close)),
                        )
                    }
                    Err(e) => (State::WaitingForRxWindow(self), Err(super::Error::Radio(e))),
                }
            }
            Event::RadioEvent(_) => (
                State::WaitingForRxWindow(self),
                Err(Error::RadioEventWhileWaitingForRxWindow.into()),
            ),
            Event::Join(_) => (
                State::WaitingForRxWindow(self),
                Err(Error::NewSessionWhileWaitingForRxWindow.into()),
            ),
            Event::SendDataRequest(_) => (
                State::WaitingForRxWindow(self),
                Err(Error::SendDataWhileWaitingForRxWindow.into()),
            ),
        }
    }
}

#[derive(Copy, Clone)]
pub struct WaitingForRx {
    frame: Frame,
    rx_windows: RxWindows,
    window: Rx,
    rf_config: radio::RfConfig,
    fcnt_up: u32,
}

impl WaitingForRx {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_event<
        R: radio::PhyRxTx + Timings,
        RNG: RngCore,
        const N: usize,
        const D: usize,
        H: crate::DeviceHandler,
    >(
        self,
        mac: &mut Mac,
        radio: &mut R,
        rng: &mut RNG,
        buf: &mut RadioBuffer<N>,
        retransmit_buf: &mut RadioBuffer<N>,
        handler: &mut H,
        event: Event<'_, R>,
        dl: &mut Vec<Downlink, D>,
    ) -> (State, Result<Response, super::Error<R>>) {
        match event {
            // we are waiting for the async tx to complete
            Event::RadioEvent(radio_event) => {
                // send the transmit request to the radio
                match radio.handle_event(radio_event) {
                    Ok(response) => match response {
                        radio::Response::RxDone(quality) => {
                            // copy from radio buffer to mac buffer
                            buf.clear();
                            if let Err(()) =
                                buf.extend_from_slice(radio.get_received_packet().as_ref())
                            {
                                return (
                                    State::WaitingForRx(self),
                                    Err(Error::BufferTooSmall.into()),
                                );
                            }
                            let response = mac.handle_rx::<N, D>(
                                buf,
                                dl,
                                quality.snr(),
                                &self.rf_config,
                                handler,
                            );
                            // A frame the MAC does not take, such as one from
                            // another network, does not end the window.
                            if let mac::Response::NoUpdate = response {
                                return (State::WaitingForRx(self), Ok(Response::NoUpdate));
                            }
                            #[cfg(feature = "certification")]
                            if let mac::Response::UplinkStaged = response {
                                // Transmit the certification answer in place,
                                // like a regular uplink.
                                return self.answer_certification_uplink(
                                    buf,
                                    mac,
                                    radio,
                                    rng,
                                    retransmit_buf,
                                );
                            }
                            self.complete_or_retransmit(
                                response,
                                mac,
                                radio,
                                rng,
                                retransmit_buf,
                                handler,
                            )
                        }
                        _ => (State::WaitingForRx(self), Ok(Response::NoUpdate)),
                    },
                    Err(e) => (State::WaitingForRx(self), Err(super::Error::Radio(e))),
                }
            }
            Event::TimeoutFired => {
                if let Err(e) = radio.handle_event(radio::Event::CancelRx) {
                    return (State::WaitingForRx(self), Err(super::Error::Radio(e)));
                }

                match self.window {
                    Rx::_1(t1) => {
                        let time_between_windows = mac.get_rx_delay(&self.frame, &Window::_2)
                            - mac.get_rx_delay(&self.frame, &Window::_1);
                        let t2 = t1 + time_between_windows;
                        // TODO: jump to RxWindow2 if t2 == now
                        (
                            State::WaitingForRxWindow(WaitingForRxWindow {
                                frame: self.frame,
                                rx_windows: self.rx_windows,
                                window: Rx::_2(t2),
                                fcnt_up: self.fcnt_up,
                            }),
                            Ok(Response::TimeoutRequest(t2)),
                        )
                    }
                    // Timeout during second RxWindow: give up, or retransmit
                    // the frame while NbTrans allows it
                    Rx::_2(_) => {
                        let response = mac.rx2_complete(None);
                        self.complete_or_retransmit(
                            response,
                            mac,
                            radio,
                            rng,
                            retransmit_buf,
                            handler,
                        )
                    }
                }
            }
            Event::Join(_) => {
                (State::WaitingForRx(self), Err(Error::NewSessionWhileWaitingForRx.into()))
            }
            Event::SendDataRequest(_) => {
                (State::WaitingForRx(self), Err(Error::SendDataWhileWaitingForRx.into()))
            }
        }
    }

    /// Wait out RETRANSMIT_TIMEOUT after RX2, where NoAck and
    /// RetransmitConfirmed are produced.
    fn wait_after_rx2<R: radio::PhyRxTx + Timings, RNG: RngCore>(
        self,
        action: RetransmitTimeoutAction,
        radio: &R,
        rng: &mut RNG,
    ) -> (State, Result<Response, super::Error<R>>) {
        let until = self.window.start_ms()
            + radio.get_rx_window_duration_ms()
            + super::mac::retransmit_timeout_ms(rng);
        (
            State::WaitingForRetransmitTimeout(WaitingForRetransmitTimeout { action }),
            Ok(Response::TimeoutRequest(until)),
        )
    }

    /// Handle the outcome of a completed RX window (or an early exit, eg: an
    /// oversized downlink): if the MAC wants to retransmit the current frame
    /// (NbTrans), re-arm the radio with the retained copy; otherwise complete
    /// the uplink cycle.
    fn complete_or_retransmit<
        R: radio::PhyRxTx + Timings,
        RNG: RngCore,
        const N: usize,
        H: crate::DeviceHandler,
    >(
        self,
        response: mac::Response,
        mac: &mut Mac,
        radio: &mut R,
        rng: &mut RNG,
        retransmit_buf: &mut RadioBuffer<N>,
        handler: &mut H,
    ) -> (State, Result<Response, super::Error<R>>) {
        match response {
            mac::Response::Retransmit => {
                // Re-run the normal channel selection so retransmissions hop
                // frequencies as usual; the frame itself (and its FCntUp) is
                // unchanged.
                let (tx, rx_windows) = mac.retransmit_config::<RNG>(rng);
                let frame_len = retransmit_buf.as_ref_for_read().len();
                let event = radio::Event::TxRequest(tx, retransmit_buf.as_ref_for_read());
                match radio.handle_event(event) {
                    Ok(response) => {
                        mac.account_uplink(
                            &tx,
                            frame_airtime_ms(&tx.rf.modulation, frame_len.min(255) as u8),
                            None,
                        );
                        match response {
                            radio::Response::Txing => (
                                State::SendingData(SendingData {
                                    frame: self.frame,
                                    rx_windows,
                                    fcnt_up: self.fcnt_up,
                                }),
                                Ok(Response::UplinkSending(self.fcnt_up)),
                            ),
                            radio::Response::TxDone(ms) => data_rxwindow1_timeout::<R, N>(
                                self.frame,
                                rx_windows,
                                self.fcnt_up,
                                mac,
                                radio,
                                ms,
                            ),
                            _ => (
                                State::WaitingForRx(self),
                                Err(Error::UnexpectedRadioResponse.into()),
                            ),
                        }
                    }
                    Err(e) => (State::WaitingForRx(self), Err(super::Error::Radio(e))),
                }
            }
            // A confirmed repetition: wait RETRANSMIT_TIMEOUT before re-arming TX.
            mac::Response::RetransmitConfirmed => self.wait_after_rx2(
                RetransmitTimeoutAction::Retransmit(self.frame, self.fcnt_up),
                radio,
                rng,
            ),
            // NoAck: wait a random RETRANSMIT_TIMEOUT after RX2 closes, then
            // report it.
            mac::Response::NoAck => self.wait_after_rx2(RetransmitTimeoutAction::NoAck, radio, rng),
            #[cfg(feature = "certification")]
            mac::Response::DeviceHandler(event) => {
                match event {
                    mac::DeviceEvent::ResetDevice => {
                        // No store-backed 1.0.4 yet: drop the session and ask the
                        // application to reboot.
                        mac.reset(false);
                        handler.reboot();
                    }
                    mac::DeviceEvent::ResetMac => {
                        mac.reset(true);
                    }
                    _ => {
                        warn!("nb_device: ignoring certification device event");
                    }
                }
                (State::Idle(Idle), Ok(Response::RxComplete))
            }
            // Any other type of update indicates we are done receiving.
            // Change to Idle
            r => (State::Idle(Idle), Ok(r.into())),
        }
    }

    /// Handle a certification request received in an RX window: the answer is a regular
    /// uplink, so prepare it exactly like a data uplink (arming NbTrans retransmission)
    /// and transmit it in place; it opens its own RX windows.
    #[cfg(feature = "certification")]
    fn answer_certification_uplink<R: radio::PhyRxTx + Timings, RNG: RngCore, const N: usize>(
        self,
        buf: &mut RadioBuffer<N>,
        mac: &mut Mac,
        radio: &mut R,
        rng: &mut RNG,
        retransmit_buf: &mut RadioBuffer<N>,
    ) -> (State, Result<Response, super::Error<R>>) {
        let (tx, rx_windows, fcnt_up) = match mac.certification_setup_send::<RNG, N>(rng, buf) {
            Ok(v) => v,
            Err(mac::Error::SessionExpired) => {
                return (State::Idle(Idle), Ok(Response::SessionExpired));
            }
            Err(e) => return (State::WaitingForRx(self), Err(e.into())),
        };
        // Retain the answer so it can be retransmitted per NbTrans (the radio
        // buffer is reused for reception).
        retransmit_buf.clear();
        retransmit_buf.extend_from_slice(buf.as_ref_for_read()).unwrap();
        let frame_len = retransmit_buf.as_ref_for_read().len();
        let event = radio::Event::TxRequest(tx, retransmit_buf.as_ref_for_read());
        match radio.handle_event(event) {
            Ok(response) => {
                // Account answer airtime
                mac.account_uplink(
                    &tx,
                    frame_airtime_ms(&tx.rf.modulation, frame_len.min(255) as u8),
                    None,
                );
                match response {
                    radio::Response::Txing => (
                        State::SendingData(SendingData { frame: self.frame, rx_windows, fcnt_up }),
                        Ok(Response::UplinkSending(fcnt_up)),
                    ),
                    radio::Response::TxDone(ms) => data_rxwindow1_timeout::<R, N>(
                        self.frame, rx_windows, fcnt_up, mac, radio, ms,
                    ),
                    _ => (State::WaitingForRx(self), Err(Error::UnexpectedRadioResponse.into())),
                }
            }
            Err(e) => (State::WaitingForRx(self), Err(super::Error::Radio(e))),
        }
    }
}

/// What an elapsed RETRANSMIT_TIMEOUT authorizes.
#[derive(Copy, Clone)]
enum RetransmitTimeoutAction {
    /// Report the missing ACK.
    NoAck,
    /// Transmit the next copy.
    Retransmit(Frame, u32),
}

#[derive(Copy, Clone)]
pub struct WaitingForRetransmitTimeout {
    action: RetransmitTimeoutAction,
}

impl WaitingForRetransmitTimeout {
    pub(crate) fn handle_event<R: radio::PhyRxTx + Timings, RNG: RngCore, const N: usize>(
        self,
        mac: &mut Mac,
        radio: &mut R,
        rng: &mut RNG,
        retransmit_buf: &mut RadioBuffer<N>,
        event: Event<'_, R>,
    ) -> (State, Result<Response, super::Error<R>>) {
        match event {
            Event::TimeoutFired => match self.action {
                RetransmitTimeoutAction::NoAck => (State::Idle(Idle), Ok(Response::NoAck)),
                RetransmitTimeoutAction::Retransmit(frame, fcnt_up) => {
                    // Re-select the channel; the frame itself is unchanged.
                    let (tx, rx_windows) = mac.retransmit_config::<RNG>(rng);
                    let frame_len = retransmit_buf.as_ref_for_read().len();
                    let event = radio::Event::TxRequest(tx, retransmit_buf.as_ref_for_read());
                    match radio.handle_event(event) {
                        Ok(response) => {
                            // Account retransmit airtime
                            mac.account_uplink(
                                &tx,
                                frame_airtime_ms(&tx.rf.modulation, frame_len.min(255) as u8),
                                None,
                            );
                            match response {
                                radio::Response::Txing => (
                                    State::SendingData(SendingData { frame, rx_windows, fcnt_up }),
                                    Ok(Response::UplinkSending(fcnt_up)),
                                ),
                                radio::Response::TxDone(ms) => data_rxwindow1_timeout::<R, N>(
                                    frame, rx_windows, fcnt_up, mac, radio, ms,
                                ),
                                _ => {
                                    (State::Idle(Idle), Err(Error::UnexpectedRadioResponse.into()))
                                }
                            }
                        }
                        Err(e) => (State::Idle(Idle), Err(super::Error::Radio(e))),
                    }
                }
            },
            Event::RadioEvent(_) => {
                (self.into(), Err(Error::RadioEventWhileWaitingForRetransmitTimeout.into()))
            }
            Event::Join(_) => {
                (self.into(), Err(Error::NewSessionWhileWaitingForRetransmitTimeout.into()))
            }
            Event::SendDataRequest(_) => {
                (self.into(), Err(Error::SendDataWhileWaitingForRetransmitTimeout.into()))
            }
        }
    }
}

#[derive(Copy, Clone, Debug)]
enum Rx {
    _1(u32),
    _2(u32),
}

impl Rx {
    /// Start of the window, in milliseconds.
    fn start_ms(self) -> u32 {
        match self {
            Rx::_1(t) | Rx::_2(t) => t,
        }
    }
}

fn data_rxwindow1_timeout<R: radio::PhyRxTx + Timings, const N: usize>(
    frame: Frame,
    rx_windows: RxWindows,
    fcnt_up: u32,
    mac: &mut Mac,
    radio: &mut R,
    timestamp_ms: u32,
) -> (State, Result<Response, super::Error<R>>) {
    let delay = mac.get_rx_delay(&frame, &Window::_1);
    let t1 = (delay as i32 + timestamp_ms as i32 + radio.get_rx_window_offset_ms()) as u32;
    (
        State::WaitingForRxWindow(WaitingForRxWindow {
            frame,
            rx_windows,
            window: Rx::_1(t1),
            fcnt_up,
        }),
        Ok(Response::TimeoutRequest(t1)),
    )
}
