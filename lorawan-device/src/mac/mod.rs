//! LoRaWAN MAC layer implementation written as a non-async state machine (leveraged by `async_device` and `nb_device`).
//! Manages state internally while providing client with transmit and receive frequencies, while writing to and
//! decrypting from send and receive buffers.

use crate::radio::ModulationSupport;
use crate::{
    AppSKey, DeviceHandler, Downlink, NwkSKey, SetDatarateError,
    nvm::PersistentIdentity,
    radio::{self, RadioBuffer, RfConfig, RxConfig, RxMode},
    region,
};
use heapless::Vec;
use lora_modulation::Modulation;
use lorawan::maccommands::SerializableMacCommand;
use lorawan::parser::DevAddr;
use lorawan::types::DR;

pub type FcntDown = u32;
pub type FcntUp = u32;

mod session;
use rand_core::RngCore;
pub use session::{Session, SessionKeys};

mod otaa;
pub use otaa::NetworkCredentials;

use crate::async_device;
use crate::nb_device;

pub(crate) mod uplink;

#[cfg(feature = "certification")]
pub(crate) mod certification;
#[cfg(feature = "multicast")]
pub(crate) mod multicast;
pub(crate) mod scheduler;

#[derive(Copy, Clone, Debug)]
pub(crate) enum Frame {
    Join,
    Data,
}

#[derive(Copy, Clone, Debug)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub(crate) enum Window {
    _1,
    _2,
}

/// RF configurations for the RX1 and RX2 windows of an uplink, derived at TX time from the
/// channel and datarate actually used for the transmission. Binding the windows to the uplink by
/// value (instead of recalling the TX channel from region state at RX time) guarantees the
/// windows match the transmission even if MAC state changes in between.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub(crate) struct RxWindows {
    pub(crate) rx1: RfConfig,
    pub(crate) rx2: RfConfig,
}

impl RxWindows {
    pub(crate) fn get(&self, window: &Window) -> RfConfig {
        match window {
            Window::_1 => self.rx1,
            Window::_2 => self.rx2,
        }
    }

    pub(crate) fn rx_config(&self, buffer_ms: u32, window: &Window) -> RxConfig {
        RxConfig { rf: self.get(window), mode: RxMode::Single { ms: buffer_ms } }
    }
}

#[derive(Debug, PartialEq, Clone, Copy)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
/// LoRaWAN Session and Network Configurations
pub struct Configuration {
    pub(crate) data_rate: region::DR,
    pub(crate) rx1_delay: u32,
    join_accept_delay1: u32,
    join_accept_delay2: u32,

    pub(crate) tx_power: Option<u8>,
    pub(crate) rx1_dr_offset: u8,
    pub(crate) rx2_data_rate: Option<DR>,
    pub(crate) rx2_frequency: Option<u32>,
    /// When true, uplinks set the FCtrl ADR bit so the network may manage
    /// data rate and TX power via LinkADRReq.
    pub(crate) adr_enabled: bool,
    /// Application-selected ADR setting, reapplied after network resets.
    pub(crate) adr_override: Option<bool>,
    /// Application-selected data rate, reapplied after network resets while
    /// ADR is disabled.
    pub(crate) data_rate_override: Option<DR>,
    /// Number of transmissions of each uplink (LoRaWAN 1.0.4 NbTrans), set by
    /// the network via LinkADRReq: 1..=15 transmissions per FCntUp. Defaults
    /// to 1 (no retransmission).
    pub(crate) nb_trans: u8,
}

impl Configuration {
    /// Default network parameters for a fresh join.
    fn default_for_region(region: &region::Configuration) -> Self {
        Self {
            data_rate: region.get_default_datarate(),
            rx1_delay: region::constants::RECEIVE_DELAY1,
            rx1_dr_offset: 0,
            join_accept_delay1: region::constants::JOIN_ACCEPT_DELAY1,
            join_accept_delay2: region::constants::JOIN_ACCEPT_DELAY2,
            rx2_data_rate: None,
            rx2_frequency: None,
            tx_power: None,
            adr_enabled: true,
            adr_override: None,
            data_rate_override: None,
            nb_trans: 1,
        }
    }

    fn reset(&mut self, region: &region::Configuration) {
        let adr_override = self.adr_override;
        let data_rate_override = self.data_rate_override;
        *self = Self::default_for_region(region);
        self.adr_override = adr_override;
        self.data_rate_override = data_rate_override;
        if let Some(enabled) = adr_override {
            self.adr_enabled = enabled;
        }
        // The reset restored the default channels, which may not support the
        // application's data rate: use the highest one they do.
        if !self.adr_enabled
            && let Some(datarate) = data_rate_override
            && let Some(datarate) =
                region.highest_supported_datarate(&region.channel_mask_get(), datarate)
        {
            self.data_rate = datarate;
        }
    }

    /// Apply an ADR setting chosen by the application or by the certification
    /// protocol. Enabling ADR hands the data rate back to the network.
    pub(crate) fn set_adr(&mut self, enabled: bool) {
        self.adr_enabled = enabled;
        self.adr_override = Some(enabled);
        if enabled {
            self.data_rate_override = None;
        }
    }
}

