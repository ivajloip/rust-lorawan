//! LoRaWAN device which uses async-await for driving the protocol state against pin and timer events,
//! allowing for asynchronous radio implementations. Requires the `async` feature.
use super::mac::{self, FcntDown, Frame, Mac, Window, frame_airtime_ms};
pub use super::{
    Downlink, JoinMode,
    mac::{NetworkCredentials, SendData, Session},
    region::{self, Region},
};
use heapless::Vec;
use rand_core::RngCore;

pub use crate::region::DR;
use crate::{
    DeviceHandler, SetDatarateError,
    nvm::{MAX_BLOB_LEN, NoNvm, NonVolatileStore, NvmRegion, PersistentIdentity},
    radio::{RadioBuffer, RfConfig, RxConfig},
    rng,
};

#[cfg(feature = "class-c")]
use self::radio::RxQuality;

pub mod radio;

#[cfg(feature = "embassy-time")]
mod embassy_time;
#[cfg(feature = "embassy-time")]
pub use embassy_time::EmbassyTimer;

#[cfg(feature = "multicast")]
use crate::mac::multicast;
#[cfg(feature = "multicast")]
use lorawan::default_crypto::DefaultCrypto;
#[cfg(feature = "multicast")]
pub use lorawan::{
    keys::{AppKey, AppSKey, GenAppKey, McAppSKey, McNetSKey, McRootKey},
    parser::McAddr,
};

#[cfg(feature = "multicast")]
#[derive(Debug, Clone, Copy)]
/// Multicast Groups range from 0 to 3.
pub enum McGroup {
    _0,
    _1,
    _2,
    _3,
}

#[cfg(test)]
mod test;

use self::radio::RxStatus;

/// Type representing a LoRaWAN capable device.
///
/// A device is bound to the following types:
/// - R: An asynchronous radio implementation
/// - T: An asynchronous timer implementation
/// - RNG: A random number generator implementation. An external RNG may be provided, or you may use a builtin PRNG by
///   providing a random seed
/// - N: The size of the radio buffer. Generally, this should be set to 256 to support the largest possible LoRa frames.
/// - D: The amount of downlinks that may be buffered. This is used to support Class C operation. See below for more.
///
/// Note that the const generics N and D are used to configure the size of the radio buffer and the number of downlinks
/// that may be buffered. The defaults are 256 and 1 respectively which should be fine for Class A devices. **For Class
/// C operation**, it is recommended to increase D to at least 2, if not 3. This is because during the RX1/RX2 windows
/// after a Class A transmit, it is possible to receive Class C downlinks (in additional to any RX1/RX2 responses!).
///
/// S is a user-supplied [`NonVolatileStore`], set via [`Device::restore`]. It enables the
/// LoRaWAN 1.0.4 join rules: a persisted monotonic DevNonce and JoinNonce replay protection.
/// The default [`NoNvm`] keeps the stack at LoRaWAN 1.0.2 with no persistence code compiled in.
pub struct Device<R, T, G, const N: usize = 256, const D: usize = 1, S = NoNvm, H = ()>
where
    R: radio::PhyRxTx + Timings,
    T: radio::Timer,
    G: RngCore,
    S: NonVolatileStore,
{
    radio: R,
    /// Access to provided (pseudo)-random number generator.
    pub rng: G,
    timer: T,
    mac: Mac,
    radio_buffer: RadioBuffer<N>,
    /// Copy of the frame built for the current uplink, retained so that NbTrans
    /// retransmissions can resend the exact same bytes (same FCntUp, ADRACKReq
    /// bit and MAC commands) after the radio buffer is reused for reception.
    retransmit_buffer: RadioBuffer<N>,
    downlink: Vec<Downlink, D>,
    /// Whether the last prepared uplink dropped non-empty application data.
    payload_dropped: bool,
    store: S,
    handler: H,
    /// Uplink periodicity requested through the certification protocol, in seconds.
    #[cfg(feature = "certification")]
    override_periodicity: Option<u16>,
    #[cfg(feature = "class-c")]
    class_c: bool,
}

#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
#[derive(Debug)]
pub enum Error<R> {
    Radio(R),
    Mac(mac::Error),
    /// A duty-cycle backoff is still pending. Wait `remaining_ms` before the
    /// next transmission.
    DutyCycleBackoff {
        remaining_ms: u32,
    },
    /// The non-volatile store failed a save that must complete before the stack can
    /// proceed (the DevNonce before a join request goes on the air).
    Nvm,
}

#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
#[derive(Debug)]
pub enum SendResponse {
    DownlinkReceived(FcntDown),
    SessionExpired,
    NoAck,
    RxComplete,
    #[cfg(feature = "multicast")]
    Multicast(MulticastResponse),
}

#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
#[derive(Debug)]
pub enum JoinResponse {
    JoinSuccess,
    NoJoinAccept,
}

#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
#[derive(Debug)]
pub enum ListenResponse {
    SessionExpired,
    DownlinkReceived(FcntDown),
    #[cfg(feature = "multicast")]
    Multicast(MulticastResponse),
}

#[cfg(feature = "multicast")]
#[derive(Debug)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub enum MulticastResponse {
    NewSession { group_id: u8 },
    SessionExpired { group_id: u8 },
    DownlinkReceived { group_id: u8, fcnt: FcntDown },
}

impl<R> From<mac::Error> for Error<R> {
    fn from(e: mac::Error) -> Self {
        match e {
            mac::Error::DutyCycleBackoff { remaining_ms } => {
                Error::DutyCycleBackoff { remaining_ms }
            }
            e => Error::Mac(e),
        }
    }
}

