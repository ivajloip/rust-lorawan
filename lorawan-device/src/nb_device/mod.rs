//! A non-blocking LoRaWAN device implementation which uses an explicitly defined state machine
//! for driving the protocol state against pin and timer events. Depends on a non-async radio
//! implementation.
use super::radio::RadioBuffer;
use super::*;
use crate::nb_device::radio::PhyRxTx;
use mac::{Mac, SendData};

pub(crate) mod state;

pub mod radio;
#[cfg(test)]
mod test;

type TimestampMs = u32;

pub struct Device<R, RNG, const N: usize, const D: usize = 1, H = ()>
where
    R: PhyRxTx + Timings,
    RNG: RngCore,
{
    state: State,
    /// Whether the last prepared uplink dropped non-empty application data.
    payload_dropped: bool,
    handler: H,
    shared: Shared<R, RNG, N, D>,
}

impl<R, RNG, const N: usize, const D: usize> Device<R, RNG, N, D>
where
    R: PhyRxTx + Timings,
    RNG: RngCore,
{
    pub fn new(region: region::Configuration, radio: R, rng: RNG) -> Device<R, RNG, N, D> {
        Self::new_with_handler((), region, radio, rng)
    }
}

impl<R, RNG, const N: usize, const D: usize, H> Device<R, RNG, N, D, H>
where
    R: PhyRxTx + Timings,
    RNG: RngCore,
    H: DeviceHandler,
{
    pub fn new_with_handler(
        handler: H,
        region: region::Configuration,
        radio: R,
        rng: RNG,
    ) -> Device<R, RNG, N, D, H> {
        let modulation_support = radio.modulation_support();
        Device {
            state: State::default(),
            payload_dropped: false,
            handler,
            shared: Shared {
                radio,
                rng,
                tx_buffer: RadioBuffer::new(),
                retransmit_buffer: RadioBuffer::new(),
                mac: Mac::new(region, R::MAX_RADIO_POWER, R::ANTENNA_GAIN, modulation_support),
                downlink: Vec::new(),
            },
        }
    }

    pub fn join(&mut self, join_mode: JoinMode) -> Result<Response, Error<R>> {
        match join_mode {
            JoinMode::OTAA { deveui, appeui, appkey } => {
                self.handle_event(Event::Join(NetworkCredentials::new(appeui, deveui, appkey)))
            }
            JoinMode::ABP { devaddr, appskey, nwkskey } => {
                self.shared.mac.join_abp(nwkskey, appskey, devaddr);
                Ok(Response::JoinSuccess)
            }
        }
    }

    pub fn get_radio(&mut self) -> &mut R {
        &mut self.shared.radio
    }

    pub fn get_datarate(&mut self) -> region::DR {
        self.shared.mac.configuration.data_rate
    }

    /// Set the data rate being used by this device. This overrides the region default.
    ///
    /// ADR has to be disabled first, see [`set_adr`](Self::set_adr). The data rate
    /// is then kept across joins, limited to what the default channels support.
    pub fn set_datarate(
        &mut self,
        datarate: region::DR,
    ) -> core::result::Result<(), SetDatarateError> {
        // TODO: Check whether radio supports selected datarate
        self.shared.mac.set_datarate(datarate)
    }

    /// Whether Adaptive Data Rate (ADR) is enabled.
    pub fn get_adr(&self) -> bool {
        self.shared.mac.configuration.adr_enabled
    }

    /// Enable or disable Adaptive Data Rate (ADR). Enabled by default.
    ///
    /// Enabling it again hands the data rate back to the network and forgets
    /// one set with [`set_datarate`](Self::set_datarate).
    pub fn set_adr(&mut self, enabled: bool) {
        self.shared.mac.configuration.set_adr(enabled);
        if !enabled && let Some(session) = self.shared.mac.get_session_mut() {
            session.adr_ack_cnt = 0;
        }
    }

    pub fn ready_to_send_data(&self) -> bool {
        matches!(&self.state, State::Idle(_)) && self.shared.mac.is_joined()
    }

    /// Send data on a given port with the expected confirmation.
    ///
    /// The returned `Response` may be a `TimeoutRequest` that the application
    /// must wait for before passing `Event::TimeoutFired` to `handle_event`.
    ///
    /// After the last confirmed attempt, the stack waits `RETRANSMIT_TIMEOUT`
    /// before reporting `Response::NoAck`. The next uplink can start as soon as
    /// `send` returns `NoAck`.
    ///
    /// If pending MAC answers do not fit in FOpts, they are sent automatically in
    /// FPort 0 and the application payload is dropped. Call
    /// [`take_payload_dropped`](Self::take_payload_dropped) after `send` to check
    /// whether non-empty application data was dropped.
    pub fn send(&mut self, data: &[u8], fport: u8, confirmed: bool) -> Result<Response, Error<R>> {
        self.handle_event(Event::SendDataRequest(SendData { data, fport, confirmed }))
    }

    pub fn get_fcnt_up(&self) -> Option<u32> {
        self.shared.mac.get_fcnt_up()
    }

    pub fn get_session(&self) -> Option<&mac::Session> {
        self.shared.mac.get_session()
    }

    pub fn set_session(&mut self, s: mac::Session) {
        self.shared.mac.set_session(s)
    }

    pub fn get_session_keys(&self) -> Option<mac::SessionKeys> {
        self.shared.mac.get_session_keys()
    }

    pub fn take_downlink(&mut self) -> Option<Downlink> {
        self.shared.downlink.pop()
    }

    /// Return whether the last prepared uplink dropped non-empty application
    /// data, and clear the status.
    ///
    /// Application data is dropped when pending MAC answers do not fit in FOpts
    /// and are sent automatically in FPort 0 instead.
    pub fn take_payload_dropped(&mut self) -> bool {
        let dropped = self.payload_dropped;
        self.payload_dropped = false;
        dropped
    }

    /// The GPS time provided by the network in the last `DeviceTimeAns`
    /// downlink MAC command, if any. Clears the stored value.
    pub fn take_device_time(&mut self) -> Option<mac::DeviceTime> {
        self.shared.mac.take_device_time()
    }

    /// Ask the network to provide its GPS time.
    ///
    /// Queues a `DeviceTimeReq` uplink MAC command, which is transmitted in the next
    /// uplink's FOpts.
    /// Networks response can be retrieved via [`take_device_time`](Self::take_device_time).
    pub fn request_device_time(&mut self) -> Result<(), Error<R>> {
        self.shared.mac.add_uplink(lorawan::maccommandcreator::DeviceTimeReqCreator::new())?;
        Ok(())
    }

    /// The link check answer provided by the network in the last
    /// `LinkCheckAns` downlink MAC command, if any. Clears the stored value.
    pub fn take_link_check_answer(&mut self) -> Option<mac::LinkCheckAnswer> {
        self.shared.mac.take_link_check_answer()
    }

    /// Ask the network to check the link.
    ///
    /// Queues a `LinkCheckReq` uplink MAC command, which is transmitted in the
    /// next uplink's FOpts.
    /// Network's response can be retrieved via
    /// [`take_link_check_answer`](Self::take_link_check_answer).
    pub fn request_link_check(&mut self) -> Result<(), Error<R>> {
        self.shared.mac.add_uplink(lorawan::maccommandcreator::LinkCheckReqCreator::new())?;
        Ok(())
    }

    pub fn handle_event(&mut self, event: Event<'_, R>) -> Result<Response, Error<R>> {
        let send_request = matches!(&event, Event::SendDataRequest(_));
        let (new_state, result) = self.state.handle_event::<R, RNG, N, D, H>(
            &mut self.shared.mac,
            &mut self.shared.radio,
            &mut self.shared.rng,
            &mut self.shared.tx_buffer,
            &mut self.shared.retransmit_buffer,
            &mut self.shared.downlink,
            &mut self.handler,
            event,
        );
        self.state = new_state;
        if send_request {
            self.payload_dropped = self.shared.mac.take_payload_dropped();
        }
        result
    }
}