/// Restore the region's default channels and reset the MAC network parameters.
/// The caller applies any Join-Accept overrides (RXDelay, RX2DataRate,
/// RX1DROffset) and CFList afterwards.
fn reset_network(region: &mut region::Configuration, configuration: &mut Configuration) {
    region.reset();
    configuration.reset(region);
}

pub(crate) struct Mac {
    pub configuration: Configuration,
    pub region: region::Configuration,
    board_eirp: BoardEirp,
    /// Modulations supported by radio
    modulation_support: ModulationSupport,
    state: State,
    /// Whether the last prepared uplink dropped non-empty application data.
    payload_dropped: bool,
    /// 1.0.4 join anti-replay counters; `None` keeps the 1.0.2 behavior (random
    /// DevNonce, no JoinNonce check). Set only when a persistent store backs them.
    identity: Option<PersistentIdentity>,
    /// The uplink scheduler, keeping track of the join airtime budget and
    /// storing the pending package answers.
    pub(crate) scheduler: scheduler::Scheduler,
    #[cfg(feature = "certification")]
    certification: certification::Certification,
    #[cfg(feature = "multicast")]
    pub multicast: multicast::Multicast,
}

struct BoardEirp {
    max_power: u8,
    antenna_gain: i8,
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum State {
    Joined(Session),
    Otaa(otaa::Otaa),
    Unjoined,
}

#[derive(Debug)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub enum Error {
    NotJoined,
    /// The persisted DevNonce counter reached `u16::MAX`; this identity can no longer join.
    /// TR001 (Remedy #2) has the device switch to another JoinEUI at this point; that is
    /// not supported yet.
    DevNonceExhausted,
    /// FCntUp counter has reached 0xFFFF_FFFF, no further uplinks can be prepared.
    SessionExpired,
    /// A duty-cycle backoff is still pending. Wait `remaining_ms` before the
    /// next transmission.
    DutyCycleBackoff {
        remaining_ms: u32,
    },
    #[cfg(feature = "multicast")]
    Multicast(multicast::Error),
}

pub struct SendData<'a> {
    pub data: &'a [u8],
    pub fport: u8,
    pub confirmed: bool,
}

/// Length of a Join-Request frame
const JOIN_REQUEST_LEN: u8 = 23;

/// The airtime in ms of a `frame_len`-byte LoRaWAN frame (MHDR through MIC)
/// at the given modulation settings, rounded up.
pub(crate) fn frame_airtime_ms(modulation: &Modulation, frame_len: u8) -> u32 {
    modulation.time_on_air_us(frame_len).div_ceil(1000) as u32
}

pub(crate) type Result<T = ()> = core::result::Result<T, Error>;

impl Mac {
    pub(crate) fn new(
        region: region::Configuration,
        max_power: u8,
        antenna_gain: i8,
        modulation_support: ModulationSupport,
    ) -> Self {
        let configuration = Configuration::default_for_region(&region);
        Self {
            board_eirp: BoardEirp { max_power, antenna_gain },
            region,
            modulation_support,
            state: State::Unjoined,
            payload_dropped: false,
            identity: None,
            configuration,
            scheduler: scheduler::Scheduler::new(),
            #[cfg(feature = "certification")]
            certification: certification::Certification::new(),
            #[cfg(feature = "multicast")]
            multicast: multicast::Multicast::new(),
        }
    }

    /// Prepare the radio buffer with transmitting a join request frame and provides the radio
    /// configuration for the transmission along with the RX window configurations bound to it.
    pub(crate) fn join_otaa<RNG: RngCore, const N: usize>(
        &mut self,
        rng: &mut RNG,
        credentials: NetworkCredentials,
        buf: &mut RadioBuffer<N>,
        now_ms: Option<u64>,
    ) -> Result<(radio::TxConfig, RxWindows, u16)> {
        // A fresh join starts a new cycle and drops any stale interval.
        if !matches!(self.state, State::Otaa(_)) {
            self.region.start_join_cycle();
            self.scheduler.start_join_cycle();
        }
        let join_datarate = self.region.get_join_datarate();
        // Refusal must not consume a channel-walk step.
        self.region.snapshot_selection();
        let (mut tx_config, tx_channel) =
            self.region.create_tx_config(rng, join_datarate, &Frame::Join, None);
        tx_config.adjust_power(self.board_eirp.max_power, self.board_eirp.antenna_gain);
        // The wait is the greatest of the band budget, the join-phase
        // budget (TS001 Table 56) and the retry interval.
        let band = self.region.duty_cycle_band(tx_config.rf.frequency);
        let toa_ms = frame_airtime_ms(&tx_config.rf.modulation, JOIN_REQUEST_LEN);
        if let Some(remaining_ms) = band
            .and_then(|b| self.scheduler.band_wait_ms(b, toa_ms, now_ms))
            .max(self.scheduler.join_wait_ms(toa_ms, now_ms))
            .max(self.scheduler.join_retry_wait_ms(rng, now_ms))
        {
            debug!("join backoff: {} ms remaining (toa {} ms)", remaining_ms, toa_ms);
            self.region.restore_selection();
            return Err(Error::DutyCycleBackoff { remaining_ms });
        }

        let mut otaa = otaa::Otaa::new(credentials);
        // With a persistent identity the DevNonce is the monotonic counter. The caller
        // commits the increment to the store before transmitting.
        let next_dev_nonce = match self.identity.as_mut() {
            Some(id) if id.dev_nonce == u16::MAX => return Err(Error::DevNonceExhausted),
            Some(id) => {
                let n = id.dev_nonce;
                id.dev_nonce += 1;
                Some(n)
            }
            None => None,
        };
        let dev_nonce = otaa.prepare_buffer::<RNG, N>(rng, next_dev_nonce, buf);
        self.state = State::Otaa(otaa);
        Ok((tx_config, self.rx_windows(&tx_channel), dev_nonce))
    }