impl<R, T, const N: usize> Device<R, T, rng::Prng, N>
where
    R: radio::PhyRxTx + Timings,
    T: radio::Timer,
{
    /// Create a new [`Device`] by providing your own random seed. Using this method, [`Device`] will internally
    /// use an algorithmic PRNG. Depending on your use case, this may or may not be faster than using your own
    /// hardware RNG.
    ///
    /// # ⚠️Warning⚠️
    ///
    /// This function must **always** be called with a new randomly generated seed! **Never** call this function more
    /// than once using the same seed. Generate the seed using a true random number generator. Using the same seed will
    /// leave you vulnerable to replay attacks.
    pub fn new_with_seed(region: region::Configuration, radio: R, timer: T, seed: u64) -> Self {
        Device::new_with_seed_and_session(region, radio, timer, seed, None)
    }

    /// Create a new [`Device`] by providing your own random seed. Also optionally provide your own [`Session`].
    /// Using this method, [`Device`] will internally use an algorithmic PRNG to generate random numbers. Depending on
    /// your use case, this may or may not be faster than using your own hardware RNG.
    ///
    /// # ⚠️Warning⚠️
    ///
    /// This function must **always** be called with a new randomly generated seed! **Never** call this function more
    /// than once using the same seed. Generate the seed using a true random number generator. Using the same seed will
    /// leave you vulnerable to replay attacks.
    pub fn new_with_seed_and_session(
        region: region::Configuration,
        radio: R,
        timer: T,
        seed: u64,
        session: Option<Session>,
    ) -> Self {
        let rng = rng::Prng::new(seed);
        Device::new_with_session(region, radio, timer, rng, session)
    }
}

impl<R, T, const N: usize, const D: usize, S> Device<R, T, rng::Prng, N, D, S, ()>
where
    R: radio::PhyRxTx + Timings,
    T: radio::Timer,
    S: NonVolatileStore,
{
    /// Create a [`Device`] backed by a non-volatile store, like [`restore`](Device::restore), but let
    /// [`Device`] use an algorithmic PRNG seeded with `seed` instead of an external RNG.
    ///
    /// # ⚠️Warning⚠️
    ///
    /// This function must **always** be called with a new randomly generated seed! **Never** call this function more
    /// than once using the same seed. Generate the seed using a true random number generator.
    pub async fn restore_with_seed(
        region: region::Configuration,
        radio: R,
        timer: T,
        seed: u64,
        store: S,
    ) -> Result<Self, S::Error> {
        Device::restore(region, radio, timer, rng::Prng::new(seed), store).await
    }
}

impl<R, T, G, const N: usize, const D: usize> Device<R, T, G, N, D, NoNvm>
where
    R: radio::PhyRxTx + Timings,
    T: radio::Timer,
    G: RngCore,
{
    /// Create a new instance of [`Device`] with a RNG external to the LoRa chip. You must provide your own RNG
    /// implementing [`RngCore`].
    ///
    /// See also [`new_with_seed`](Device::new_with_seed) to let [`Device`] use a builtin PRNG by providing a random
    /// seed.
    pub fn new(region: region::Configuration, radio: R, timer: T, rng: G) -> Self {
        Self::new_with_session_and_handler((), region, radio, timer, rng, None)
    }

    /// Create a new [`Device`] and provide an optional [`Session`].
    pub fn new_with_session(
        region: region::Configuration,
        radio: R,
        timer: T,
        rng: G,
        session: Option<Session>,
    ) -> Self {
        Self::new_with_session_and_handler((), region, radio, timer, rng, session)
    }
}

impl<R, T, G, const N: usize, const D: usize, H> Device<R, T, G, N, D, NoNvm, H>
where
    R: radio::PhyRxTx + Timings,
    T: radio::Timer,
    G: RngCore,
    H: DeviceHandler,
{
    /// Create a [`Device`] with application device hooks and no store.
    pub fn new_with_handler(
        handler: H,
        region: region::Configuration,
        radio: R,
        timer: T,
        rng: G,
    ) -> Self {
        Self::new_with_session_and_handler(handler, region, radio, timer, rng, None)
    }

    /// Create a [`Device`] with application device hooks and an optional [`Session`].
    pub fn new_with_session_and_handler(
        handler: H,
        region: region::Configuration,
        radio: R,
        timer: T,
        rng: G,
        session: Option<Session>,
    ) -> Self {
        let mut mac =
            Mac::new(region, R::MAX_RADIO_POWER, R::ANTENNA_GAIN, radio.modulation_support());
        if let Some(session) = session {
            mac.set_session(session);
        }
        Self {
            handler,
            radio,
            rng,
            mac,
            radio_buffer: RadioBuffer::new(),
            retransmit_buffer: RadioBuffer::new(),
            timer,
            downlink: Vec::new(),
            payload_dropped: false,
            store: NoNvm,
            #[cfg(feature = "certification")]
            override_periodicity: None,
            #[cfg(feature = "class-c")]
            class_c: false,
        }
    }
}

impl<R, T, G, const N: usize, const D: usize, S> Device<R, T, G, N, D, S, ()>
where
    R: radio::PhyRxTx + Timings,
    T: radio::Timer,
    G: RngCore,
    S: NonVolatileStore,
{
    pub async fn restore(
        region: region::Configuration,
        radio: R,
        timer: T,
        rng: G,
        store: S,
    ) -> Result<Self, S::Error> {
        Self::restore_with_handler((), region, radio, timer, rng, store).await
    }
}