pub(crate) struct Shared<R: PhyRxTx + Timings, RNG: RngCore, const N: usize, const D: usize> {
    pub(crate) radio: R,
    pub(crate) rng: RNG,
    pub(crate) tx_buffer: RadioBuffer<N>,
    /// Copy of the frame built for the current uplink, retained so that NbTrans
    /// retransmissions can resend the exact same bytes (same FCntUp, ADRACKReq
    /// bit and MAC commands) after the radio buffer is reused for reception.
    pub(crate) retransmit_buffer: RadioBuffer<N>,
    pub(crate) mac: Mac,
    pub(crate) downlink: Vec<Downlink, D>,
}

#[derive(Debug)]
pub enum Response {
    NoUpdate,
    TimeoutRequest(TimestampMs),
    JoinRequestSending,
    JoinSuccess,
    NoJoinAccept,
    UplinkSending(mac::FcntUp),
    DownlinkReceived(mac::FcntDown),
    NoAck,
    ReadyToSend,
    SessionExpired,
    RxComplete,
}

#[derive(Debug)]
pub enum Error<R: PhyRxTx> {
    Radio(R::PhyError),
    State(state::Error),
    Mac(mac::Error),
}

impl<R: PhyRxTx> From<mac::Error> for Error<R> {
    fn from(mac_error: mac::Error) -> Error<R> {
        Error::Mac(mac_error)
    }
}

pub enum Event<'a, R>
where
    R: PhyRxTx,
{
    Join(NetworkCredentials),
    SendDataRequest(SendData<'a>),
    RadioEvent(radio::Event<'a, R>),
    TimeoutFired,
}

impl<R> core::fmt::Debug for Event<'_, R>
where
    R: PhyRxTx,
{
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let event = match self {
            Event::Join(_) => "Join",
            Event::SendDataRequest(_) => "SendDataRequest",
            Event::RadioEvent(_) => "RadioEvent",
            Event::TimeoutFired => "TimeoutFired",
        };
        write!(f, "lorawan_device::Event::{event}")
    }
}