    /// Join via ABP. This does not transmit a join request frame, but instead sets the session.
    pub(crate) fn join_abp(&mut self, nwkskey: NwkSKey, appskey: AppSKey, devaddr: DevAddr) {
        self.state = State::Joined(Session::new(nwkskey, appskey, devaddr));
    }

    /// Join via ABP. This does not transmit a join request frame, but instead sets the session.
    pub(crate) fn set_session(&mut self, session: Session) {
        self.state = State::Joined(session);
    }

    /// Account a completed uplink transmission of `toa_ms` to its channel's band budget.
    pub(crate) fn account_uplink(
        &mut self,
        tx_config: &radio::TxConfig,
        toa_ms: u32,
        now_ms: Option<u64>,
    ) {
        if let Some(band) = self.region.duty_cycle_band(tx_config.rf.frequency) {
            self.scheduler.account_band(band, toa_ms, now_ms);
        }
    }

    /// Account an attempted Join-Request. The airtime is derived from the
    /// frame length and the modulation properties in `tx_config`, and is
    /// charged to the join-phase budget and to the band of the chosen
    /// channel.
    pub(crate) fn account_join(&mut self, tx_config: &radio::TxConfig, now_ms: Option<u64>) {
        let toa_ms = frame_airtime_ms(&tx_config.rf.modulation, JOIN_REQUEST_LEN);
        self.scheduler.account_join_budget(toa_ms, now_ms);
        if let Some(band) = self.region.duty_cycle_band(tx_config.rf.frequency) {
            self.scheduler.account_band(band, toa_ms, now_ms);
        }
    }

    /// How long to wait (ms) before `toa_ms` of airtime on the band of
    /// `tx_config` fits its budget.
    ///
    /// `None` means the transmission may start now.
    pub(crate) fn duty_cycle_wait_ms(
        &mut self,
        tx_config: &radio::TxConfig,
        toa_ms: u32,
        now_ms: Option<u64>,
    ) -> Option<u32> {
        self.region
            .duty_cycle_band(tx_config.rf.frequency)
            .and_then(|band| self.scheduler.band_wait_ms(band, toa_ms, now_ms))
    }

    /// Prepare the radio buffer for transmitting a data frame and provide the radio configuration
    /// for the transmission. Returns an error if the device is not joined.
    pub(crate) fn send<RNG: RngCore, const N: usize>(
        &mut self,
        rng: &mut RNG,
        buf: &mut RadioBuffer<N>,
        send_data: &SendData<'_>,
        now_ms: Option<u64>,
    ) -> Result<(radio::TxConfig, RxWindows, FcntUp)> {
        // Check whether device is joined and session isn't expired
        match &self.state {
            State::Unjoined | State::Otaa(_) => return Err(Error::NotJoined),
            State::Joined(session) if session.fcnt_up_exhausted() => {
                return Err(Error::SessionExpired);
            }
            State::Joined(_) => {}
        }
        let max_mac_payload_len =
            self.region.get_max_payload_length(self.configuration.data_rate, false, false);
        // The duty-cycle check runs before the frame is prepared: a refusal
        // consumes no FCntUp and no walk step, so the uplink can be retried
        // as-is.
        self.region.snapshot_selection();

        // A pending package answer replaces the application data, so
        // estimate whichever frame is actually sent. Any non-zero FPort
        // gives the same length.
        let frame_len = match self.scheduler.pending_package_answer_len() {
            Some(len) => {
                Self::estimated_frame_len(1, len, self.pending_mac_commands(), max_mac_payload_len)
            }
            None => Self::estimated_frame_len(
                send_data.fport,
                send_data.data.len(),
                self.pending_mac_commands(),
                max_mac_payload_len,
            ),
        };
        let toa_ms = self.data_airtime_ms(frame_len);
        debug!("uplink airtime estimate: {} bytes -> {} ms", frame_len.min(255), toa_ms);
        let (tx_config, rx_windows) = self.tx_config_and_windows(rng, toa_ms, now_ms);
        let band = self.region.duty_cycle_band(tx_config.rf.frequency);
        if let Some(wait_ms) = band.and_then(|b| self.scheduler.band_wait_ms(b, toa_ms, now_ms)) {
            // The selection skips the bands the frame does not fit in, so
            // none has room: the uplink can go out when the first one does.
            let remaining_ms = self
                .region
                .shortest_band_wait(self.configuration.data_rate, &|b| {
                    self.scheduler.band_wait_ms(b, toa_ms, now_ms)
                })
                .map_or(wait_ms, |shortest| shortest.min(wait_ms));
            debug!("duty-cycle backoff: {} ms remaining (toa {} ms)", remaining_ms, toa_ms);
            self.region.restore_selection();
            return Err(Error::DutyCycleBackoff { remaining_ms });
        }
        // A pending package answer is sent on this uplink, in the order of
        // priority, replacing the application uplink:
        // - certification on FPort 224
        // - multicast setup on FPort 200 (default)
        match self.take_pending_package_uplink() {
            Some((fport, data)) => {
                let answer = SendData { fport, data: data.as_ref(), confirmed: false };
                let (fcnt, _) = self.prepare_frame::<N>(&answer, buf, max_mac_payload_len)?;
                // The requested data is not sent.
                self.payload_dropped = !send_data.data.is_empty();
                Ok((tx_config, rx_windows, fcnt))
            }
            None => {
                self.payload_dropped = false;
                let (fcnt, payload_dropped) =
                    self.prepare_frame::<N>(send_data, buf, max_mac_payload_len)?;
                self.payload_dropped = payload_dropped;
                Ok((tx_config, rx_windows, fcnt))
            }
        }
    }