impl<R, T, G, const N: usize, const D: usize, S, H> Device<R, T, G, N, D, S, H>
where
    R: radio::PhyRxTx + Timings,
    T: radio::Timer,
    G: RngCore,
    S: NonVolatileStore,
    H: DeviceHandler,
{
    /// Create a [`Device`] backed by a non-volatile store, loading the persisted join
    /// counters. This is the only constructor for LoRaWAN 1.0.4 operation.
    ///
    /// A missing or corrupt identity blob means fresh counters. Only store access errors
    /// are returned. A corrupt identity blob restarts the DevNonce at 0, which a join
    /// server rejects until the counter passes its last value, so stores must write
    /// the identity atomically.
    pub async fn restore_with_handler(
        handler: H,
        region: region::Configuration,
        radio: R,
        timer: T,
        rng: G,
        mut store: S,
    ) -> Result<Self, S::Error> {
        let mut mac =
            Mac::new(region, R::MAX_RADIO_POWER, R::ANTENNA_GAIN, radio.modulation_support());
        reload_identity(&mut store, &mut mac).await?;
        Ok(Self {
            handler,
            radio,
            rng,
            mac,
            radio_buffer: RadioBuffer::new(),
            retransmit_buffer: RadioBuffer::new(),
            timer,
            downlink: Vec::new(),
            payload_dropped: false,
            store,
            #[cfg(feature = "certification")]
            override_periodicity: None,
            #[cfg(feature = "class-c")]
            class_c: false,
        })
    }

    /// Close FPort 224 for good, as the certification protocol's DutFPort224DisableReq
    /// does over the air: certification downlinks become ordinary application data. With
    /// a store the closed port survives reboots.
    #[cfg(feature = "certification")]
    pub async fn disable_certification(&mut self) -> Result<(), Error<R::PhyError>> {
        self.mac.disable_certification();
        persist_identity(&mut self.store, &self.mac).await
    }

    /// Whether FPort 224 downlinks are processed as certification commands. True on a
    /// fresh device.
    #[cfg(feature = "certification")]
    pub fn certification_enabled(&self) -> bool {
        self.mac.certification_enabled()
    }

    /// Uplink periodicity in seconds requested through the certification protocol,
    /// or `None` for the application's default.
    #[cfg(feature = "certification")]
    pub fn get_override_periodicity(&self) -> Option<u16> {
        self.override_periodicity
    }

    /// Enables Class C behavior. Note that Class C downlinks are not possible until a confirmed
    /// uplink is sent to the LNS.
    #[cfg(feature = "class-c")]
    pub fn enable_class_c(&mut self) {
        self.class_c = true;
    }

    /// Sets the port range for frames sent to multicast groups. Warning: this exclusively handles
    /// these frames in the multicast context and, therefore, unicast frames in this range will not
    /// be handled. Defaults to `201..=205`.
    #[cfg(feature = "multicast")]
    pub fn set_multicast_port_range(&mut self, range: core::ops::RangeInclusive<u8>) {
        self.mac.multicast.set_range(range);
    }

    /// Sets the port for remote multicast setup messages used to derive multicast session keys.
    /// Warning: this exclusively handles these frames in the multicast layer and other application
    /// frames on this port will be ignored. Defaults to `200`.
    #[cfg(feature = "multicast")]
    pub fn set_multicast_remote_setup_port(&mut self, port: u8) {
        self.mac.multicast.set_remote_setup_port(port);
    }

    #[cfg(feature = "multicast")]
    /// Set the McKEKey for multicast session key derivation by providing a McRootKey.
    pub fn set_multicast_ke_key(&mut self, mc_root_key: McRootKey) {
        let crypto = DefaultCrypto::new(mc_root_key.inner());
        let key = lorawan::keys::McKEKey::derive_from(&crypto);
        self.mac.multicast.mc_k_e_key = Some(key);
    }

    #[cfg(feature = "multicast")]
    /// In LoRaWAN 1.0.x, st the McKEKey for multicast session key derivation by providing an
    /// GenAppKey. The McRootKey is derived from this using `McRootKey = aes128_encrypt(GenAppKey, 0x00 | pad16) `
    /// and then the McKEKey is derived from the McRootKey.
    pub fn set_multicast_ke_key_from_gen_app_key(&mut self, key: GenAppKey) {
        let crypto = DefaultCrypto::new(key.inner());
        let mc_root_key = McRootKey::derive_from_gen_app_key(&crypto);
        self.set_multicast_ke_key(mc_root_key);
    }

    #[cfg(feature = "multicast")]
    /// In LoRaWAN 1.1.x, st the McKEKey for multicast session key derivation by providing an
    /// GenAppKey. The McRootKey is derived from this using `McRootKey = aes128_encrypt(AppKey, 0x20 | pad16) `
    /// and then the McKEKey is derived from the McRootKey.
    pub fn set_multicast_ke_key_from_app_key(&mut self, key: AppKey) {
        let crypto = DefaultCrypto::new(key.inner());
        let mc_root_key = McRootKey::derive_from_app_key(&crypto);
        self.set_multicast_ke_key(mc_root_key);
    }

    /// Sets a multicast session for this device for a specific group.
    #[cfg(feature = "multicast")]
    pub fn set_multicast_session(&mut self, group: McGroup, session: multicast::Session) {
        let index = match group {
            McGroup::_0 => 0,
            McGroup::_1 => 1,
            McGroup::_2 => 2,
            McGroup::_3 => 3,
        };
        self.mac.multicast.sessions[index] = Some(session);
    }

    /// Disables Class C behavior. Note that an uplink must be set for the radio to disable
    /// Class C listen.
    #[cfg(feature = "class-c")]
    pub fn disable_class_c(&mut self) {
        self.class_c = false;
    }

    pub fn get_session(&mut self) -> Option<&Session> {
        self.mac.get_session()
    }

    pub fn get_region(&mut self) -> &region::Configuration {
        &self.mac.region
    }

    pub fn get_radio(&mut self) -> &R {
        &self.radio
    }

    pub fn get_mut_radio(&mut self) -> &mut R {
        &mut self.radio
    }

    /// Retrieve the current data rate being used by this device.
    pub fn get_datarate(&mut self) -> DR {
        self.mac.configuration.data_rate
    }

    /// Set the data rate being used by this device. This overrides the region default.
    ///
    /// ADR has to be disabled first, see [`set_adr`](Self::set_adr). The data rate
    /// is then kept across joins, limited to what the default channels support.
    pub fn set_datarate(&mut self, datarate: DR) -> core::result::Result<(), SetDatarateError> {
        // TODO: Check whether radio supports selected datarate
        self.mac.set_datarate(datarate)
    }

    /// Whether Adaptive Data Rate (ADR) is enabled.
    ///
    /// When enabled, uplinks set the FCtrl ADR bit so the network may adjust
    /// data rate and TX power via LinkADRReq. ADRACKReq / DR backoff also run
    /// when connectivity is lost.
    pub fn get_adr(&self) -> bool {
        self.mac.configuration.adr_enabled
    }

    /// Enable or disable Adaptive Data Rate (ADR).
    ///
    /// ADR is enabled by default. Disable it for mobile devices or when the
    /// application manages data rate itself. Enabling it again hands the data
    /// rate back to the network and forgets one set with
    /// [`set_datarate`](Self::set_datarate).
    pub fn set_adr(&mut self, enabled: bool) {
        self.mac.configuration.set_adr(enabled);
        if !enabled && let Some(session) = self.mac.get_session_mut() {
            session.adr_ack_cnt = 0;
        }
    }

    /// Join the LoRaWAN network asynchronously. The returned future completes when
    /// the LoRaWAN network has been joined successfully, or an error has occurred.
    ///
    /// Repeatedly calling join using OTAA will result in a new LoRaWAN session to be created.
    ///
    /// Note that for a Class C enabled device, you must repeatedly send *confirmed* uplink until
    /// LoRaWAN Network Server (LNS) confirmation after joining.
    pub async fn join(&mut self, join_mode: &JoinMode) -> Result<JoinResponse, Error<R::PhyError>> {
        match join_mode {
            JoinMode::OTAA { deveui, appeui, appkey } => {
                let (tx_config, rx_windows, _) = self.mac.join_otaa::<G, N>(
                    &mut self.rng,
                    NetworkCredentials::new(*appeui, *deveui, *appkey),
                    &mut self.radio_buffer,
                    self.timer.now_ms().await,
                )?;

                // The DevNonce must be durable before the request goes on the air;
                // a reset after transmit would otherwise reuse it.
                persist_identity(&mut self.store, &self.mac).await?;

                // Transmit the join payload
                self.radio
                    .tx(tx_config, self.radio_buffer.as_ref_for_read())
                    .await
                    .map_err(Error::Radio)?;
                self.mac.account_join(&tx_config, self.timer.now_ms().await);

                // Receive join response within RX window
                self.timer.reset();
                let response = self.rx_downlink(&Frame::Join, &rx_windows).await?;
                if matches!(response, mac::Response::JoinSuccess) {
                    // The next join rejects an accept repeating this JoinNonce.
                    persist_identity(&mut self.store, &self.mac).await?;
                }
                Ok(response.into())
            }
            JoinMode::ABP { nwkskey, appskey, devaddr } => {
                self.mac.join_abp(*nwkskey, *appskey, *devaddr);
                Ok(JoinResponse::JoinSuccess)
            }
        }
    }

    /// Send data on a given port with the expected confirmation. If downlink data is provided, the
    /// data is copied into the provided byte slice.
    ///
    /// The returned future completes when the data have been sent successfully and downlink data,
    /// if any, is available by calling [`take_downlink`](Self::take_downlink).
    /// Response::DownlinkReceived indicates a downlink is available.
    ///
    /// When the network has set NbTrans > 1 via LinkADRReq (LoRaWAN 1.0.4), a frame that
    /// receives no downlink in RX1/RX2 is retransmitted automatically with the same FCntUp,
    /// up to NbTrans times (1..=15). Each retransmission is a full transmission with its
    /// own channel selection and RX1/RX2 windows, and a downlink in either window
    /// stops the retransmission. This also applies to uplinks the stack itself
    /// transmits (such as certification answer frames on FPort 224), which are
    /// followed by RX windows like any other uplink.
    ///
    /// After the last confirmed attempt, `send` waits `RETRANSMIT_TIMEOUT` before
    /// returning `SendResponse::NoAck`. In Class C mode the wait is spent listening
    /// for downlinks, so the device is not deaf during the wait. The next uplink can
    /// start as soon as `send` returns.
    ///
    /// In Class C mode, it is possible to get one or more downlinks and `Reponse::DownlinkReceived`
    /// maybe not even be indicated. It is recommended to call [`take_downlink`](Self::take_downlink)
    /// after `send` until it returns `None`.
    ///
    /// If pending MAC answers do not fit in FOpts, they are sent automatically in
    /// FPort 0 and the application payload is dropped. Call
    /// [`take_payload_dropped`](Self::take_payload_dropped) after `send` to check
    /// whether non-empty application data was dropped.
    pub async fn send(
        &mut self,
        data: &[u8],
        fport: u8,
        confirmed: bool,
    ) -> Result<SendResponse, Error<R::PhyError>> {
        // Prepare transmission buffer
        let (tx_config, rx_windows, _fcnt_up) = match self.mac.send::<G, N>(
            &mut self.rng,
            &mut self.radio_buffer,
            &SendData { data, fport, confirmed },
            self.timer.now_ms().await,
        ) {
            Ok(v) => v,
            // The FCntUp counter is full, no further uplink can be prepared.
            Err(mac::Error::SessionExpired) => return Ok(SendResponse::SessionExpired),
            Err(e) => return Err(e.into()),
        };
        self.payload_dropped = self.mac.take_payload_dropped();
        // Retain a copy of the built frame for potential NbTrans retransmissions
        self.retransmit_buffer.clear();
        self.retransmit_buffer.extend_from_slice(self.radio_buffer.as_ref_for_read()).unwrap();

        let response = self.run_uplink_cycle(tx_config, rx_windows).await?;
        Ok(match response {
            mac::Response::NoUpdate => SendResponse::RxComplete,
            response => response.into(),
        })
    }

    /// Run the complete uplink cycle of a frame staged in
    /// `retransmit_buffer`: transmit it, then run its RX windows and NbTrans
    /// retransmissions until the MAC reports a terminal response.
    ///
    /// A package answer or downlink confirmation staged during the cycle is
    /// sent right away as a regular uplink with its own RX windows.
    /// Cycle keeps track of the first response that application cares about.
    async fn run_uplink_cycle(
        &mut self,
        mut tx_config: radio::TxConfig,
        mut rx_windows: mac::RxWindows,
    ) -> Result<mac::Response, Error<R::PhyError>> {
        let mut reported: Option<mac::Response> = None;
        loop {
            let cycle = loop {
                // Transmit the (possibly replaced) frame
                let frame = self.retransmit_buffer.as_ref_for_read();
                let frame_len = frame.len();
                let toa_ms = frame_airtime_ms(&tx_config.rf.modulation, frame_len.min(255) as u8);
                self.radio.tx(tx_config, frame).await.map_err(Error::Radio)?;
                self.mac.account_uplink(&tx_config, toa_ms, self.timer.now_ms().await);

                // Wait for received data within window
                self.timer.reset();
                let response = self.rx_downlink(&Frame::Data, &rx_windows).await?;
                match response {
                    // NbTrans: the MAC will resend this frame with the same FCntUp
                    mac::Response::Retransmit => {
                        (tx_config, rx_windows) = self.mac.retransmit_config::<G>(
                            &mut self.rng,
                            frame_len,
                            self.timer.now_ms().await,
                        );
                    }
                    // Every repetition of a confirmed frame waits RETRANSMIT_TIMEOUT.
                    mac::Response::RetransmitConfirmed => {
                        let timeout_ms = mac::retransmit_timeout_ms(&mut self.rng);
                        debug!(
                            "Retransmitting confirmed frame; waiting {} ms before the next attempt.",
                            timeout_ms
                        );
                        // A downlink accepted during the wait (class C) ends the
                        // retransmission cycle.
                        if let Some(response) = self.retransmit_wait(timeout_ms).await? {
                            break response;
                        }
                        (tx_config, rx_windows) = self.mac.retransmit_config::<G>(
                            &mut self.rng,
                            frame_len,
                            self.timer.now_ms().await,
                        );
                    }
                    // A certification reset dropped the session mid-cycle.
                    mac::Response::NoUpdate => break mac::Response::NoUpdate,
                    response => {
                        // Wait for random RETRANSMIT_TIMEOUT before reporting a NoAck.
                        if matches!(response, mac::Response::NoAck) {
                            let timeout_ms = mac::retransmit_timeout_ms(&mut self.rng);
                            debug!(
                                "No ACK received; waiting {} ms before the next uplink.",
                                timeout_ms
                            );
                            if let Some(response) = self.retransmit_wait(timeout_ms).await? {
                                break response;
                            }
                        }
                        break response;
                    }
                }
                // Every retry reselects its channel, so each attempt is
                // checked against its own band budget.
                // A retry that no longer fits ends the cycle.
                if let Some(remaining_ms) =
                    self.mac.duty_cycle_wait_ms(&tx_config, toa_ms, self.timer.now_ms().await)
                {
                    debug!(
                        "duty-cycle backoff: {} ms remaining, ending the retransmissions",
                        remaining_ms
                    );
                    break self.mac.end_retransmissions();
                }
            };
            // Keep track of an earlier response
            reported = match (reported, cycle) {
                (None, mac::Response::NoUpdate) => None,
                (None, cycle) => Some(cycle),
                (reported, mac::Response::NoUpdate) => reported,
                (reported, _) => reported,
            };
            // A staged package answer or immediate ACK is sent right away.
            if !(self.mac.has_pending_package_answer() || self.mac.has_pending_immediate_ack()) {
                return Ok(reported.unwrap_or(mac::Response::NoUpdate));
            }
            let empty = SendData { data: &[], fport: 0, confirmed: false };
            let (forced_tx, forced_rx, _fcnt_up) = match self.mac.send::<G, N>(
                &mut self.rng,
                &mut self.radio_buffer,
                &empty,
                self.timer.now_ms().await,
            ) {
                Ok(v) => v,
                // The band budget cannot fit it yet: it stays pending and
                // goes out on a later uplink, keeping the application's
                // uplink result.
                Err(mac::Error::DutyCycleBackoff { remaining_ms }) => {
                    debug!(
                        "duty-cycle backoff: {} ms remaining, deferring the forced uplink",
                        remaining_ms
                    );
                    return Ok(reported.unwrap_or(mac::Response::NoUpdate));
                }
                Err(mac::Error::SessionExpired) => return Ok(mac::Response::SessionExpired),
                Err(e) => return Err(e.into()),
            };
            self.retransmit_buffer.clear();
            self.retransmit_buffer.extend_from_slice(self.radio_buffer.as_ref_for_read()).unwrap();
            (tx_config, rx_windows) = (forced_tx, forced_rx);
        }
    }

    /// Take the downlink data from the device. This is typically called after a
    /// `Response::DownlinkReceived` is returned from `send`. This call consumes the downlink
    /// data. If no downlink data is available, `None` is returned.
    pub fn take_downlink(&mut self) -> Option<Downlink> {
        self.downlink.pop()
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
        self.mac.take_device_time()
    }

    /// Ask the network to provide its GPS time
    ///
    /// Queues a `DeviceTimeReq` uplink MAC command, which is transmitted in the next
    /// uplink's FOpts.
    /// Networks response can be retrieved via [`take_device_time`](Self::take_device_time).
    pub fn request_device_time(&mut self) -> Result<(), Error<R::PhyError>> {
        self.mac.add_uplink(lorawan::maccommandcreator::DeviceTimeReqCreator::new())?;
        Ok(())
    }

    /// The link check answer provided by the network in the last
    /// `LinkCheckAns` downlink MAC command, if any. Clears the stored value.
    pub fn take_link_check_answer(&mut self) -> Option<mac::LinkCheckAnswer> {
        self.mac.take_link_check_answer()
    }

    /// Ask the network to check the link.
    ///
    /// Queues a `LinkCheckReq` uplink MAC command, which is transmitted in the
    /// next uplink's FOpts.
    /// Network's response can be retrieved via
    /// [`take_link_check_answer`](Self::take_link_check_answer).
    pub fn request_link_check(&mut self) -> Result<(), Error<R::PhyError>> {
        self.mac.add_uplink(lorawan::maccommandcreator::LinkCheckReqCreator::new())?;
        Ok(())
    }

    async fn window_complete(&mut self) -> Result<(), Error<R::PhyError>> {
        #[cfg(feature = "class-c")]
        if self.class_c {
            let rf_config = self.mac.get_rxc_config();
            return self.radio.setup_rx(rf_config).await.map_err(Error::Radio);
        }

        self.radio.low_power().await.map_err(Error::Radio)
    }

    #[cfg(not(feature = "class-c"))]
    async fn between_windows(
        &mut self,
        duration: u32,
    ) -> Result<Option<mac::Response>, Error<R::PhyError>> {
        self.radio.warm_sleep().await.map_err(Error::Radio)?;
        self.timer.at(duration.into()).await;
        Ok(None)
    }

    #[cfg(feature = "class-c")]
    async fn between_windows(
        &mut self,
        duration: u32,
    ) -> Result<Option<mac::Response>, Error<R::PhyError>> {
        use futures::pin_mut;

        if !self.class_c {
            self.radio.warm_sleep().await.map_err(Error::Radio)?;
            self.timer.at(duration.into()).await;
            return Ok(None);
        }

        // Class C listen while waiting for the window
        let rx_config = self.mac.get_rxc_config();
        debug!("Configuring RXC window with config {}.", rx_config);
        self.radio.setup_rx(rx_config).await.map_err(Error::Radio)?;
        let mut response = None;
        let timeout_fut = self.timer.at(duration.into());
        pin_mut!(timeout_fut);
        let mut maybe_timeout_fut = Some(timeout_fut);

        // Keep processing RF frames until the timeout fires
        while let Some(timeout_fut) = maybe_timeout_fut.take() {
            match rxc_listen_until_timeout(
                &mut self.radio,
                &mut self.radio_buffer,
                duration,
                timeout_fut,
            )
            .await
            {
                RxcWindowResponse::Rx(sz, q, timeout_fut) => {
                    debug!("RXC window received {} bytes.", sz);
                    self.radio_buffer.set_pos(sz);
                    let mac_response = self.mac.handle_rxc::<N, D>(
                        &mut self.radio_buffer,
                        &mut self.downlink,
                        q.snr(),
                        &rx_config.rf,
                        &self.handler,
                    )?;
                    match Self::handle_mac_response(
                        #[cfg(feature = "certification")]
                        &mut self.override_periodicity,
                        #[cfg(feature = "class-c")]
                        &mut self.class_c,
                        &mut self.radio_buffer,
                        &mut self.mac,
                        &mut self.radio,
                        &mut self.rng,
                        &mut self.store,
                        &mut self.handler,
                        mac_response,
                        Some(rx_config),
                    )
                    .await?
                    {
                        None => {
                            debug!("RXC frame was invalid.");
                        }
                        Some(r) => {
                            debug!("Valid RXC frame received.");
                            // avoid overwriting new multicast session response
                            #[cfg(feature = "multicast")]
                            if let Some(mac::Response::Multicast(
                                multicast::Response::NewSession { .. },
                            )) = response
                            {
                                continue;
                            }
                            response = Some(r);
                        }
                    }
                    maybe_timeout_fut = Some(timeout_fut);
                }
                RxcWindowResponse::Timeout(_) => return Ok(response),
            }
        }
        Ok(response)
    }

    /// Wait out a RETRANSMIT_TIMEOUT. A class C device listens in RXC during
    /// the wait (the radio must already be in RXC, see `window_complete`) and
    /// returns early with the response of an accepted downlink.
    async fn retransmit_wait(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<mac::Response>, Error<R::PhyError>> {
        #[cfg(feature = "class-c")]
        if self.class_c {
            use futures::pin_mut;
            let rx_config = self.mac.get_rxc_config();
            let timeout_fut = self.timer.delay_ms(u64::from(timeout_ms));
            pin_mut!(timeout_fut);
            let mut maybe_timeout_fut = Some(timeout_fut);
            while let Some(timeout_fut) = maybe_timeout_fut.take() {
                match rxc_listen_until_timeout(
                    &mut self.radio,
                    &mut self.radio_buffer,
                    timeout_ms,
                    timeout_fut,
                )
                .await
                {
                    RxcWindowResponse::Rx(sz, q, timeout_fut) => {
                        debug!("RXC window received {} bytes.", sz);
                        self.radio_buffer.set_pos(sz);
                        let mac_response = self.mac.handle_rxc::<N, D>(
                            &mut self.radio_buffer,
                            &mut self.downlink,
                            q.snr(),
                            &rx_config.rf,
                            &self.handler,
                        )?;
                        if let Some(response) = Self::handle_mac_response(
                            #[cfg(feature = "certification")]
                            &mut self.override_periodicity,
                            #[cfg(feature = "class-c")]
                            &mut self.class_c,
                            &mut self.radio_buffer,
                            &mut self.mac,
                            &mut self.radio,
                            &mut self.rng,
                            &mut self.store,
                            &mut self.handler,
                            mac_response,
                            Some(rx_config),
                        )
                        .await?
                        {
                            return Ok(Some(response));
                        }
                        // A confirmed downlink's ACK must go out right away;
                        // it supersedes the retransmission cycle.
                        if self.mac.has_pending_immediate_ack() {
                            return Ok(Some(mac::Response::RxComplete));
                        }
                        maybe_timeout_fut = Some(timeout_fut);
                    }
                    RxcWindowResponse::Timeout(_) => break,
                }
            }
            return Ok(None);
        }
        self.timer.delay_ms(u64::from(timeout_ms)).await;
        Ok(None)
    }

    /// Attempt to receive data within RX1 and RX2 windows. This function will populate the
    /// provided buffer with data if received.
    async fn rx_downlink(
        &mut self,
        frame: &Frame,
        rx_windows: &mac::RxWindows,
    ) -> Result<mac::Response, Error<R::PhyError>> {
        self.radio_buffer.clear();

        let rx1_rf = rx_windows.get(&Window::_1);
        let rx1_timing = self.radio.get_rx_window_timing(&rx1_rf);
        let rx1_start_delay =
            apply_window_offset(self.mac.get_rx_delay(frame, &Window::_1), rx1_timing.offset_ms);

        debug!("Starting RX1 in {} ms.", rx1_start_delay);
        // Sleep or listen in RXC.
        let _ = self.between_windows(rx1_start_delay).await?;

        // RX1
        let rx_config = rx_windows.rx_config(self.radio.get_rx_window_buffer(), &Window::_1);
        debug!("Configuring RX1 window with config {}.", rx_config);
        self.radio.setup_rx_window(rx_config, rx1_timing).await.map_err(Error::Radio)?;

        if let Some(response) = self.rx_listen(&rx_config.rf).await? {
            debug!("RX1 received {}", response);
            self.window_complete().await?;
            return Ok(response);
        }
        // No window_complete between RX1 and RX2: the radio keeps its
        // retained configuration through the gap so RX2 gets the fast warm
        // wake (class C instead returns to RXC listening right away).
        #[cfg(feature = "class-c")]
        if self.class_c {
            self.window_complete().await?;
        }

        let rx2_rf = rx_windows.get(&Window::_2);
        let rx2_timing = self.radio.get_rx_window_timing(&rx2_rf);
        let rx2_start_delay =
            apply_window_offset(self.mac.get_rx_delay(frame, &Window::_2), rx2_timing.offset_ms);
        debug!("RX1 did not receive anything. Awaiting RX2 for {} ms.", rx2_start_delay);
        // Sleep or listen in RXC.
        let _ = self.between_windows(rx2_start_delay).await?;

        // RX2
        let rx_config = rx_windows.rx_config(self.radio.get_rx_window_buffer(), &Window::_2);
        debug!("Configuring RX2 window with config {}.", rx_config);
        self.radio.setup_rx_window(rx_config, rx2_timing).await.map_err(Error::Radio)?;

        let response = self.rx_listen(&rx_config.rf).await?;
        self.window_complete().await?;
        if let Some(response) = response {
            debug!("RX2 received {}", response);
            return Ok(response);
        }
        debug!("RX2 did not receive anything.");
        Ok(self.mac.rx2_complete(self.timer.now_ms().await))
    }

    /// Helper function to handle MAC responses and perform common actions
    // Split borrows: the Class C listen loop holds a timer future across this call.
    #[allow(unused_variables, clippy::too_many_arguments)]
    async fn handle_mac_response(
        #[cfg(feature = "certification")] periodicity_override: &mut Option<u16>,
        #[cfg(feature = "class-c")] class_c: &mut bool,
        radio_buffer: &mut RadioBuffer<N>,
        mac: &mut Mac,
        radio: &mut R,
        rng: &mut G,
        store: &mut S,
        handler: &mut H,
        response: mac::Response,
        rx_config: Option<RxConfig>,
    ) -> Result<Option<mac::Response>, Error<R::PhyError>> {
        radio_buffer.clear();
        match response {
            mac::Response::NoUpdate => Ok(None),
            #[cfg(feature = "certification")]
            mac::Response::DeviceHandler(event) => {
                use mac::DeviceEvent;

                // The MAC may have closed FPort 224, which lives in the identity blob
                // and must be durable before the device acts on the event.
                persist_identity(store, mac).await?;
                match event {
                    DeviceEvent::ResetMac => {
                        mac.reset(true);
                        Ok(None)
                    }
                    DeviceEvent::ResetDevice => {
                        // Reset the stack and ask the application to reboot the MCU.
                        // The stack-side reset still applies when `reboot` is a
                        // no-op or deferred.
                        mac.reset(false);
                        reload_identity(store, mac).await.map_err(|_| Error::Nvm)?;
                        *periodicity_override = None;
                        #[cfg(feature = "class-c")]
                        {
                            *class_c = false;
                        }
                        handler.reboot();
                        Ok(None)
                    }
                    DeviceEvent::TxPeriodicityChange { periodicity } => {
                        *periodicity_override = periodicity;
                        Ok(None)
                    }
                    DeviceEvent::DisableFPort224 => {
                        // Event was already handled in MAC layer
                        // and translated into ResetDevice.
                        unreachable!()
                    }
                }
            }
            #[cfg(feature = "certification")]
            mac::Response::LinkCheckReq => {
                let _ = mac.add_uplink(lorawan::maccommandcreator::LinkCheckReqCreator::new());
                Ok(Some(mac.rx2_complete(None)))
            }
            #[cfg(feature = "certification")]
            mac::Response::DeviceTimeReq => {
                let _ = mac.add_uplink(lorawan::maccommandcreator::DeviceTimeReqCreator::new());
                Ok(Some(mac.rx2_complete(None)))
            }
            #[cfg(feature = "certification")]
            mac::Response::UplinkStaged => {
                // The answer stays pending and is sent on the next regular uplink.
                Ok(None)
            }
            #[cfg(feature = "multicast")]
            mac::Response::Multicast(response) => {
                // The setup answer is staged and sent on the next regular uplink.
                // Report the user-facing response, if any.
                if response.is_for_async_mc_response() {
                    Ok(Some(mac::Response::Multicast(response)))
                } else {
                    Ok(None)
                }
            }
            r => Ok(Some(r)),
        }
    }

    async fn rx_listen(
        &mut self,
        rf_config: &RfConfig,
    ) -> Result<Option<mac::Response>, Error<R::PhyError>> {
        let response =
            match self.radio.rx_single(self.radio_buffer.as_mut()).await.map_err(Error::Radio)? {
                RxStatus::Rx(s, q) => {
                    self.radio_buffer.set_pos(s);
                    let mac_response = self.mac.handle_rx::<N, D>(
                        &mut self.radio_buffer,
                        &mut self.downlink,
                        q.snr(),
                        rf_config,
                        &self.handler,
                    );
                    Self::handle_mac_response(
                        #[cfg(feature = "certification")]
                        &mut self.override_periodicity,
                        #[cfg(feature = "class-c")]
                        &mut self.class_c,
                        &mut self.radio_buffer,
                        &mut self.mac,
                        &mut self.radio,
                        &mut self.rng,
                        &mut self.store,
                        &mut self.handler,
                        mac_response,
                        None,
                    )
                    .await?
                }
                RxStatus::RxTimeout => None,
            };
        Ok(response)
    }

    /// Listen for the next downlink while in class C mode: the device keeps the
    /// radio in RXC between uplinks (see [`enable_class_c`](Self::enable_class_c)),
    /// and the caller is expected to be awaiting this message at all times.
    /// Calling it outside class C mode is a radio error: the radio is not set
    /// up for RXC.
    #[cfg(feature = "class-c")]
    pub async fn rxc_listen(&mut self) -> Result<ListenResponse, Error<R::PhyError>> {
        let rx_config = self.mac.get_rxc_config();
        loop {
            let (sz, q) =
                self.radio.rx_continuous(self.radio_buffer.as_mut()).await.map_err(Error::Radio)?;
            self.radio_buffer.set_pos(sz);
            let mac_response = self.mac.handle_rxc::<N, D>(
                &mut self.radio_buffer,
                &mut self.downlink,
                q.snr(),
                &rx_config.rf,
                &self.handler,
            )?;
            let response = Self::handle_mac_response(
                #[cfg(feature = "certification")]
                &mut self.override_periodicity,
                #[cfg(feature = "class-c")]
                &mut self.class_c,
                &mut self.radio_buffer,
                &mut self.mac,
                &mut self.radio,
                &mut self.rng,
                &mut self.store,
                &mut self.handler,
                mac_response,
                Some(rx_config),
            )
            .await?;
            // Handle pending ACKs or staged package answers as regular uplinks
            if self.mac.has_pending_immediate_ack() || self.mac.has_pending_package_answer() {
                let empty = SendData { data: &[], fport: 0, confirmed: false };
                match self.mac.send::<G, N>(
                    &mut self.rng,
                    &mut self.radio_buffer,
                    &empty,
                    self.timer.now_ms().await,
                ) {
                    Ok((tx_config, rx_windows, _fcnt_up)) => {
                        self.retransmit_buffer.clear();
                        self.retransmit_buffer
                            .extend_from_slice(self.radio_buffer.as_ref_for_read())
                            .unwrap();
                        // A downlink received in the ACK's own windows is queued for
                        // [`take_downlink`](Self::take_downlink).
                        let _ = self.run_uplink_cycle(tx_config, rx_windows).await?;
                    }
                    // The band budget cannot fit it yet: skip the forced
                    // uplink and let the ACK or answer go out on a later
                    // uplink, keeping the application's downlink response.
                    Err(mac::Error::DutyCycleBackoff { remaining_ms }) => {
                        debug!(
                            "duty-cycle backoff: {} ms remaining, deferring the forced uplink",
                            remaining_ms
                        );
                    }
                    Err(mac::Error::SessionExpired) => {
                        return Ok(ListenResponse::SessionExpired);
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            let Some(response) = response else {
                continue;
            };
            return Ok(response.into());
        }
    }
}

/// Load the persisted identity into `mac`. No-op without a store.
async fn reload_identity<S: NonVolatileStore>(
    store: &mut S,
    mac: &mut Mac,
) -> core::result::Result<(), S::Error> {
    if S::PERSISTENT {
        let mut buf = [0u8; MAX_BLOB_LEN];
        let identity = match store.load(NvmRegion::Identity, &mut buf).await? {
            Some(n) => PersistentIdentity::decode(&buf[..n]).unwrap_or_default(),
            None => PersistentIdentity::default(),
        };
        mac.set_identity(identity);
    }
    Ok(())
}

/// Write the identity blob unless the store already holds identical bytes,
/// sparing flash when nothing changed. No-op without a store.
async fn persist_identity<S: NonVolatileStore, RE>(
    store: &mut S,
    mac: &Mac,
) -> Result<(), Error<RE>> {
    if S::PERSISTENT
        && let Some(identity) = mac.identity()
    {
        let mut blob = [0u8; MAX_BLOB_LEN];
        let len = identity.encode(&mut blob);
        let mut current = [0u8; MAX_BLOB_LEN];
        if let Ok(Some(n)) = store.load(NvmRegion::Identity, &mut current).await
            && current[..n] == blob[..len]
        {
            return Ok(());
        }
        store.save(NvmRegion::Identity, &blob[..len]).await.map_err(|_| {
            warn!("nvm: saving the identity failed");
            Error::Nvm
        })?;
    }
    Ok(())
}

/// Timing for one receive window: when to start radio setup relative to the
/// nominal window time, and the timeout to program into the radio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RxWindowTiming {
    /// Offset from the nominal receive-window time at which radio setup starts.
    pub offset_ms: i32,
    /// Preamble-detection timeout programmed into the radio.
    pub timeout_symbols: u16,
}

/// Allows to fine-tune the beginning and end of the receive windows for a specific board and runtime.
pub trait Timings {
    /// How many milliseconds before the RX window should the SPI transaction start?
    /// This value needs to account for the time it takes to wake up the radio and start the SPI transaction, as
    /// well as any non-deterministic delays in the system.
    fn get_rx_window_lead_time_ms(&self) -> u32;

    /// Explicitly set the amount of milliseconds to listen before the window starts. By default, the pessimistic assumption
    /// of `Self::get_rx_window_lead_time_ms` will be used. If you override, be sure that: `Self::get_rx_window_buffer
    /// < Self::get_rx_window_lead_time_ms`.
    fn get_rx_window_buffer(&self) -> u32 {
        self.get_rx_window_lead_time_ms()
    }

    /// Calculate timing for a receive window's modulation parameters.
    ///
    /// The default starts `lead_time` early and adds `buffer` to a 13-symbol
    /// preamble timeout.
    fn get_rx_window_timing(&self, rf: &RfConfig) -> RxWindowTiming {
        const PREAMBLE_SYMBOLS: u16 = 13;
        let bb = match rf.modulation.lora() {
            Some(bb) => bb,
            None => unimplemented!("non-LoRa receive window timing"),
        };
        RxWindowTiming {
            offset_ms: -(self.get_rx_window_lead_time_ms().min(i32::MAX as u32) as i32),
            timeout_symbols: PREAMBLE_SYMBOLS
                .saturating_add(bb.delay_in_symbols_ceil(self.get_rx_window_buffer())),
        }
    }
}

/// Outcome of listening in RXC until a frame arrives or the timeout fires.
#[cfg(feature = "class-c")]
#[allow(unused)]
enum RxcWindowResponse<F: futures::Future<Output = ()> + Sized + Unpin> {
    Rx(usize, RxQuality, F),
    Timeout(u32),
}

/// Listen in RXC until `timeout_fut` fires.
#[cfg(feature = "class-c")]
async fn rxc_listen_until_timeout<F, R, const N: usize>(
    radio: &mut R,
    rx_buf: &mut RadioBuffer<N>,
    window_duration: u32,
    timeout_fut: F,
) -> RxcWindowResponse<F>
where
    F: futures::Future<Output = ()> + Sized + Unpin,
    R: radio::PhyRxTx + Timings,
{
    use futures::{future::Either, future::select, pin_mut};
    let rx_fut = radio.rx_continuous(rx_buf.as_mut());
    pin_mut!(rx_fut);
    // Wait for a frame or the timeout.
    match select(rx_fut, timeout_fut).await {
        Either::Left((r, timeout_fut)) => match r {
            Ok((sz, q)) => RxcWindowResponse::Rx(sz, q, timeout_fut),
            // Ignore receive errors and wait for the timeout.
            _ => {
                timeout_fut.await;
                RxcWindowResponse::Timeout(0)
            }
        },
        // Timeout fired.
        Either::Right(_) => RxcWindowResponse::Timeout(window_duration),
    }
}

fn apply_window_offset(nominal_ms: u32, offset_ms: i32) -> u32 {
    if offset_ms >= 0 {
        nominal_ms.saturating_add(offset_ms as u32)
    } else {
        nominal_ms.saturating_sub(offset_ms.unsigned_abs())
    }
}

#[cfg(test)]
mod timing_tests {
    use super::apply_window_offset;

    #[test]
    fn window_offset_is_applied_without_wrapping() {
        assert_eq!(940, apply_window_offset(1_000, -60));
        assert_eq!(1_060, apply_window_offset(1_000, 60));
        assert_eq!(0, apply_window_offset(10, -60));
        assert_eq!(u32::MAX, apply_window_offset(u32::MAX - 10, 60));
    }
}