    /// The queued uplink MAC command bytes (empty when not joined).
    fn pending_mac_commands(&self) -> &[u8] {
        match &self.state {
            State::Joined(session) => session.uplink.mac_commands(),
            _ => &[],
        }
    }

    /// The airtime (ms) of a `frame_len` byte frame at the configured data
    /// rate, which is the rate of every data uplink in the regions that
    /// have duty-cycle bands.
    fn data_airtime_ms(&self, frame_len: usize) -> u32 {
        let datarate = self
            .region
            .get_datarate(self.configuration.data_rate as u8)
            .expect("the data rate is in the region's table");
        frame_airtime_ms(&datarate.modulation, frame_len.min(255) as u8)
    }

    /// The number of bytes the prepared uplink frame occupies on air,
    /// from the same payload plan the builder uses.
    fn estimated_frame_len(
        fport: u8,
        data_len: usize,
        mac_commands: &[u8],
        max_mac_payload_len: u8,
    ) -> usize {
        let (keep_app_payload, mac_commands_len) =
            session::uplink_payload_plan(fport != 0, mac_commands, max_mac_payload_len);
        if keep_app_payload {
            // MHDR + FHDR (incl. FOpts) + FPort + data + MIC.
            13 + mac_commands.len() + data_len
        } else if mac_commands_len == 0 {
            // MHDR + FHDR + MIC: no payload at all.
            12
        } else {
            // MHDR + FHDR + FPort(0) + FRMPayload + MIC.
            13 + mac_commands_len
        }
    }

    /// Take the pending package answer uplink, if any.
    /// Certification (FPort 224) takes priority over multicast setup (FPort 200).
    fn take_pending_package_uplink(&mut self) -> Option<(u8, heapless::Vec<u8, 256>)> {
        #[cfg(feature = "certification")]
        if let Some(data) = self.scheduler.take_due_certification() {
            return Some((certification::CERTIFICATION_PORT, data));
        }
        #[cfg(feature = "multicast")]
        if let Some(data) = self.scheduler.take_due_multicast_setup() {
            return Some((self.multicast.remote_setup_port(), data));
        }
        None
    }

    /// Check whether a package answer is pending
    pub(crate) fn has_pending_package_answer(&self) -> bool {
        self.scheduler.has_pending_package_answer()
    }

    /// Whether a downlink confirmation staged in an RXC listen is pending.
    /// This must be acknowledged right away, before the next regular uplink.
    pub(crate) fn has_pending_immediate_ack(&self) -> bool {
        matches!(&self.state,
            State::Joined(session)
                if session.uplink.confirms_downlink() && session.uplink.immediate_ack())
    }

    /// Prepare a data uplink frame for `send_data` into `buf`. Consumes the next
    /// FCntUp and returns it with whether the application payload was dropped.
    fn prepare_frame<const N: usize>(
        &mut self,
        send_data: &SendData<'_>,
        buf: &mut RadioBuffer<N>,
        max_mac_payload_len: u8,
    ) -> Result<(FcntUp, bool)> {
        match &mut self.state {
            State::Joined(session) => {
                let fcnt = session.prepare_buffer::<N>(
                    send_data,
                    buf,
                    &self.configuration,
                    max_mac_payload_len,
                )?;
                let payload_dropped = session.take_payload_dropped();
                // Data uplinks and package answers participate in NbTrans
                // retransmission.
                session.retransmissions = 1;
                Ok((fcnt, payload_dropped))
            }
            State::Otaa(_) => Err(Error::NotJoined),
            State::Unjoined => Err(Error::NotJoined),
        }
    }

    /// Whether the last prepared uplink dropped non-empty application data.
    pub(crate) fn take_payload_dropped(&mut self) -> bool {
        let dropped = self.payload_dropped;
        self.payload_dropped = false;
        dropped
    }

    /// The GPS time provided in the last `DeviceTimeAns` downlink MAC command,
    /// if any. Clears the stored value.
    pub(crate) fn take_device_time(&mut self) -> Option<DeviceTime> {
        match &mut self.state {
            State::Joined(session) => session.take_device_time(),
            State::Otaa(_) | State::Unjoined => None,
        }
    }

    /// The link check answer provided in the last `LinkCheckAns` downlink MAC
    /// command, if any. Clears the stored value.
    pub(crate) fn take_link_check_answer(&mut self) -> Option<LinkCheckAnswer> {
        match &mut self.state {
            State::Joined(session) => session.take_link_check_answer(),
            State::Otaa(_) | State::Unjoined => None,
        }
    }

    /// Prepare the radio configuration and RX windows for a NbTrans
    /// retransmission of the current uplink. The frame itself (and its
    /// FCntUp) is unchanged; the region's normal channel selection is run
    /// again so that retransmissions hop frequencies as usual.
    pub(crate) fn retransmit_config<RNG: RngCore>(
        &mut self,
        rng: &mut RNG,
        frame_len: usize,
        now_ms: Option<u64>,
    ) -> (radio::TxConfig, RxWindows) {
        let toa_ms = self.data_airtime_ms(frame_len);
        self.tx_config_and_windows(rng, toa_ms, now_ms)
    }

    /// Channel selection, TX power, and RX windows for the next data
    /// transmission, derived together so the windows match the channel
    /// actually used.
    fn tx_config_and_windows<RNG: RngCore>(
        &mut self,
        rng: &mut RNG,
        toa_ms: u32,
        now_ms: Option<u64>,
    ) -> (radio::TxConfig, RxWindows) {
        let band_free =
            |band: &region::DutyCycleBand| self.scheduler.band_available(band, toa_ms, now_ms);
        let (mut tx_config, tx_channel) = self.region.create_tx_config(
            rng,
            self.configuration.data_rate,
            &Frame::Data,
            Some(&band_free),
        );
        tx_config.adjust_power(
            self.configuration.tx_power.unwrap_or(self.board_eirp.max_power),
            self.board_eirp.antenna_gain,
        );
        (tx_config, self.rx_windows(&tx_channel))
    }

    /// Set the data rate used for data uplinks, after validating it.
    pub(crate) fn set_datarate(
        &mut self,
        datarate: DR,
    ) -> core::result::Result<(), SetDatarateError> {
        if self.configuration.adr_enabled {
            return Err(SetDatarateError::AdrEnabled);
        }
        let supported = self.region.certified_datarates(self.modulation_support, false)
            & (1u16 << datarate as u8)
            != 0;
        if !supported {
            return Err(SetDatarateError::UnsupportedDataRate);
        }
        let channel_mask = self.region.channel_mask_get();
        if !self.region.channel_mask_validate(&channel_mask, Some(datarate)) {
            return Err(SetDatarateError::NoEnabledChannel);
        }
        self.configuration.data_rate = datarate;
        self.configuration.data_rate_override = Some(datarate);
        Ok(())
    }

    pub(crate) fn add_uplink<M: SerializableMacCommand>(&mut self, cmd: M) -> Result<()> {
        match &mut self.state {
            State::Joined(session) => {
                session.uplink.add_mac_command(cmd);
                Ok(())
            }
            State::Otaa(_) => Err(Error::NotJoined),
            State::Unjoined => Err(Error::NotJoined),
        }
    }

    /// Send the pending certification uplink on this uplink (no requested data).
    #[cfg(feature = "certification")]
    pub(crate) fn certification_setup_send<RNG: RngCore, const N: usize>(
        &mut self,
        rng: &mut RNG,
        buf: &mut RadioBuffer<N>,
    ) -> Result<(radio::TxConfig, RxWindows, FcntUp)> {
        // No requested data: the pending package answer is sent instead.
        let empty = SendData { fport: 0, data: &[], confirmed: false };
        self.send::<RNG, N>(rng, buf, &empty, None)
    }

    pub(crate) fn get_rx_delay(&self, frame: &Frame, window: &Window) -> u32 {
        match frame {
            Frame::Join => match window {
                Window::_1 => self.configuration.join_accept_delay1,
                Window::_2 => self.configuration.join_accept_delay2,
            },
            Frame::Data => match window {
                Window::_1 => self.configuration.rx1_delay,
                // RECEIVE_DELAY2 is not configurable. LoRaWAN 1.0.3 Section 5.7:
                // "The second reception slot opens one second after the first reception slot."
                Window::_2 => self.configuration.rx1_delay + 1000,
            },
        }
    }

    /// Handles a received RF frame. Returns None is unparseable, fails decryption, or fails MIC
    /// verification. Upon successful join, provides Response::JoinSuccess. Upon successful data
    /// rx, provides Response::DownlinkReceived. User must take the downlink from vec for
    /// application data.
    pub(crate) fn handle_rx<const N: usize, const D: usize>(
        &mut self,
        buf: &mut RadioBuffer<N>,
        dl: &mut Vec<Downlink, D>,
        snr: i8,
        rf_config: &RfConfig,
        handler: &impl DeviceHandler,
    ) -> Response {
        let response = match &mut self.state {
            State::Joined(session) => session.handle_rx::<N, D>(
                &mut self.region,
                &mut self.configuration,
                #[cfg(feature = "certification")]
                &mut self.certification,
                #[cfg(feature = "multicast")]
                &mut self.multicast,
                #[cfg(any(feature = "certification", feature = "multicast"))]
                &mut self.scheduler,
                buf,
                dl,
                rf_config.max_payload_len,
                snr,
                false,
                handler,
                self.modulation_support,
            ),
            State::Otaa(otaa) => {
                if let Some(session) = otaa.handle_rx::<N>(
                    &mut self.region,
                    &mut self.configuration,
                    self.identity.as_mut(),
                    buf,
                    self.modulation_support,
                ) {
                    self.state = State::Joined(session);
                    // A successful join resets the join budget.
                    self.scheduler.complete_join();
                    Response::JoinSuccess
                } else {
                    Response::NoUpdate
                }
            }
            State::Unjoined => Response::NoUpdate,
        };
        #[cfg(feature = "certification")]
        let response = self.apply_device_event(response);
        response
    }

    /// Stack side of the certification requests that outlive the session layer, run
    /// before the event reaches the application. DutFPort224DisableReq closes the port
    /// for good and then counts as a DutResetReq. The identity changed, and the caller
    /// persists it before acting on the event.
    #[cfg(feature = "certification")]
    fn apply_device_event(&mut self, response: Response) -> Response {
        match response {
            Response::DeviceHandler(DeviceEvent::DisableFPort224) => {
                self.disable_certification();
                Response::DeviceHandler(DeviceEvent::ResetDevice)
            }
            response => response,
        }
    }

    /// Drop the running MAC state. With `keep_identity`, the durable join counters and
    /// FPort 224 state are retained; otherwise the stack returns to the state it was
    /// constructed in: the identity and the application's ADR choice are cleared, and
    /// certification and multicast go back to their defaults.
    #[cfg(feature = "certification")]
    pub(crate) fn reset(&mut self, keep_identity: bool) {
        self.state = State::Unjoined;
        self.payload_dropped = false;
        // Drop the pending package answers with the session.
        self.scheduler.reset();
        reset_network(&mut self.region, &mut self.configuration);
        if !keep_identity {
            self.configuration = Configuration::default_for_region(&self.region);
            self.identity = None;
            self.certification = certification::Certification::new();
            self.scheduler.set_duty_cycle_enforcement(true);
            #[cfg(feature = "multicast")]
            {
                self.multicast = multicast::Multicast::new();
            }
        }
    }

    /// Close FPort 224 for good: certification downlinks become ordinary application
    /// data. Recorded in the identity so a store keeps it across reboots.
    #[cfg(feature = "certification")]
    pub(crate) fn disable_certification(&mut self) {
        self.certification.set_port_disabled(true);
        if let Some(identity) = self.identity.as_mut() {
            identity.fport224_disabled = true;
        }
    }

    #[cfg(feature = "certification")]
    pub(crate) fn certification_enabled(&self) -> bool {
        !self.certification.port_disabled()
    }

    /// Handles a received RF frame during RXC window. Returns None if unparseable, fails decryption,
    /// or fails MIC verification. Upon successful data rx, provides Response::DownlinkReceived.
    /// User must later call `take_downlink()` on the device to get the application data.
    #[cfg(feature = "class-c")]
    pub(crate) fn handle_rxc<const N: usize, const D: usize>(
        &mut self,
        buf: &mut RadioBuffer<N>,
        dl: &mut Vec<Downlink, D>,
        snr: i8,
        rf_config: &RfConfig,
        handler: &impl DeviceHandler,
    ) -> Result<Response> {
        let response = match &mut self.state {
            State::Joined(session) => session.handle_rx::<N, D>(
                &mut self.region,
                &mut self.configuration,
                #[cfg(feature = "certification")]
                &mut self.certification,
                #[cfg(feature = "multicast")]
                &mut self.multicast,
                #[cfg(any(feature = "certification", feature = "multicast"))]
                &mut self.scheduler,
                buf,
                dl,
                rf_config.max_payload_len,
                snr,
                true,
                handler,
                self.modulation_support,
            ),
            State::Otaa(_) => return Err(Error::NotJoined),
            State::Unjoined => return Err(Error::NotJoined),
        };
        #[cfg(feature = "certification")]
        let response = self.apply_device_event(response);
        Ok(response)
    }

    pub(crate) fn rx2_complete(&mut self, now_ms: Option<u64>) -> Response {
        match &mut self.state {
            State::Joined(session) => session.rx2_complete(
                &mut self.configuration,
                &mut self.region,
                self.modulation_support,
            ),
            State::Otaa(otaa) => {
                let response = otaa.rx2_complete();
                // A failed join attempt starts the retransmission interval.
                if matches!(response, Response::NoJoinAccept) {
                    self.scheduler.record_join_failure(now_ms);
                }
                response
            }
            State::Unjoined => Response::NoUpdate,
        }
    }

    /// Stop the current uplink's retransmissions as an exhausted NbTrans
    /// would: the frame is finalized and the terminal response reported.
    pub(crate) fn end_retransmissions(&mut self) -> Response {
        match &mut self.state {
            State::Joined(session) => session.finalize_frame(
                &mut self.configuration,
                &mut self.region,
                self.modulation_support,
            ),
            State::Otaa(_) | State::Unjoined => Response::NoUpdate,
        }
    }

    pub(crate) fn get_session_keys(&self) -> Option<SessionKeys> {
        match &self.state {
            State::Joined(session) => session.get_session_keys(),
            State::Otaa(_) => None,
            State::Unjoined => None,
        }
    }

    pub(crate) fn get_session(&self) -> Option<&Session> {
        match &self.state {
            State::Joined(session) => Some(session),
            State::Otaa(_) => None,
            State::Unjoined => None,
        }
    }

    pub(crate) fn get_session_mut(&mut self) -> Option<&mut Session> {
        match &mut self.state {
            State::Joined(session) => Some(session),
            State::Otaa(_) => None,
            State::Unjoined => None,
        }
    }

    pub(crate) fn is_joined(&self) -> bool {
        matches!(&self.state, State::Joined(_))
    }

    pub(crate) fn get_fcnt_up(&self) -> Option<FcntUp> {
        match &self.state {
            State::Joined(session) => Some(session.fcnt_up),
            State::Otaa(_) => None,
            State::Unjoined => None,
        }
    }

    pub(crate) fn set_identity(&mut self, identity: PersistentIdentity) {
        #[cfg(feature = "certification")]
        {
            self.certification.set_port_disabled(identity.fport224_disabled);
            self.certification.set_lorawan_version(certification::LORAWAN_VERSION_1_0_4);
        }
        self.identity = Some(identity);
    }

    pub(crate) fn identity(&self) -> Option<&PersistentIdentity> {
        self.identity.as_ref()
    }

    /// Build the RfConfig for a window given its frequency and datarate, handling possibly
    /// unsupported datarates by falling back to the RX2 datarate.
    fn build_rf_config(&self, frequency: u32, dr: DR, tx_dr: DR, window: &Window) -> RfConfig {
        let datarate = match self.region.get_datarate(dr as u8) {
            Some(d) => d,
            None => {
                warn!("Unsupported DR: {:?} (TX DR: {:?}, Window: {:?})", dr, tx_dr, window);
                self.region
                    .get_datarate(self.region.get_rx_datarate(
                        tx_dr,
                        self.configuration.rx1_dr_offset,
                        &Window::_2,
                    ) as u8)
                    .unwrap()
            }
        };

        RfConfig {
            frequency,
            modulation: datarate.modulation,
            max_payload_len: datarate.max_mac_payload_size,
        }
    }

    /// Build the RX2 RfConfig, applying network-specific overrides.
    fn rx2_rf_config(&self, tx_dr: DR) -> RfConfig {
        // RX2 frequency override
        let frequency =
            self.configuration.rx2_frequency.unwrap_or_else(|| self.region.get_rx2_frequency());
        // RX2 datarate override
        let dr = self.configuration.rx2_data_rate.unwrap_or_else(|| {
            self.region.get_rx_datarate(tx_dr, self.configuration.rx1_dr_offset, &Window::_2)
        });
        self.build_rf_config(frequency, dr, tx_dr, &Window::_2)
    }

    /// Derive the RX1/RX2 window configurations for an uplink from the channel selection actually
    /// used to transmit it.
    fn rx_windows(&self, tx_channel: &region::TxChannel) -> RxWindows {
        let rx1_dr = self.region.get_rx_datarate(
            tx_channel.dr,
            self.configuration.rx1_dr_offset,
            &Window::_1,
        );
        RxWindows {
            rx1: self.build_rf_config(tx_channel.rx1_frequency, rx1_dr, tx_channel.dr, &Window::_1),
            rx2: self.rx2_rf_config(tx_channel.dr),
        }
    }

    #[cfg(feature = "class-c")]
    pub(crate) fn get_rxc_config(&self) -> RxConfig {
        RxConfig { rf: self.rx2_rf_config(self.configuration.data_rate), mode: RxMode::Continuous }
    }
}

/// GPS time provided by the network in a `DeviceTimeAns` downlink MAC
/// command, as the raw payload values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct DeviceTime {
    /// Seconds since the GPS epoch (1980-01-06 00:00:00 UTC).
    pub seconds: u32,
    /// Fractional second in 1/256 s increments.
    pub fraction: u8,
}

/// Link check answer provided by the network in a `LinkCheckAns` downlink MAC
/// command, as the raw payload values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct LinkCheckAnswer {
    /// Link margin in dB of the last successfully received `LinkCheckReq`.
    pub margin: u8,
    /// Number of gateways that received the last `LinkCheckReq`.
    pub gateway_count: u8,
}

#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
#[derive(Debug)]
pub(crate) enum Response {
    NoAck,
    SessionExpired,
    DownlinkReceived(FcntDown),
    NoJoinAccept,
    JoinSuccess,
    NoUpdate,
    RxComplete,
    /// Both RX windows expired without a downlink and NbTrans permits another
    /// transmission of the same frame (same FCntUp).
    Retransmit,
    /// Like `Retransmit`, but the repetition waits RETRANSMIT_TIMEOUT first
    /// (confirmed frame).
    RetransmitConfirmed,
    LinkCheckReq,
    DeviceTimeReq,
    /// A certification command prepared an answer and it'll be sent
    /// on next regular uplink (which throws away application data).
    #[cfg(feature = "certification")]
    UplinkStaged,
    #[cfg(feature = "certification")]
    DeviceHandler(DeviceEvent),
    #[cfg(feature = "multicast")]
    Multicast(multicast::Response),
}

#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
#[derive(Debug)]
#[cfg(feature = "certification")]
pub(crate) enum DeviceEvent {
    ResetDevice,
    /// Drop the current session, forcing an OTAA device to rejoin the network.
    ResetMac,
    TxPeriodicityChange {
        periodicity: Option<u16>,
    },
    /// DutFPort224DisableReq, seen by the session layer only; the MAC closes the port
    /// and reports it as `ResetDevice`.
    DisableFPort224,
}

impl From<Response> for nb_device::Response {
    fn from(r: Response) -> Self {
        match r {
            Response::SessionExpired => nb_device::Response::SessionExpired,
            Response::DownlinkReceived(fcnt) => nb_device::Response::DownlinkReceived(fcnt),
            Response::NoAck => nb_device::Response::NoAck,
            Response::NoJoinAccept => nb_device::Response::NoJoinAccept,
            Response::JoinSuccess => nb_device::Response::JoinSuccess,
            Response::NoUpdate => nb_device::Response::NoUpdate,
            Response::RxComplete => nb_device::Response::RxComplete,
            // Handled internally by the nb_device state machine.
            Response::Retransmit => unimplemented!(),
            Response::RetransmitConfirmed => unimplemented!(),
            Response::LinkCheckReq => unimplemented!(),
            Response::DeviceTimeReq => unimplemented!(),
            #[cfg(feature = "certification")]
            Response::UplinkStaged => unimplemented!(),
            #[cfg(feature = "certification")]
            Response::DeviceHandler(_) => unimplemented!(),
            #[cfg(feature = "multicast")]
            Response::Multicast(_) => unimplemented!(),
        }
    }
}

impl From<Response> for async_device::SendResponse {
    fn from(r: Response) -> async_device::SendResponse {
        match r {
            Response::SessionExpired => async_device::SendResponse::SessionExpired,
            Response::DownlinkReceived(fcnt) => async_device::SendResponse::DownlinkReceived(fcnt),
            Response::NoAck => async_device::SendResponse::NoAck,
            Response::RxComplete => async_device::SendResponse::RxComplete,
            #[cfg(feature = "multicast")]
            Response::Multicast(mc) => async_device::SendResponse::Multicast(mc.into()),
            r => panic!("Invalid async_device::SendResponse::from {:?}", r),
        }
    }
}

impl From<Response> for async_device::JoinResponse {
    fn from(r: Response) -> async_device::JoinResponse {
        match r {
            Response::NoJoinAccept => async_device::JoinResponse::NoJoinAccept,
            Response::JoinSuccess => async_device::JoinResponse::JoinSuccess,
            r => panic!("Invalid async_device::JoinResponse::from {:?}", r),
        }
    }
}

impl From<Response> for async_device::ListenResponse {
    fn from(r: Response) -> async_device::ListenResponse {
        match r {
            Response::SessionExpired => async_device::ListenResponse::SessionExpired,
            Response::DownlinkReceived(fcnt) => {
                async_device::ListenResponse::DownlinkReceived(fcnt)
            }
            #[cfg(feature = "multicast")]
            Response::Multicast(mc) => async_device::ListenResponse::Multicast(mc.into()),
            r => panic!("Invalid async_device::ListenResponse::from {:?}", r),
        }
    }
}

fn del_to_delay_ms(del: u8) -> u32 {
    match del {
        2..=15 => del as u32 * 1000,
        _ => region::constants::RECEIVE_DELAY1,
    }
}

/// Draw a random RETRANSMIT_TIMEOUT (1..=3 s) to wait after an
/// unacknowledged confirmed uplink before the next transmission.
pub(crate) fn retransmit_timeout_ms<G: RngCore>(rng: &mut G) -> u32 {
    use region::constants::{RETRANSMIT_TIMEOUT_MAX_MS, RETRANSMIT_TIMEOUT_MIN_MS};
    rng.next_u32() % (RETRANSMIT_TIMEOUT_MAX_MS - RETRANSMIT_TIMEOUT_MIN_MS + 1)
        + RETRANSMIT_TIMEOUT_MIN_MS
}
