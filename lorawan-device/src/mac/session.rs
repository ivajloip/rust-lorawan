use super::{
    FcntUp, Response, SendData,
    otaa::{DevNonce, NetworkCredentials},
    uplink,
};
use crate::radio::ModulationSupport;
use crate::radio::RadioBuffer;
use crate::region::constants::{ADR_ACK_DELAY, ADR_ACK_LIMIT, MAX_FCNT_GAP};
use crate::{AppSKey, DeviceHandler, Downlink, NwkSKey, region};
use core::num::NonZeroU8;
use heapless::Vec;
use lorawan::creator::{DataFrame, Payload};
use lorawan::maccommandcreator::{
    DevStatusAnsCreator, DlChannelAnsCreator, LinkADRAnsCreator, NewChannelAnsCreator,
    RXParamSetupAnsCreator, RXTimingSetupAnsCreator,
};
use lorawan::maccommands::DownlinkMacCommand;
use lorawan::maccommands::{
    MacCommands, SerializableMacCommand, parse_downlink_mac_commands, parse_uplink_mac_commands,
};
use lorawan::parser::{
    DataFrameType, DecryptedDataPayload, DecryptedJoinAcceptPayload, DevAddr, EncryptedDataPayload,
    FrmPayload,
};
use lorawan::{
    default_crypto::DefaultCrypto,
    packet_length::phy::{
        MHDR_LEN, MIC_LEN,
        mac::{
            FPORT_LEN,
            fhdr::{FHDR_MIN_LEN, FOPTS_MAX_LEN},
        },
    },
    types::DR,
};

#[cfg(feature = "certification")]
use super::DeviceEvent;

/// The application payload part of an uplink frame.
enum AppPayload<'a> {
    /// Application data on the given port.
    Data { f_port: NonZeroU8, data: &'a [u8] },
    /// The application requested FPort 0: no application data, the queued
    /// MAC commands are sent as the FRMPayload.
    FPort0,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Session {
    pub uplink: uplink::Uplink,
    pub confirmed: bool,
    pub nwkskey: NwkSKey,
    pub appskey: AppSKey,
    pub devaddr: DevAddr,
    pub fcnt_up: u32,
    /// Frame counter of the last accepted downlink, or `None` before the first
    /// downlink of the session. Only the low 16 bits of the counter are on the
    /// wire; the high 16 bits kept here are used to rebuild the full value.
    fcnt_down: Option<u32>,
    /// Uplinks since the last accepted downlink; used for ADRACKReq / ADR backoff.
    pub(crate) adr_ack_cnt: u32,
    /// Transmissions already made at the current FCntUp. Set by `Mac::send`
    /// and consumed by `rx2_complete` to implement NbTrans retransmission.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) retransmissions: u8,
    #[cfg(feature = "certification")]
    /// Whether to override confirmation bit for sent frames
    pub override_confirmed: Option<bool>,
    #[cfg(feature = "certification")]
    /// Applicative downlink frame counter
    pub rx_app_cnt: u16,
    /// Whether the last prepared uplink dropped non-empty application data.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) app_payload_dropped: bool,
    /// GPS time provided in the last `DeviceTimeAns` downlink MAC command.
    #[cfg_attr(feature = "serde", serde(skip))]
    device_time: Option<super::DeviceTime>,
    /// Link check answer provided in the last `LinkCheckAns` downlink MAC
    /// command.
    #[cfg_attr(feature = "serde", serde(skip))]
    link_check_answer: Option<super::LinkCheckAnswer>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct SessionKeys {
    pub nwkskey: NwkSKey,
    pub appskey: AppSKey,
    pub devaddr: DevAddr,
}

impl From<Session> for SessionKeys {
    fn from(session: Session) -> Self {
        Self { nwkskey: session.nwkskey, appskey: session.appskey, devaddr: session.devaddr }
    }
}

impl Session {
    pub fn derive_new(
        decrypt: &DecryptedJoinAcceptPayload<'_>,
        devnonce: DevNonce,
        credentials: &NetworkCredentials,
    ) -> Self {
        Self::new(
            decrypt.derive_nwkskey(devnonce, &DefaultCrypto::new(credentials.appkey().inner())),
            decrypt.derive_appskey(devnonce, &DefaultCrypto::new(credentials.appkey().inner())),
            decrypt.dev_addr(),
        )
    }

    pub fn new(nwkskey: NwkSKey, appskey: AppSKey, devaddr: DevAddr) -> Self {
        Self {
            nwkskey,
            appskey,
            devaddr,
            confirmed: false,
            fcnt_down: None,
            fcnt_up: 0,
            adr_ack_cnt: 0,
            retransmissions: 0,
            uplink: uplink::Uplink::default(),

            #[cfg(feature = "certification")]
            override_confirmed: None,
            #[cfg(feature = "certification")]
            rx_app_cnt: 0,
            app_payload_dropped: false,
            device_time: None,
            link_check_answer: None,
        }
    }

    pub fn devaddr(&self) -> &DevAddr {
        &self.devaddr
    }
    pub fn appskey(&self) -> &AppSKey {
        &self.appskey
    }
    #[deprecated(since = "0.12.2", note = "Please use `self.nwkskey` instead")]
    pub fn newskey(&self) -> &NwkSKey {
        &self.nwkskey
    }

    pub fn nwkskey(&self) -> &NwkSKey {
        &self.nwkskey
    }

    /// Frame counter of the last accepted downlink, or `None` before the first
    /// downlink of the session.
    pub fn fcnt_down(&self) -> Option<u32> {
        self.fcnt_down
    }

    /// The FCntUp counter is full: no further uplink can be prepared.
    pub(crate) fn fcnt_up_exhausted(&self) -> bool {
        self.fcnt_up == 0xFFFF_FFFF
    }

    pub fn get_session_keys(&self) -> Option<SessionKeys> {
        Some(SessionKeys { nwkskey: self.nwkskey, appskey: self.appskey, devaddr: self.devaddr })
    }
}

impl Session {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_rx<const N: usize, const D: usize>(
        &mut self,
        region: &mut region::Configuration,
        configuration: &mut super::Configuration,
        #[cfg(feature = "certification")] certification: &mut super::certification::Certification,
        #[cfg(feature = "multicast")] multicast: &mut super::multicast::Multicast,
        #[cfg(any(feature = "certification", feature = "multicast"))]
        scheduler: &mut super::scheduler::Scheduler,
        rx: &mut RadioBuffer<N>,
        dl: &mut Vec<Downlink, D>,
        max_payload_len: u8,
        snr: i8,
        ignore_mac: bool,
        handler: &impl DeviceHandler,
        support: ModulationSupport,
    ) -> Response {
        let bytes = rx.as_mut_for_read();
        if let Ok(encrypted_data) = EncryptedDataPayload::parse(bytes) {
            {
                // Drop oversized packets which exceed the maximum allowed
                // transmission time defined by PHY layer.
                // Note that maximum defined size applies to MacPayload, but
                // DataPayload includes MHDR and MIC.
                let payload_len = encrypted_data.as_bytes().len();
                if payload_len > max_payload_len as usize + MHDR_LEN + MIC_LEN {
                    info!("Dropping oversized payload.");
                    return self.rx2_complete(configuration, region, support);
                }
            }

            // MAC commands may not be in both FOpts and the FPort 0 FRMPayload.
            // Drop these invalid frames without any processing.
            if !encrypted_data.fhdr().f_opts().is_empty() && encrypted_data.f_port() == Some(0) {
                debug!(
                    "Dropping frame with MAC commands in both FOpts and the FPort 0 FRMPayload."
                );
                return Response::NoUpdate;
            }

            // If ignore_mac is false, we're dealing with Class A downlink and
            // therefore can clear uplinks which need to be retained for acknowledgment
            if !ignore_mac {
                self.uplink.clear_mac_commands(false);
            }

            #[cfg(feature = "certification")]
            {
                // RxAppCnt counts applicative downlinks:
                // - frames with FPort > 0
                // - empty frames (no FPort, or FPort 0) with the FCtrl ACK bit set,
                //   which the certification spec considers an applicative downlink
                let ack = encrypted_data.fhdr().fctrl().ack();
                let is_app_downlink = match encrypted_data.f_port() {
                    Some(port) => port > 0 || (port == 0 && ack),
                    None => ack,
                };
                if is_app_downlink {
                    self.rx_app_cnt += 1;
                }
            }
            #[cfg(feature = "multicast")]
            if let Some(port) = encrypted_data.f_port()
                && multicast.is_in_range(port)
            {
                return multicast.handle_rx(dl, bytes).into();
            }
            let confirmed = encrypted_data.is_confirmed();
            let Some(fcnt) = next_fcnt_down(self.fcnt_down, encrypted_data.fhdr().fcnt()) else {
                return Response::NoUpdate;
            };
            let nwk_crypto = DefaultCrypto::new(self.nwkskey.inner());
            let app_crypto = DefaultCrypto::new(self.appskey.inner());
            if encrypted_data.validate_mic(&nwk_crypto, fcnt) {
                self.fcnt_down = Some(fcnt);
                // Any accepted downlink confirms connectivity for ADR.
                self.adr_ack_cnt = 0;
                // We can safely unwrap here because we already validated the MIC
                let decrypted = DecryptedDataPayload::decrypt_in_place(
                    bytes,
                    Some(&nwk_crypto),
                    Some(&app_crypto),
                    fcnt,
                )
                .unwrap();

                if !ignore_mac {
                    // MAC commands may be in the FHDR or the FRMPayload
                    self.handle_downlink_macs(
                        configuration,
                        region,
                        parse_downlink_mac_commands(decrypted.fhdr().f_opts()),
                        snr,
                        handler,
                        support,
                    );
                    if let FrmPayload::MacCommands(mac_cmds) = decrypted.frm_payload() {
                        self.handle_downlink_macs(
                            configuration,
                            region,
                            parse_downlink_mac_commands(mac_cmds),
                            snr,
                            handler,
                            support,
                        );
                    }
                }

                if confirmed {
                    // A downlink received in an RXC listen must be acknowledged
                    // right away; the others wait for the next uplink.
                    self.uplink.set_downlink_confirmation(ignore_mac);
                }

                return if self.fcnt_up_exhausted() && self.retransmissions == 0 {
                    // The FCntUp counter is full and there's nothing pending,
                    // just expire the session.
                    Response::SessionExpired
                } else {
                    // An accepted downlink ends any retransmission cycle; the
                    // in-flight uplink's FCntUp was already consumed when the
                    // frame was prepared, so it is not consumed again here.
                    self.retransmissions = 0;
                    if let (Some(fport), FrmPayload::Data(data)) =
                        (decrypted.f_port(), decrypted.frm_payload())
                    {
                        #[cfg(feature = "certification")]
                        if certification.fport(fport) {
                            use crate::mac::certification::Response::*;
                            // The answer goes out as a regular uplink and carries
                            // the MAC answers queued above in FOpts, so only
                            // what the current DR leaves after the FHDR, FOpts
                            // and FPort is available for it.
                            let max_frm_payload_len = (region.get_max_payload_length(
                                configuration.data_rate,
                                false,
                                false,
                            ) as usize)
                                .saturating_sub(
                                    FHDR_MIN_LEN + self.uplink.mac_commands().len() + FPORT_LEN,
                                );
                            match certification.handle_message(
                                data,
                                self.rx_app_cnt,
                                max_frm_payload_len,
                                handler.firmware_version(),
                                scheduler,
                            ) {
                                AdrBitChange(adr) => configuration.set_adr(adr),
                                RegionalDutyCycleCtrl(enabled) => {
                                    scheduler.set_duty_cycle_enforcement(enabled);
                                }
                                DutJoinReq => {
                                    return Response::DeviceHandler(DeviceEvent::ResetMac);
                                }
                                DutResetReq => {
                                    return Response::DeviceHandler(DeviceEvent::ResetDevice);
                                }
                                DutFPort224DisableReq => {
                                    return Response::DeviceHandler(DeviceEvent::DisableFPort224);
                                }
                                LinkCheckReq => {
                                    return Response::LinkCheckReq;
                                }
                                DeviceTimeReq => {
                                    return Response::DeviceTimeReq;
                                }
                                TxFramesCtrlReq(ftype) => {
                                    // None is a no-op, allowing network to trigger uplinks
                                    if ftype.is_some() {
                                        self.override_confirmed = ftype
                                    }
                                }
                                TxPeriodicityChange(periodicity) => {
                                    return Response::DeviceHandler(
                                        DeviceEvent::TxPeriodicityChange { periodicity },
                                    );
                                }
                                CertificationAnswerSent => {
                                    return Response::UplinkStaged;
                                }
                                NoUpdate => return Response::NoUpdate,
                            }
                        }
                        #[cfg(feature = "multicast")]
                        if multicast.is_remote_setup_port(fport) {
                            return multicast.handle_setup_message(data, scheduler).into();
                        }

                        // heapless Vec from slice fails only if slice is too large.
                        // A data FRM payload will never exceed 256 bytes.
                        let data = Vec::from_slice(data).unwrap();
                        // TODO: propagate error type when heapless vec is full?
                        let _ = dl.push(Downlink { data, fport });
                    }
                    Response::DownlinkReceived(fcnt)
                };
            }
        }
        Response::NoUpdate
    }

    pub(crate) fn rx2_complete(
        &mut self,
        configuration: &mut super::Configuration,
        region: &mut region::Configuration,
        support: ModulationSupport,
    ) -> Response {
        // Retransmissions reuse the prepared frame, so no FCntUp check here;
        // the session expires when the next uplink cannot be prepared.
        let retransmit = self.retransmissions > 0 && self.retransmissions < configuration.nb_trans;

        if retransmit {
            self.retransmissions += 1;
            // Confirmed repetitions wait RETRANSMIT_TIMEOUT; unconfirmed ones do not.
            return if self.confirmed {
                Response::RetransmitConfirmed
            } else {
                Response::Retransmit
            };
        }

        self.finalize_frame(configuration, region, support)
    }

    /// Finalize the current frame without further retransmissions:
    /// - reset the repetition counter
    /// - advance the ADR bookkeeping
    /// - produce the terminal response
    pub(crate) fn finalize_frame(
        &mut self,
        configuration: &mut super::Configuration,
        region: &mut region::Configuration,
        support: ModulationSupport,
    ) -> Response {
        self.retransmissions = 0;
        // ADRACKCnt counts uplink frames, not transmissions: it advances
        // once per completed frame.
        if configuration.adr_enabled {
            self.adr_ack_cnt = self.adr_ack_cnt.saturating_add(1);
            // After ADR_ACK_LIMIT + N*ADR_ACK_DELAY uplinks without a downlink,
            // raise TX power and then step down the data rate to try to regain
            // connectivity.
            if self.adr_ack_cnt >= (ADR_ACK_LIMIT + ADR_ACK_DELAY) as u32 {
                let past_limit = self.adr_ack_cnt - ADR_ACK_LIMIT as u32;
                if past_limit.is_multiple_of(ADR_ACK_DELAY as u32) {
                    if past_limit == ADR_ACK_DELAY as u32 {
                        // First backoff step: raise TX power to the maximum.
                        configuration.tx_power = region.check_tx_power(0).flatten();
                    } else {
                        match next_lower_datarate(support, region, configuration.data_rate) {
                            Some(dr) => configuration.data_rate = dr,
                            // At the default data rate, the backoff step re-enables
                            // the region's default channels and resets NbTrans to 1
                            // so a device left in a silent network stops
                            // retransmitting every frame.
                            None => {
                                region.enable_default_channels();
                                configuration.nb_trans = 1;
                            }
                        }
                    }
                }
            }
        }

        if self.confirmed {
            Response::NoAck
        } else {
            Response::RxComplete
        }
    }

    pub(crate) fn prepare_buffer<const N: usize>(
        &mut self,
        data: &SendData<'_>,
        tx_buffer: &mut RadioBuffer<N>,
        configuration: &super::Configuration,
        max_mac_payload_len: u8,
    ) -> Result<FcntUp, super::Error> {
        let app_payload = match NonZeroU8::new(data.fport) {
            Some(f_port) => AppPayload::Data { f_port, data: data.data },
            None if data.data.is_empty() => AppPayload::FPort0,
            None => {
                // TODO: Return a proper Error instead of panicking.
                panic!("Error assembling packet! Data payload with fport 0 not allowed");
            }
        };
        self.prepare_buffer_inner(
            app_payload,
            data.confirmed,
            true,
            tx_buffer,
            configuration,
            max_mac_payload_len,
        )
    }

    /// FPort 0 carries MAC commands in the FRMPayload; an empty command list
    /// omits FPort and FRMPayload altogether.
    fn mac_commands_payload(cmds: &[u8]) -> Payload<'_> {
        if cmds.is_empty() {
            Payload::None
        } else {
            Payload::MacCommands(cmds)
        }
    }

    /// Assemble a data uplink frame and write it to `tx_buffer`.
    ///
    /// `app_payload` carries the FPort and application data.
    /// `handle_override` applies the certification confirmed-frame override to
    /// the frame type.
    ///
    /// The frame consumes the next FCntUp when it is prepared: retransmissions
    /// reuse the buffer (and the FCntUp) without preparing again, and a
    /// downlink accepted mid-cycle can neither skip a counter value nor
    /// consume it twice.
    fn prepare_buffer_inner<const N: usize>(
        &mut self,
        app_payload: AppPayload<'_>,
        confirmed: bool,
        #[cfg_attr(not(feature = "certification"), allow(unused_variables))] handle_override: bool,
        tx_buffer: &mut RadioBuffer<N>,
        configuration: &super::Configuration,
        max_mac_payload_len: u8,
    ) -> Result<FcntUp, super::Error> {
        // The FCntUp counter is full, no further uplink can be prepared.
        if self.fcnt_up_exhausted() {
            return Err(super::Error::SessionExpired);
        }
        tx_buffer.clear();
        // The FCntUp is consumed when the frame is prepared: retransmissions
        // reuse the prepared frame, and a downlink accepted mid-cycle neither
        // skips a value nor consumes it twice.
        let fcnt = self.fcnt_up;
        self.fcnt_up = self.fcnt_up.saturating_add(1);
        let mut buf = [0u8; 256];

        let ack = self.uplink.confirms_downlink();
        if ack {
            self.uplink.clear_downlink_confirmation();
        }

        let adr = configuration.adr_enabled;
        // ADRACKReq asks the network for a downlink so ADR can keep working.
        // It stays set until a downlink is received, including at the lowest
        // data rate.
        let adr_ack_req = adr && self.adr_ack_cnt >= ADR_ACK_LIMIT as u32;

        self.confirmed = confirmed;
        #[cfg(feature = "certification")]
        if handle_override && let Some(v) = self.override_confirmed {
            self.confirmed = v;
        }

        // MAC answers take priority over application data. If they fit in
        // FOpts, keep the application payload. Otherwise send them in FPort 0
        // and truncate only at the current data rate's maximum payload.
        let mac_commands = self.uplink.mac_commands();
        let (keep_app_payload, mac_commands_len) = uplink_payload_plan(
            matches!(&app_payload, AppPayload::Data { .. }),
            mac_commands,
            max_mac_payload_len,
        );
        self.app_payload_dropped = false;
        let (f_opts, payload) = match app_payload {
            AppPayload::Data { f_port, data } if keep_app_payload => {
                (mac_commands, Payload::Data { f_port, data })
            }
            AppPayload::Data { data, .. } => {
                self.app_payload_dropped = !data.is_empty();
                (&[][..], Self::mac_commands_payload(&mac_commands[..mac_commands_len]))
            }
            // FPort 0: the queued MAC commands are sent as the FRMPayload.
            AppPayload::FPort0 => {
                (&[][..], Self::mac_commands_payload(&mac_commands[..mac_commands_len]))
            }
        };
        let frame = DataFrame {
            frame_type: if self.confirmed {
                DataFrameType::ConfirmedUp
            } else {
                DataFrameType::UnconfirmedUp
            },
            dev_addr: self.devaddr,
            adr,
            adr_ack_req,
            ack,
            f_pending: false,
            fcnt,
            f_opts,
            payload,
        };
        let nwk_crypto = DefaultCrypto::new(self.nwkskey.inner());
        let app_crypto = DefaultCrypto::new(self.appskey.inner());
        match frame.build_into(&mut buf, &nwk_crypto, Some(&app_crypto)) {
            Ok(packet) => {
                tx_buffer.clear();
                tx_buffer.extend_from_slice(packet).unwrap();
            }
            // TODO: Return a proper Error instead of panicking.
            Err(e) => panic!("Error assembling packet! {:?} ", e),
        }
        self.uplink.clear_mac_commands(true);
        Ok(fcnt)
    }

    /// The GPS time received in the last `DeviceTimeAns` downlink MAC command,
    /// if any.
    /// Clears the stored value.
    pub(crate) fn take_device_time(&mut self) -> Option<super::DeviceTime> {
        self.device_time.take()
    }

    /// The link check answer received in the last `LinkCheckAns` downlink MAC
    /// command, if any.
    /// Clears the stored value.
    pub(crate) fn take_link_check_answer(&mut self) -> Option<super::LinkCheckAnswer> {
        self.link_check_answer.take()
    }

    /// Whether the last prepared uplink dropped non-empty application data.
    pub(crate) fn take_payload_dropped(&mut self) -> bool {
        let dropped = self.app_payload_dropped;
        self.app_payload_dropped = false;
        dropped
    }

    fn handle_downlink_macs(
        &mut self,
        configuration: &mut super::Configuration,
        region: &mut region::Configuration,
        cmds: MacCommands<'_, DownlinkMacCommand<'_>>,
        snr: i8,
        handler: &impl DeviceHandler,
        support: ModulationSupport,
    ) {
        use DownlinkMacCommand::*;
        let mut channel_mask = region.channel_mask_get();
        let mut channel_mask_valid = true;
        // The iterator is fused after the first malformed command, so this
        // processes the leading well-formed prefix of the stream.
        let mut cmd_iter = cmds.filter_map(Result::ok).peekable();
        let mut num_adrreq = 0;
        while let Some(cmd) = cmd_iter.next() {
            match cmd {
                DevStatusReq(..) => {
                    let mut cmd = DevStatusAnsCreator::new();
                    let _ = cmd.set_battery(handler.battery_level()).set_margin(snr);
                    self.uplink.add_mac_command(cmd);
                }
                DlChannelReq(payload) => {
                    if region.has_fixed_channel_plan() {
                        // Regions with fixed channel plan ignore this command
                        continue;
                    }
                    let (ack_f, ack_c) = region
                        .channel_dl_update(payload.channel_index(), payload.frequency().value());

                    let mut cmd = DlChannelAnsCreator::new();
                    cmd.set_channel_frequency_ack(ack_f).set_uplink_frequency_exists_ack(ack_c);
                    self.uplink.add_mac_command(cmd);
                }
                LinkADRReq(payload) => {
                    // Contiguous LinkADRReq commands shall be processed in the
                    // order present in the downlink frame as a single atomic block
                    // command. For each command channel_mask is processed until
                    // reaching the last command of the block, when it's verified.
                    //
                    // DataRate, TxPower and NbTrans are processed only from the
                    // last LinkADRReq command.
                    //
                    // Number of LinkADRAns must match the number of LinkADRReq
                    // commands.
                    num_adrreq += 1;

                    if region
                        .channel_mask_update(
                            &mut channel_mask,
                            payload.redundancy().channel_mask_control(),
                            payload.channel_mask(),
                        )
                        .is_none()
                    {
                        channel_mask_valid = false;
                    }

                    // Check whether LinkADRReq commands continue...
                    if let Some(LinkADRReq(..)) = cmd_iter.peek() {
                        continue;
                    }

                    // ..if not, handle DataRate, TxPower and NbTrans and
                    // validate channel_mask.

                    // Handle DataRate
                    let certified = region.certified_datarates(support, false);
                    let dr = match payload.data_rate() {
                        DR::_15 => Some(configuration.data_rate),
                        n => (certified & (1u16 << n as u8) != 0).then_some(n),
                    };
                    // Handle TxPower
                    let pw = match payload.tx_power() {
                        DR::_15 => Some(configuration.tx_power),
                        p => region.check_tx_power(p as u8),
                    };
                    // Handle NbTrans: a redundancy nibble of 0 means the
                    // default of 1 transmission; 1..=15 is the number of
                    // transmissions as-is.
                    let nb_trans = payload.redundancy().number_of_transmissions().max(1);

                    let cm_ack = channel_mask_valid
                        && region.channel_mask_validate_for_link_adr(&channel_mask, dr);
                    // The data rate is accepted only if it is defined and at
                    // least one enabled channel supports it.
                    let dr_ack = dr.is_some()
                        && (!cm_ack || region.channel_mask_validate(&channel_mask, dr));
                    if cm_ack
                        && dr_ack
                        && let (Some(dr), Some(pw)) = (dr, pw)
                    {
                        configuration.data_rate = dr;
                        configuration.tx_power = pw;
                        configuration.nb_trans = nb_trans;
                        region.channel_mask_set(channel_mask.clone());
                    }
                    // Add matching number of LinkADRAns responses
                    for _ in 0..num_adrreq {
                        let mut cmd = LinkADRAnsCreator::new();
                        cmd.set_channel_mask_ack(cm_ack)
                            .set_data_rate_ack(dr_ack)
                            .set_tx_power_ack(pw.is_some());
                        self.uplink.add_mac_command(cmd);
                    }
                    num_adrreq = 0;
                    channel_mask_valid = true;
                    channel_mask = region.channel_mask_get();
                }
                LinkCheckAns(payload) => {
                    self.link_check_answer = Some(super::LinkCheckAnswer {
                        margin: payload.margin(),
                        gateway_count: payload.gateway_count(),
                    });
                }
                DeviceTimeAns(payload) => {
                    self.device_time = Some(super::DeviceTime {
                        seconds: payload.seconds(),
                        fraction: payload.fraction(),
                    });
                }
                NewChannelReq(payload) => {
                    if region.has_fixed_channel_plan() {
                        // Regions with fixed channel plan ignore this command
                        continue;
                    }
                    let (ack_f, ack_d) = region.handle_new_channel(
                        payload.channel_index(),
                        payload.frequency().value(),
                        payload.data_rate_range().ok(),
                        support,
                    );

                    let mut cmd = NewChannelAnsCreator::new();
                    cmd.set_channel_frequency_ack(ack_f).set_data_rate_range_ack(ack_d);
                    self.uplink.add_mac_command(cmd);
                }
                RXParamSetupReq(payload) => {
                    let freq = payload.frequency().value();
                    let freq_ack = region.frequency_valid(freq);

                    let dl = payload.dl_settings();
                    let rx1_dr_offset = region.rx1_dr_offset_validate(dl.rx1_dr_offset());
                    let rx2_dr = match dl.rx2_data_rate() {
                        DR::_15 => Some(configuration.rx2_data_rate),
                        n => {
                            let ok =
                                region.certified_datarates(support, true) & (1u16 << n as u8) != 0;
                            ok.then_some(n).map(Some)
                        }
                    };
                    if freq_ack && let (Some(rx2_dr), Some(rx1_dr_offset)) = (rx2_dr, rx1_dr_offset)
                    {
                        configuration.rx2_data_rate = rx2_dr;
                        configuration.rx2_frequency = Some(freq);
                        configuration.rx1_dr_offset = rx1_dr_offset;
                    }

                    let mut cmd = RXParamSetupAnsCreator::new();
                    cmd.set_rx1_data_rate_offset_ack(rx1_dr_offset.is_some())
                        .set_rx2_data_rate_ack(rx2_dr.is_some())
                        .set_channel_ack(freq_ack);

                    self.uplink.add_mac_command(cmd);

                    // TODO: An end-device that expects to receive Class C
                    // downlink frames will send an uplink frame as soon
                    // as possible after receiving a valid RXParamSetupReq
                    // that modifies RX2 (Frequency or RX2DataRate fields).
                }
                RXTimingSetupReq(payload) => {
                    configuration.rx1_delay = super::del_to_delay_ms(payload.delay());
                    self.uplink.add_mac_command(RXTimingSetupAnsCreator::new());
                }
                _ => (),
            }
        }

        // A NewChannelReq should not remove the only channel supporting the
        // current data rate, but stay usable if it does.
        let mut datarate =
            region.highest_supported_datarate(&region.channel_mask_get(), configuration.data_rate);
        if datarate.is_none() {
            // No enabled channel supports any data rate up to the current
            // one: bring the default channels back.
            region.enable_default_channels();
            datarate = region
                .highest_supported_datarate(&region.channel_mask_get(), configuration.data_rate);
        }
        if let Some(datarate) = datarate {
            configuration.data_rate = datarate;
        }
    }
}

/// Length of the longest prefix of complete MAC commands that fits in `max_len`.
fn mac_commands_prefix_len(data: &[u8], max_len: usize) -> usize {
    let mut len = 0;
    for command in parse_uplink_mac_commands(data) {
        let Ok(command) = command else {
            break;
        };
        let command_len = 1 + command.payload_bytes().len();
        if len + command_len > max_len {
            break;
        }
        len += command_len;
    }
    len
}

/// The payload plan of a prepared uplink.
///
/// The application payload is kept only while the queued MAC answers fit
/// in FOpts and in the data rate's payload limit.
/// Otherwise they replace it on FPort 0, truncated to that limit.
///
/// Returns whether the application payload is kept and the FRMPayload
/// length when it is not.
pub(crate) fn uplink_payload_plan(
    app_payload_is_data: bool,
    mac_commands: &[u8],
    max_mac_payload_len: u8,
) -> (bool, usize) {
    let max_frm_payload =
        max_mac_payload_len.saturating_sub(FHDR_MIN_LEN as u8 + FPORT_LEN as u8) as usize;
    if app_payload_is_data && mac_commands.len() <= FOPTS_MAX_LEN.min(max_frm_payload) {
        (true, 0)
    } else {
        (false, mac_commands_prefix_len(mac_commands, max_frm_payload))
    }
}

/// Next lower region-supported data rate, if any.
fn next_lower_datarate(
    support: ModulationSupport,
    region: &region::Configuration,
    current: DR,
) -> Option<DR> {
    let certified = region.certified_datarates(support, false);
    let current = current as u8;
    if current == 0 {
        return None;
    }
    for candidate in (0..current).rev() {
        if certified & (1u16 << candidate) != 0 {
            return Some(DR::from(candidate));
        }
    }
    None
}

/// Rebuild the full 32-bit downlink frame counter from the 16-bit value carried
/// on the wire and decide whether the frame is fresh.
///
/// Only the low 16 bits of the counter are transmitted (LoRaWAN 1.0.2
/// §4.3.1.5); the receiver keeps the high 16 bits in `last` and advances them
/// when the low half wraps. Returns the reconstructed counter to store, or
/// `None` when the frame must be dropped because its counter does not advance
/// past `last` or jumps further ahead than `MAX_FCNT_GAP` allows.
///
/// `last` is `None` until the first downlink of a session has been accepted, so
/// that first frame is taken at face value instead of being compared against an
/// initial counter.
fn next_fcnt_down(last: Option<u32>, wire: u16) -> Option<u32> {
    let Some(last) = last else {
        return Some(u32::from(wire));
    };
    let high = last & 0xFFFF_0000;
    let reconstructed = if wire >= last as u16 {
        high | u32::from(wire)
    } else {
        // The low half wrapped, so the frame belongs to the next 16-bit epoch.
        high.wrapping_add(0x1_0000) | u32::from(wire)
    };
    // Drop replays and counters that jump too far ahead. A stale frame from an
    // earlier counter reconstructs to a value far beyond `last`, so the gap
    // bound rejects it here before the MIC is even checked.
    match reconstructed.checked_sub(last) {
        Some(gap) if gap > 0 && gap <= MAX_FCNT_GAP as u32 => Some(reconstructed),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::next_fcnt_down;
    use super::next_lower_datarate;
    use super::{Response, SendData, Session};
    use crate::SetDatarateError;
    use crate::mac::Mac;
    use crate::radio::ModulationSupport;
    use crate::radio::{RadioBuffer, RfConfig, TxConfig};
    use crate::region;
    use crate::{AppSKey, Downlink, NwkSKey};
    use core::num::NonZeroU8;
    use lorawan::creator::{DataFrame, Payload};
    use lorawan::default_crypto::DefaultCrypto;
    use lorawan::maccommandcreator::{LinkADRAnsCreator, LinkCheckReqCreator};
    use lorawan::parser::{
        DataFrameType, DecryptedDataPayload, DevAddr, EncryptedDataPayload, FrmPayload,
    };
    use lorawan::types::{ChannelMask, DR, DataRateRange};
    use rand_core::RngCore;

    fn uplink_fctrl(session: &mut Session, mac: &Mac) -> lorawan::parser::FCtrl {
        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        let max_mac_payload_len =
            mac.region.get_max_payload_length(mac.configuration.data_rate, false, false);
        session
            .prepare_buffer::<256>(
                &SendData { data: &[], fport: 1, confirmed: false },
                &mut tx,
                &mac.configuration,
                max_mac_payload_len,
            )
            .unwrap();
        EncryptedDataPayload::parse(tx.as_mut_for_read()).unwrap().fhdr().fctrl()
    }

    fn eu868_mac() -> Mac {
        Mac::new(region::Configuration::new(region::Region::EU868), 14, 0, ModulationSupport::LORA)
    }

    fn session() -> Session {
        Session::new(NwkSKey::from([2; 16]), AppSKey::from([1; 16]), DevAddr::from_value(1))
    }

    #[test]
    fn frame_len_estimate_matches_the_prepared_frame() {
        // (data length, queued LinkCheckReq count, FPort).
        let cases: &[(usize, usize, u8)] = &[
            (0, 0, 0),  // empty uplink: MHDR + FHDR + MIC
            (3, 0, 1),  // small data frame
            (50, 0, 1), // larger data frame
            (0, 1, 0),  // FPort-0 command frame
            (10, 1, 1), // data frame with a command in FOpts
            (0, 0, 1),  // empty data frame: the FPort byte is still emitted
            (5, 16, 1), // more MAC answers than FOpts: data is replaced
        ];
        for &(data_len, n_cmds, fport) in cases {
            let mut mac = eu868_mac();
            mac.set_session(session());
            for _ in 0..n_cmds {
                mac.get_session_mut().unwrap().uplink.add_mac_command(LinkCheckReqCreator::new());
            }
            let cmds = mac.pending_mac_commands().to_vec();
            let data = vec![0xAAu8; data_len];
            let send_data = SendData { data: &data, fport, confirmed: false };
            let mut buf = RadioBuffer::<256>::new();
            mac.prepare_frame(&send_data, &mut buf, 255).expect("frame prepares");
            let actual = buf.as_ref_for_read().len();
            let est = Mac::estimated_frame_len(fport, data_len, &cmds, 255);
            assert_eq!(est, actual, "data_len={data_len} cmds={n_cmds} fport={fport}");
        }
    }

    /// An EU868 session with one more channel in band L (865-868 MHz),
    /// next to the three default channels of band M (868.0-868.6 MHz).
    fn eu868_mac_with_a_band_l_channel() -> Mac {
        let mut mac = eu868_mac();
        mac.set_session(session());
        let dr = Some(DataRateRange::new_range(DR::_0, DR::_5));
        assert_eq!(
            mac.region.handle_new_channel(3, 867_100_000, dr, ModulationSupport::LORA),
            (true, true)
        );
        mac
    }

    #[test]
    fn a_band_too_full_for_the_frame_is_skipped() {
        let send = SendData { data: &[0u8; 10], fport: 1, confirmed: false };
        // Whatever channel the selection would start from.
        for seed in 0..32 {
            let mut mac = eu868_mac_with_a_band_l_channel();
            // Band M has 40 ms left: less than the frame needs.
            let band_m = mac.region.duty_cycle_band(868_100_000).unwrap().clone();
            mac.scheduler.account_band(&band_m, 36_000 - 40, Some(0));

            let mut buf: RadioBuffer<256> = RadioBuffer::new();
            let (tx_config, _, _) = mac
                .send::<_, 256>(&mut SeqRng(seed), &mut buf, &send, Some(1_000))
                .expect("band L is free");
            assert_eq!(tx_config.rf.frequency, 867_100_000);
        }
    }

    #[test]
    fn a_refused_uplink_reports_the_shortest_band_wait() {
        let send = SendData { data: &[0u8; 10], fport: 1, confirmed: false };
        // Whatever channel the selection lands on.
        for seed in 0..32 {
            let mut mac = eu868_mac_with_a_band_l_channel();
            // Both bands are full. At minute 56, band L's window ends in 4
            // minutes and band M's in 59.
            let band_l = mac.region.duty_cycle_band(867_100_000).unwrap().clone();
            let band_m = mac.region.duty_cycle_band(868_100_000).unwrap().clone();
            mac.scheduler.account_band(&band_l, 36_000, Some(0));
            mac.scheduler.account_band(&band_m, 36_000, Some(55 * 60_000));

            let mut buf: RadioBuffer<256> = RadioBuffer::new();
            let err = mac
                .send::<_, 256>(&mut SeqRng(seed), &mut buf, &send, Some(56 * 60_000))
                .unwrap_err();
            assert!(matches!(err, crate::mac::Error::DutyCycleBackoff { remaining_ms: 240_000 }));
        }
    }

    #[test]
    fn send_reports_the_session_state_before_the_band_wait() {
        let mut mac = eu868_mac();
        // Exhaust the band so a wait is due.
        let band = mac.region.duty_cycle_band(868_100_000).unwrap().clone();
        mac.scheduler.account_band(&band, 36_000, Some(0));
        let send = SendData { data: &[0u8], fport: 1, confirmed: false };

        // Unjoined.
        let mut buf: RadioBuffer<256> = RadioBuffer::new();
        let err = mac.send::<_, 256>(&mut SeqRng(0), &mut buf, &send, Some(1_000)).unwrap_err();
        assert!(matches!(err, crate::mac::Error::NotJoined));

        // Expired session.
        mac.set_session(session());
        mac.get_session_mut().unwrap().fcnt_up = u32::MAX;
        let mut buf: RadioBuffer<256> = RadioBuffer::new();
        let err = mac.send::<_, 256>(&mut SeqRng(0), &mut buf, &send, Some(1_000)).unwrap_err();
        assert!(matches!(err, crate::mac::Error::SessionExpired));
    }

    #[test]
    #[cfg(feature = "region-as923-1")]
    fn as923_join_uses_dr2() {
        let mut mac = Mac::new(
            region::Configuration::new(region::Region::AS923_1),
            14,
            0,
            ModulationSupport::LORA,
        );
        let mut buf = RadioBuffer::<256>::new();
        let credentials = crate::mac::NetworkCredentials::new(
            crate::AppEui::from([0u8; 8]),
            crate::DevEui::from([0u8; 8]),
            crate::AppKey::from(crate::test_util::get_key()),
        );

        let (tx_config, _, _) =
            mac.join_otaa(&mut rand::rngs::OsRng, credentials, &mut buf, None).unwrap();

        let bb = tx_config.rf.modulation.lora().unwrap();
        assert_eq!(bb.sf, lora_modulation::SpreadingFactor::_10);
        assert_eq!(bb.bw, lora_modulation::Bandwidth::_125KHz);
    }

    /// Feed an encrypted downlink with the given FOpts (and a data payload on
    /// port 1) into a Mac with the standard test session, returning the
    /// Mac's response.
    fn handle_downlink_with_fopts(mac: &mut Mac, f_opts: &[u8]) -> Response {
        let mut rx: RadioBuffer<256> = RadioBuffer::new();
        let mut buf = [0u8; 256];
        let nwk_crypto = DefaultCrypto::new(NwkSKey::from([2; 16]).inner());
        let app_crypto = DefaultCrypto::new(AppSKey::from([1; 16]).inner());
        let frame = DataFrame {
            frame_type: DataFrameType::UnconfirmedDown,
            dev_addr: DevAddr::from_value(1),
            fcnt: 0,
            f_opts,
            payload: Payload::Data { f_port: NonZeroU8::new(1).unwrap(), data: &[3, 2, 1] },
            ..Default::default()
        };
        let packet = frame.build_into(&mut buf, &nwk_crypto, Some(&app_crypto)).unwrap();
        rx.extend_from_slice(packet).unwrap();

        let dr = mac.region.get_datarate(5).unwrap();
        let rf_config =
            RfConfig { frequency: 868_100_000, modulation: dr.modulation, max_payload_len: 255 };
        let mut dl: heapless::Vec<Downlink, 1> = heapless::Vec::new();
        mac.handle_rx::<256, 1>(&mut rx, &mut dl, 10, &rf_config, &())
    }

    /// Feed an encrypted downlink with an application payload on `fport` into
    /// a Mac with the standard test session, returning the Mac's response.
    #[cfg(feature = "certification")]
    fn handle_downlink_on_port(mac: &mut Mac, fport: u8, data: &[u8], fcnt: u32) -> Response {
        handle_downlink_on_port_with_fopts(mac, &[], fport, data, fcnt, false)
    }

    /// As [`handle_downlink_on_port`], with MAC commands in the FHDR FOpts
    /// and an optional confirmed frame.
    fn handle_downlink_on_port_with_fopts(
        mac: &mut Mac,
        f_opts: &[u8],
        fport: u8,
        data: &[u8],
        fcnt: u32,
        confirmed: bool,
    ) -> Response {
        let mut rx: RadioBuffer<256> = RadioBuffer::new();
        let mut buf = [0u8; 256];
        let nwk_crypto = DefaultCrypto::new(NwkSKey::from([2; 16]).inner());
        let app_crypto = DefaultCrypto::new(AppSKey::from([1; 16]).inner());
        let frame = DataFrame {
            frame_type: if confirmed {
                DataFrameType::ConfirmedDown
            } else {
                DataFrameType::UnconfirmedDown
            },
            dev_addr: DevAddr::from_value(1),
            fcnt,
            f_opts,
            payload: Payload::Data { f_port: NonZeroU8::new(fport).unwrap(), data },
            ..Default::default()
        };
        let packet = frame.build_into(&mut buf, &nwk_crypto, Some(&app_crypto)).unwrap();
        rx.extend_from_slice(packet).unwrap();

        let dr = mac.region.get_datarate(5).unwrap();
        let rf_config =
            RfConfig { frequency: 868_100_000, modulation: dr.modulation, max_payload_len: 255 };
        let mut dl: heapless::Vec<Downlink, 1> = heapless::Vec::new();
        mac.handle_rx::<256, 1>(&mut rx, &mut dl, 10, &rf_config, &())
    }

    #[cfg(feature = "certification")]
    #[test]
    fn mac_reset_restores_network_parameters() {
        let mut mac = eu868_mac();
        mac.set_session(session());
        mac.configuration.data_rate = DR::_5;
        mac.configuration.tx_power = Some(5);
        mac.configuration.nb_trans = 7;
        mac.configuration.rx1_dr_offset = 3;
        mac.configuration.rx2_data_rate = Some(DR::_3);
        mac.configuration.rx2_frequency = Some(869_525_000);
        mac.configuration.adr_enabled = false;
        mac.configuration.rx1_delay = 7_000;
        mac.region
            .channel_mask_set(ChannelMask::<9>::new(&[0xff, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap());

        mac.reset(true);

        assert_eq!(mac.configuration.data_rate, mac.region.get_default_datarate());
        assert_eq!(mac.configuration.tx_power, None);
        assert_eq!(mac.configuration.nb_trans, 1);
        assert_eq!(mac.configuration.rx1_dr_offset, 0);
        assert_eq!(mac.configuration.rx2_data_rate, None);
        assert_eq!(mac.configuration.rx2_frequency, None);
        assert!(mac.configuration.adr_enabled);
        assert_eq!(mac.configuration.rx1_delay, region::constants::RECEIVE_DELAY1);
        assert_eq!(mac.region.channel_mask_get(), Default::default());
    }

    #[cfg(feature = "certification")]
    #[test]
    fn mac_reset_keeps_application_datarate() {
        let mut mac = eu868_mac();
        mac.set_session(session());
        mac.configuration.set_adr(false);
        mac.set_datarate(DR::_3).unwrap();

        mac.reset(true);

        assert!(!mac.configuration.adr_enabled);
        assert_eq!(mac.configuration.data_rate, DR::_3);
    }

    #[cfg(feature = "certification")]
    #[test]
    fn mac_reset_keeps_the_duty_cycle_deactivation() {
        let mut mac = eu868_mac();
        let dr = mac.region.get_datarate(5).unwrap();
        let rf =
            RfConfig { frequency: 868_100_000, modulation: dr.modulation, max_payload_len: 255 };
        let tx_config = TxConfig { pw: 14, rf };
        let band = mac.region.duty_cycle_band(tx_config.rf.frequency).unwrap().clone();
        mac.scheduler.account_band(&band, 36_000, Some(0));
        mac.scheduler.set_duty_cycle_enforcement(false);

        mac.reset(true);

        assert!(
            mac.scheduler.band_wait_ms(&band, 1_000, Some(0)).is_none(),
            "the deactivation must survive the join request"
        );
    }

    #[cfg(feature = "certification")]
    #[test]
    fn device_reset_restores_duty_cycle_enforcement() {
        let mut mac = eu868_mac();
        let dr = mac.region.get_datarate(5).unwrap();
        let rf =
            RfConfig { frequency: 868_100_000, modulation: dr.modulation, max_payload_len: 255 };
        let tx_config = TxConfig { pw: 14, rf };
        let band = mac.region.duty_cycle_band(tx_config.rf.frequency).unwrap().clone();
        mac.scheduler.account_band(&band, 36_000, Some(0));
        mac.scheduler.set_duty_cycle_enforcement(false);

        mac.reset(false);

        assert!(
            mac.scheduler.band_wait_ms(&band, 1_000, Some(0)).is_some(),
            "the device reset must restore the default"
        );
    }

    #[cfg(feature = "certification")]
    #[test]
    fn certification_clips_oversized_echo_payload() {
        use lorawan::packet_length::phy::{MHDR_LEN, MIC_LEN};
        let mut mac = eu868_mac();
        mac.set_session(session());

        for (fcnt, dr, data_len) in [(0, DR::_0, 51usize), (1, DR::_3, 115usize)] {
            mac.configuration.data_rate = dr;
            let mut payload: heapless::Vec<u8, 256> = heapless::Vec::new();
            payload.push(0x08).unwrap();
            for _ in 0..data_len {
                payload.push(0x01).unwrap();
            }
            let response = handle_downlink_on_port(&mut mac, 224, &payload, fcnt);
            assert!(
                matches!(response, Response::UplinkStaged),
                "oversized EchoPayloadAns must be clipped"
            );

            let max_mac = mac.region.get_max_payload_length(dr, false, false) as usize;
            let mut tx: RadioBuffer<256> = RadioBuffer::new();
            mac.certification_setup_send::<_, 256>(&mut SeqRng(0), &mut tx).unwrap();
            assert_eq!(tx.as_mut_for_read().len(), MHDR_LEN + max_mac + MIC_LEN);
        }
    }

    #[cfg(feature = "certification")]
    #[test]
    fn dut_fport224_disable_closes_the_port_for_good() {
        use crate::mac::DeviceEvent;
        use crate::nvm::PersistentIdentity;
        for with_identity in [true, false] {
            let mut mac = eu868_mac();
            if with_identity {
                mac.set_identity(PersistentIdentity::default());
            }
            mac.set_session(session());
            assert!(mac.certification_enabled());

            // Closing the port counts as a DutResetReq; the session itself is untouched.
            let response = handle_downlink_on_port(&mut mac, 224, &[0x7E], 0);
            assert!(matches!(response, Response::DeviceHandler(DeviceEvent::ResetDevice)));
            assert!(!mac.certification_enabled());
            assert!(mac.get_session().is_some());
            if with_identity {
                assert!(mac.identity().unwrap().fport224_disabled);
            }

            // FPort 224 is ordinary application data now: an echo request gets no
            // answer and is delivered as a downlink.
            let response = handle_downlink_on_port(&mut mac, 224, &[0x08, 1, 2, 3], 1);
            assert!(matches!(response, Response::DownlinkReceived(1)));
        }
    }

    /// An answer that exactly fills the FRMPayload room of the current DR
    /// still goes out, and the queued MAC answers it carries in FOpts count
    /// against that room.
    #[cfg(feature = "certification")]
    #[test]
    fn certification_echo_answer_fits_with_fopts() {
        use lorawan::packet_length::phy::{MHDR_LEN, MIC_LEN};
        let mut mac = eu868_mac();
        mac.set_session(session());
        mac.configuration.data_rate = DR::_0;
        let max_phy = MHDR_LEN + 59 + MIC_LEN;

        // 50 echoed bytes: answer is 51 bytes, exactly N for DR0 with no FOpts
        let mut payload: heapless::Vec<u8, 256> = heapless::Vec::new();
        payload.push(0x08).unwrap();
        for _ in 0..50 {
            payload.push(0x01).unwrap();
        }
        let response = handle_downlink_on_port(&mut mac, 224, &payload, 0);
        assert!(matches!(response, Response::UplinkStaged));
        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        mac.certification_setup_send::<_, 256>(&mut SeqRng(0), &mut tx).unwrap();
        assert_eq!(tx.as_mut_for_read().len(), max_phy);

        // Same echo with a DevStatusReq in the downlink's FOpts: the 3-byte
        // DevStatusAns rides along in the answer's FOpts, so the echo is
        // clipped to keep the frame within the DR0 payload limit.
        let response =
            handle_downlink_on_port_with_fopts(&mut mac, &[0x06], 224, &payload, 1, false);
        assert!(
            matches!(response, Response::UplinkStaged),
            "echo answer must be clipped to leave room for FOpts"
        );
        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        mac.certification_setup_send::<_, 256>(&mut SeqRng(0), &mut tx).unwrap();
        assert_eq!(tx.as_mut_for_read().len(), max_phy);
    }

    /// A generic confirmed downlink is acknowledged by the next uplink:
    /// the confirmation is consumed and the ACK bit is set.
    #[test]
    fn confirmed_downlink_is_acked_in_next_uplink() {
        let mut mac = eu868_mac();
        mac.set_session(session());

        let response = handle_downlink_on_port_with_fopts(&mut mac, &[], 1, &[0x01], 0, true);
        assert!(matches!(response, Response::DownlinkReceived(0)));

        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        mac.send::<_, 256>(
            &mut SeqRng(0),
            &mut tx,
            &SendData { data: &[], fport: 1, confirmed: false },
            None,
        )
        .unwrap();
        let fctrl = EncryptedDataPayload::parse(tx.as_mut_for_read()).unwrap().fhdr().fctrl();
        assert!(fctrl.ack(), "the next uplink must carry the ACK bit");
        assert!(!mac.get_session().unwrap().uplink.confirms_downlink());
    }

    /// A confirmed FPort 224 command that requires an answer is acknowledged
    /// in the answer itself: the answer frame carries the ACK bit, and no
    /// pending ACK is left for the radio layer to stage as a separate
    /// uplink.
    #[cfg(all(feature = "certification", feature = "class-c"))]
    #[test]
    fn certification_answer_to_confirmed_downlink_carries_ack_bit() {
        let mut mac = eu868_mac();
        mac.set_session(session());

        let response = handle_downlink_on_port_with_fopts(
            &mut mac,
            &[],
            224,
            &[0x08, 0x01, 0x02, 0x03],
            0,
            true,
        );
        assert!(matches!(response, Response::UplinkStaged));

        // The downlink confirmation is pending until the answer is prepared.
        assert!(mac.get_session().unwrap().uplink.confirms_downlink());

        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        mac.certification_setup_send::<_, 256>(&mut SeqRng(0), &mut tx).unwrap();

        // Preparing the answer consumes the confirmation: the ACK bit is set
        // on the answer frame, and no pending ACK is left behind.
        assert!(!mac.get_session().unwrap().uplink.confirms_downlink());
        let fctrl = EncryptedDataPayload::parse(tx.as_mut_for_read()).unwrap().fhdr().fctrl();
        assert!(fctrl.ack(), "the answer must carry the ACK bit");
    }

    /// A pending answer follows the TxFramesCtrlReq frame type override.
    #[cfg(feature = "certification")]
    #[test]
    fn pending_certification_answer_follows_frame_type_override() {
        let mut mac = eu868_mac();
        mac.set_session(session());
        let nwk_crypto = DefaultCrypto::new(NwkSKey::from([2; 16]).inner());
        let app_crypto = DefaultCrypto::new(AppSKey::from([1; 16]).inner());

        // Confirmed frame type, then a command that requires an answer.
        let response = handle_downlink_on_port(&mut mac, 224, &[0x07, 0x02], 0);
        assert!(matches!(response, Response::DownlinkReceived(0)));
        let response = handle_downlink_on_port(&mut mac, 224, &[0x7F], 1);
        assert!(matches!(response, Response::UplinkStaged));

        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        mac.send::<_, 256>(
            &mut SeqRng(0),
            &mut tx,
            &SendData { data: &[0xAA], fport: 5, confirmed: false },
            None,
        )
        .unwrap();
        let decrypted = DecryptedDataPayload::decrypt_in_place(
            tx.as_mut_for_read(),
            Some(&nwk_crypto),
            Some(&app_crypto),
            0,
        )
        .unwrap();
        assert_eq!(decrypted.f_port(), Some(224), "the answer replaces the requested data");
        assert_eq!(
            decrypted.frame_type(),
            DataFrameType::ConfirmedUp,
            "the answer follows the frame type override"
        );
    }

    /// A FPort 224 command's answer is sent on the next uplink, replacing the requested data,
    /// consuming the next FCntUp, and reported as dropped.
    #[cfg(feature = "certification")]
    #[test]
    fn pending_certification_answer_is_sent_on_the_next_uplink() {
        let mut mac = eu868_mac();
        mac.set_session(session());
        let nwk_crypto = DefaultCrypto::new(NwkSKey::from([2; 16]).inner());
        let app_crypto = DefaultCrypto::new(AppSKey::from([1; 16]).inner());

        // A DutVersionsReq on FPort 224 prepares the answer.
        let response = handle_downlink_on_port(&mut mac, 224, &[0x7F], 0);
        assert!(matches!(response, Response::UplinkStaged));

        // The next uplink transmits the answer; the replacement is reported.
        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        mac.send::<_, 256>(
            &mut SeqRng(0),
            &mut tx,
            &SendData { data: &[0xAA], fport: 5, confirmed: false },
            None,
        )
        .unwrap();
        let decrypted = DecryptedDataPayload::decrypt_in_place(
            tx.as_mut_for_read(),
            Some(&nwk_crypto),
            Some(&app_crypto),
            0,
        )
        .unwrap();
        assert_eq!(decrypted.f_port(), Some(224), "the answer replaces the requested data");
        assert_eq!(decrypted.fhdr().fcnt(), 0, "the answer consumes the next FCntUp");
        assert!(mac.take_payload_dropped(), "the requested data is dropped");
        assert_eq!(
            mac.get_session().unwrap().retransmissions,
            1,
            "the answer participates in NbTrans retransmission"
        );

        // The following uplink carries the requested data as usual.
        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        mac.send::<_, 256>(
            &mut SeqRng(0),
            &mut tx,
            &SendData { data: &[0xAA], fport: 5, confirmed: false },
            None,
        )
        .unwrap();
        let decrypted = DecryptedDataPayload::decrypt_in_place(
            tx.as_mut_for_read(),
            Some(&nwk_crypto),
            Some(&app_crypto),
            1,
        )
        .unwrap();
        assert_eq!(decrypted.f_port(), Some(5));
        assert_eq!(decrypted.fhdr().fcnt(), 1);
        assert!(!mac.take_payload_dropped());
    }

    #[test]
    fn link_adr_req_sets_nb_trans() {
        let mut mac = eu868_mac();
        mac.set_session(session());
        let f_opts = [
            0x03, // CID: LinkADRReq
            0x50, // DataRate/TXPower: DR5, TXPower 0
            0x07, // ChMask LSB: enable channels 0..=2
            0x00, // ChMask MSB
            0x02, // Redundancy: ChMaskCntl 0, NbTrans 2
        ];

        let response = handle_downlink_with_fopts(&mut mac, &f_opts);
        assert!(matches!(response, Response::DownlinkReceived(0)));
        assert_eq!(mac.configuration.nb_trans, 2);
    }

    #[test]
    fn join_is_refused_while_the_join_phase_budget_is_exhausted() {
        use crate::nvm::PersistentIdentity;
        let mut mac = eu868_mac();
        mac.set_identity(PersistentIdentity::default());

        // Exhaust the phase 0 join budget (36 s per hour).
        mac.scheduler.account_join_budget(36_000, Some(0));

        let credentials = crate::mac::NetworkCredentials::new(
            crate::AppEui::from([0u8; 8]),
            crate::DevEui::from([0u8; 8]),
            crate::AppKey::from(crate::test_util::get_key()),
        );
        let mut buf: RadioBuffer<256> = RadioBuffer::new();
        let err = mac
            .join_otaa::<_, 256>(&mut SeqRng(0), credentials, &mut buf, Some(1_000))
            .unwrap_err();
        assert!(matches!(err, crate::mac::Error::DutyCycleBackoff { remaining_ms: 3_599_000 }));
        // The refusal consumed no DevNonce and left the state untouched.
        assert_eq!(mac.identity().unwrap().dev_nonce, 0);
        assert!(matches!(mac.state, crate::mac::State::Unjoined));
    }

    #[test]
    #[cfg(all(feature = "certification", feature = "region-eu868"))]
    fn the_duty_cycle_check_accounts_for_the_pending_package_answer_airtime() {
        use crate::nvm::PersistentIdentity;
        let mut mac = eu868_mac();
        mac.set_identity(PersistentIdentity::default());
        mac.set_session(session());

        // Nearly exhaust the shared 1 % band of the three default channels.
        let band = mac.region.duty_cycle_band(868_100_000).unwrap().clone();
        mac.scheduler.account_band(&band, 34_500, Some(0));

        // The small uplink fits.
        let mut buf: RadioBuffer<256> = RadioBuffer::new();
        mac.send::<_, 256>(
            &mut SeqRng(0),
            &mut buf,
            &SendData { data: &[], fport: 1, confirmed: false },
            Some(1_000),
        )
        .unwrap();

        // A staged certification answer replaces the data and no longer fits.
        let mut answer = heapless::Vec::<u8, 256>::new();
        for i in 0..200u8 {
            answer.push(i).unwrap();
        }
        mac.scheduler.stage_certification(answer);
        let mut buf: RadioBuffer<256> = RadioBuffer::new();
        let err = mac
            .send::<_, 256>(
                &mut SeqRng(0),
                &mut buf,
                &SendData { data: &[], fport: 1, confirmed: false },
                Some(1_000),
            )
            .unwrap_err();
        assert!(matches!(err, crate::mac::Error::DutyCycleBackoff { .. }));
    }

    #[test]
    fn link_adr_req_zero_nb_trans_restores_default() {
        let mut mac = eu868_mac();
        mac.set_session(session());
        mac.configuration.nb_trans = 3;
        let f_opts = [
            0x03, // CID: LinkADRReq
            0x50, // DataRate/TXPower: DR5, TXPower 0
            0x07, // ChMask LSB: enable channels 0..=2
            0x00, // ChMask MSB
            0x00, // Redundancy: ChMaskCntl 0, NbTrans 0 (default of 1)
        ];

        let response = handle_downlink_with_fopts(&mut mac, &f_opts);
        assert!(matches!(response, Response::DownlinkReceived(0)));
        assert_eq!(mac.configuration.nb_trans, 1);
    }

    #[test]
    fn adr_bits_follow_configuration_and_ack_limit() {
        let mut mac = eu868_mac();
        mac.configuration.data_rate = DR::_5;
        let mut session = session();

        let fctrl = uplink_fctrl(&mut session, &mac);
        assert!(fctrl.adr());
        assert!(!fctrl.adr_ack_req());

        session.adr_ack_cnt = super::ADR_ACK_LIMIT as u32;
        let fctrl = uplink_fctrl(&mut session, &mac);
        assert!(fctrl.adr());
        assert!(fctrl.adr_ack_req());

        mac.configuration.adr_enabled = false;
        let fctrl = uplink_fctrl(&mut session, &mac);
        assert!(!fctrl.adr());
        assert!(!fctrl.adr_ack_req());
    }

    #[test]
    fn adr_backoff_starts_after_ack_limit_and_delay() {
        let mut mac = eu868_mac();
        mac.configuration.data_rate = DR::_5;
        let mut session = session();
        session.adr_ack_cnt = (super::ADR_ACK_LIMIT + super::ADR_ACK_DELAY - 1) as u32;

        // First backoff step only raises TX power.
        session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert_eq!(mac.configuration.data_rate, DR::_5);

        // Next backoff step lowers the data rate.
        for _ in 0..super::ADR_ACK_DELAY {
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        }
        assert_eq!(mac.configuration.data_rate, DR::_4);

        // Each further ADR_ACK_DELAY lowers the data rate again.
        for _ in 0..super::ADR_ACK_DELAY {
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        }
        assert_eq!(mac.configuration.data_rate, DR::_3);
    }

    #[test]
    fn adr_backoff_raises_tx_power_before_lowering_data_rate() {
        let mut mac = eu868_mac();
        mac.configuration.data_rate = DR::_5;
        mac.configuration.tx_power = mac.region.check_tx_power(1).flatten();

        let mut session = session();
        session.adr_ack_cnt = (super::ADR_ACK_LIMIT + super::ADR_ACK_DELAY - 1) as u32;

        // The first ADR_ACK_DELAY after the limit only raises TX power.
        session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert_eq!(
            mac.configuration.data_rate,
            DR::_5,
            "ADR backoff must raise TX power before lowering the data rate"
        );
        assert_eq!(mac.configuration.tx_power, mac.region.check_tx_power(0).flatten());

        // The next ADR_ACK_DELAY lowers the data rate.
        for _ in 0..super::ADR_ACK_DELAY {
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        }
        assert_eq!(mac.configuration.data_rate, DR::_4);
        assert_eq!(mac.configuration.tx_power, mac.region.check_tx_power(0).flatten());
    }

    #[test]
    fn adr_backoff_resets_nb_trans_at_lowest_datarate() {
        let mut mac = eu868_mac();
        mac.configuration.data_rate = DR::_1;
        mac.configuration.nb_trans = 5;
        let mut session = session();
        session.adr_ack_cnt = (super::ADR_ACK_LIMIT + super::ADR_ACK_DELAY - 1) as u32;

        // First backoff step raises TX power, leaving the data rate and
        // NbTrans untouched.
        session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert_eq!(mac.configuration.data_rate, DR::_1);
        assert_eq!(mac.configuration.nb_trans, 5);

        // Next backoff step lowers the data rate to DR0, NbTrans untouched.
        for _ in 0..super::ADR_ACK_DELAY {
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        }
        assert_eq!(mac.configuration.data_rate, DR::_0);
        assert_eq!(mac.configuration.nb_trans, 5);

        // Next backoff step: already at the lowest data rate, so NbTrans
        // is reset to 1.
        for _ in 0..super::ADR_ACK_DELAY {
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        }
        assert_eq!(mac.configuration.data_rate, DR::_0);
        assert_eq!(mac.configuration.nb_trans, 1);
    }

    #[test]
    fn adr_backoff_reenables_channels_at_lowest_datarate() {
        let mut mac = eu868_mac();
        mac.configuration.data_rate = DR::_0;
        let mut session = session();
        // Disable a default channel, as a LinkADRReq ChMask would.
        let mut mask = mac.region.channel_mask_get();
        mask.set_channel(1, false);
        mac.region.channel_mask_set(mask);
        session.adr_ack_cnt = (super::ADR_ACK_LIMIT + super::ADR_ACK_DELAY - 1) as u32;

        // First backoff step only raises TX power.
        session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        let mask = mac.region.channel_mask_get();
        assert!(!mask.is_enabled(1).unwrap());

        // Next backoff step at the lowest data rate re-enables the channel.
        for _ in 0..super::ADR_ACK_DELAY {
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        }
        let mask = mac.region.channel_mask_get();
        assert!(mask.is_enabled(1).unwrap());
    }

    #[test]
    fn adr_ack_req_stays_set_at_lowest_supported_datarate() {
        let mut mac = eu868_mac();
        mac.configuration.data_rate = DR::_0;
        let mut session = session();
        session.adr_ack_cnt = (super::ADR_ACK_LIMIT + super::ADR_ACK_DELAY) as u32;

        let fctrl = uplink_fctrl(&mut session, &mac);
        assert!(fctrl.adr());
        assert!(fctrl.adr_ack_req());
    }

    /// A deterministic RNG returning consecutive u32 values so tests can
    /// rely on distinct channel-selection draws.
    struct SeqRng(u32);

    impl RngCore for SeqRng {
        fn next_u32(&mut self) -> u32 {
            let v = self.0;
            self.0 = self.0.wrapping_add(1);
            v
        }
        fn next_u64(&mut self) -> u64 {
            let v = self.0 as u64;
            self.0 = self.0.wrapping_add(1);
            v
        }
        fn fill_bytes(&mut self, bytes: &mut [u8]) {
            for b in bytes.iter_mut() {
                *b = (self.0 & 0xFF) as u8;
                self.0 = self.0.wrapping_add(1);
            }
        }
        fn try_fill_bytes(&mut self, bytes: &mut [u8]) -> Result<(), rand_core::Error> {
            self.fill_bytes(bytes);
            Ok(())
        }
    }

    #[test]
    fn prepare_buffer_reports_dropped_application_payload() {
        let mut mac = eu868_mac();
        mac.set_session(session());
        let configuration = mac.configuration;
        let max_mac_payload_len =
            mac.region.get_max_payload_length(configuration.data_rate, false, false);
        let session = mac.get_session_mut().unwrap();
        for _ in 0..8 {
            session.uplink.add_mac_command(LinkADRAnsCreator::new());
        }

        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        session
            .prepare_buffer::<256>(
                &SendData { data: &[1, 2, 3], fport: 1, confirmed: false },
                &mut tx,
                &configuration,
                max_mac_payload_len,
            )
            .unwrap();

        assert!(session.take_payload_dropped());
        assert!(!session.take_payload_dropped());
    }

    #[test]
    fn send_reports_dropped_application_payload() {
        let mut mac = eu868_mac();
        mac.set_session(session());
        for _ in 0..8 {
            mac.get_session_mut().unwrap().uplink.add_mac_command(LinkADRAnsCreator::new());
        }

        let mut rng = SeqRng(0);
        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        mac.send::<SeqRng, 256>(
            &mut rng,
            &mut tx,
            &SendData { data: &[1, 2, 3], fport: 1, confirmed: false },
            None,
        )
        .unwrap();

        assert!(mac.take_payload_dropped());
        assert!(!mac.take_payload_dropped());
    }

    #[test]
    fn retransmission_reselects_channel() {
        let mut mac = eu868_mac();
        mac.set_session(session());
        let mut rng = SeqRng(0);
        let mut tx: RadioBuffer<256> = RadioBuffer::new();

        let (first, first_windows, _) = mac
            .send::<SeqRng, 256>(
                &mut rng,
                &mut tx,
                &SendData { data: &[1, 2, 3], fport: 1, confirmed: false },
                None,
            )
            .unwrap();
        let (second, second_windows) =
            mac.retransmit_config::<SeqRng>(&mut rng, tx.as_ref_for_read().len(), None);

        // Each attempt goes through the normal channel selection, so the
        // retransmission hops to another channel at the same data rate, and
        // its RX1 window follows the new channel
        assert_ne!(first.rf.frequency, second.rf.frequency);
        assert_eq!(first.rf.modulation, second.rf.modulation);
        assert_ne!(first_windows.rx1.frequency, second_windows.rx1.frequency);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn session_serde_roundtrip_and_missing_retransmissions() {
        let session = session();
        let json = serde_json::to_string(&session).unwrap();
        let back: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(back.fcnt_up, session.fcnt_up);

        // Sessions serialized before retransmissions existed still
        // deserialize, defaulting to no retransmission in flight.
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value.as_object_mut().unwrap().remove("retransmissions");
        let back: Session = serde_json::from_value(value).unwrap();
        assert_eq!(back.retransmissions, 0);
    }

    #[test]
    fn rx2_complete_without_retransmission_finalizes_the_cycle() {
        let mut mac = eu868_mac();
        let mut session = session();
        session.retransmissions = 1;

        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::RxComplete));
        // The FCntUp was consumed when the frame was prepared, not when the
        // cycle completes.
        assert_eq!(session.fcnt_up, 0);
        assert_eq!(session.retransmissions, 0);
    }

    #[test]
    fn rx2_complete_retransmits_up_to_nb_trans() {
        let mut mac = eu868_mac();
        mac.configuration.nb_trans = 3;
        let mut session = session();
        session.retransmissions = 1;

        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::Retransmit));
        assert_eq!(session.fcnt_up, 0);
        assert_eq!(session.retransmissions, 2);

        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::Retransmit));
        assert_eq!(session.retransmissions, 3);

        // Third transmission done: the cycle completes (the FCntUp was
        // consumed when the frame was prepared).
        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::RxComplete));
        assert_eq!(session.fcnt_up, 0);
        assert_eq!(session.retransmissions, 0);
    }

    #[test]
    fn rx2_complete_retransmits_up_to_high_nb_trans() {
        let mut mac = eu868_mac();
        mac.configuration.nb_trans = 15;
        let mut session = session();
        session.retransmissions = 1;

        for expected in 2..=15 {
            let response = session.rx2_complete(
                &mut mac.configuration,
                &mut mac.region,
                ModulationSupport::LORA,
            );
            assert!(matches!(response, Response::Retransmit));
            assert_eq!(session.retransmissions, expected);
            assert_eq!(session.fcnt_up, 0);
        }
        // 15th transmission done: the cycle completes (the FCntUp was
        // consumed when the frame was prepared)
        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::RxComplete));
        assert_eq!(session.fcnt_up, 0);
    }

    #[test]
    fn retransmissions_do_not_increment_adr_ack_cnt() {
        let mut mac = eu868_mac();
        mac.configuration.nb_trans = 3;
        let mut session = session();
        session.retransmissions = 1;

        // Two retransmissions of the same FCntUp: ADRACKCnt must stay put.
        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::Retransmit));
        assert_eq!(session.adr_ack_cnt, 0);

        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::Retransmit));
        assert_eq!(session.adr_ack_cnt, 0);

        // The third transmission completes the cycle: only now does
        // ADRACKCnt advance, and by exactly one (the FCntUp was consumed
        // when the frame was prepared).
        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::RxComplete));
        assert_eq!(session.fcnt_up, 0);
        assert_eq!(session.adr_ack_cnt, 1);
    }

    #[test]
    fn rx2_complete_terminal_counter_retransmits_the_prepared_frame() {
        let mut mac = eu868_mac();
        mac.configuration.nb_trans = 4;
        let mut session = session();
        // The in-flight frame (FCntUp 0xFFFF_FFFE) was prepared before the
        // counter reached its terminal value; retransmissions reuse the
        // prepared buffer, so the cycle continues.
        session.fcnt_up = 0xFFFF_FFFF;
        session.retransmissions = 1;

        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::Retransmit));
    }

    #[test]
    fn rx2_complete_without_uplink_in_flight_finalizes_the_cycle() {
        // retransmissions == 0 (join, multicast setup, certification): the
        // cycle completes even when NbTrans > 1; the FCntUp was consumed when
        // the frame was prepared.
        let mut mac = eu868_mac();
        mac.configuration.nb_trans = 4;
        let mut session = session();

        let response =
            session.rx2_complete(&mut mac.configuration, &mut mac.region, ModulationSupport::LORA);
        assert!(matches!(response, Response::RxComplete));
        assert_eq!(session.fcnt_up, 0);
    }

    /// FPort 0 sends the queued MAC commands as the FRMPayload (encrypted
    /// with the NwkSKey), with FOpts left empty.
    #[test]
    fn fport_zero_sends_queued_mac_commands_in_frm_payload() {
        let nwkskey = NwkSKey::from([2; 16]);
        let appskey = AppSKey::from([1; 16]);
        let mut session = Session::new(nwkskey, appskey, DevAddr::from_value(1));

        let mut cmd = LinkADRAnsCreator::new();
        cmd.set_channel_mask_ack(true).set_data_rate_ack(true).set_tx_power_ack(true);
        let expected = cmd.build().to_vec();
        session.uplink.add_mac_command(cmd);

        let mut tx: RadioBuffer<256> = RadioBuffer::new();
        let mac = Mac::new(
            region::Configuration::new(region::Region::EU868),
            14,
            0,
            ModulationSupport::LORA,
        );
        let max_mac_payload_len =
            mac.region.get_max_payload_length(mac.configuration.data_rate, false, false);
        session
            .prepare_buffer::<256>(
                &SendData { data: &[], fport: 0, confirmed: false },
                &mut tx,
                &mac.configuration,
                max_mac_payload_len,
            )
            .unwrap();

        let bytes = tx.as_mut_for_read();
        let nwk_crypto = DefaultCrypto::new(nwkskey.inner());
        let decrypted =
            DecryptedDataPayload::decrypt_in_place(bytes, Some(&nwk_crypto), None, 0).unwrap();
        assert_eq!(decrypted.fhdr().f_opts(), &[] as &[u8]);
        assert_eq!(decrypted.f_port(), Some(0));
        assert_eq!(decrypted.frm_payload(), FrmPayload::MacCommands(&expected[..]));
    }

    #[test]
    fn first_downlink_taken_at_face_value() {
        // Before any downlink is seen, the wire value is accepted as-is even
        // when it is zero (the counter both ends start from).
        assert_eq!(next_fcnt_down(None, 0), Some(0));
        assert_eq!(next_fcnt_down(None, 7), Some(7));
    }

    #[test]
    fn increasing_counter_in_same_epoch() {
        assert_eq!(next_fcnt_down(Some(5), 6), Some(6));
        assert_eq!(next_fcnt_down(Some(100), 200), Some(200));
    }

    #[test]
    fn jump_beyond_max_fcnt_gap_is_dropped() {
        use super::MAX_FCNT_GAP;
        let last = 5;
        // A jump of exactly MAX_FCNT_GAP is still accepted.
        let at_limit = last + MAX_FCNT_GAP as u16;
        assert_eq!(next_fcnt_down(Some(last as u32), at_limit), Some(at_limit as u32));
        // One past the limit is rejected.
        assert_eq!(next_fcnt_down(Some(last as u32), at_limit + 1), None);
    }

    #[test]
    fn replayed_or_stale_counter_is_dropped() {
        // Exact replay of the last counter.
        assert_eq!(next_fcnt_down(Some(6), 6), None);
        // An older counter from the same epoch.
        assert_eq!(next_fcnt_down(Some(6), 5), None);
        // Once a downlink has been seen, a wire value of zero is stale like
        // any other: it neither resets the counter nor bypasses the check.
        assert_eq!(next_fcnt_down(Some(6), 0), None);
    }

    #[test]
    fn counter_is_reconstructed_past_16_bits() {
        // Wire wraps 0xFFFF -> 0x0000: the reconstructed value crosses into the
        // next epoch rather than folding back to zero.
        assert_eq!(next_fcnt_down(Some(0xFFFF), 0), Some(0x1_0000));
        // Further progress inside the high epoch.
        assert_eq!(next_fcnt_down(Some(0x1_0000), 1), Some(0x1_0001));
        // A frame far into the session reconstructs correctly instead of
        // capping at 0xFFFF.
        assert_eq!(next_fcnt_down(Some(0x0003_FFFE), 0xFFFF), Some(0x0003_FFFF));
        assert_eq!(next_fcnt_down(Some(0x0003_FFFF), 0), Some(0x0004_0000));
    }

    #[test]
    fn near_top_of_range_does_not_wrap_backwards() {
        // Reconstruction that would overflow the 32-bit counter is rejected
        // rather than wrapping to a smaller value.
        assert_eq!(next_fcnt_down(Some(0xFFFF_FFFE), 0), None);
    }

    #[test]
    fn set_datarate_honors_the_radio_modulation_support() {
        // LoRa-only radio: the device certifies to the highest set the
        // radio satisfies (DR0..=DR5), so DR6 (LoRa SF7/250k) and DR7
        // (FSK) are rejected even though the region defines them.
        let mut mac = eu868_mac();
        mac.configuration.adr_enabled = false;
        assert_eq!(mac.set_datarate(DR::_6), Err(SetDatarateError::UnsupportedDataRate));
        assert_eq!(mac.set_datarate(DR::_7), Err(SetDatarateError::UnsupportedDataRate));

        // FSK-capable radio: the same DR6 and DR7 are accepted.
        let mut fsk_mac = Mac::new(
            region::Configuration::new(region::Region::EU868),
            14,
            0,
            ModulationSupport { fsk: true, lr_fhss: false },
        );
        fsk_mac.configuration.adr_enabled = false;
        fsk_mac.region.handle_new_channel(
            3,
            867_100_000,
            Some(lorawan::types::DataRateRange::new_range(DR::_0, DR::_7)),
            ModulationSupport { fsk: true, lr_fhss: false },
        );
        assert_eq!(fsk_mac.set_datarate(DR::_6), Ok(()));
        assert_eq!(fsk_mac.set_datarate(DR::_7), Ok(()));
        // The radio still has no FHSS: DR8 is rejected.
        assert_eq!(fsk_mac.set_datarate(DR::_8), Err(SetDatarateError::UnsupportedDataRate));
    }

    #[test]
    fn adr_backoff_skips_unsupported_datarates() {
        let region = region::Configuration::new(region::Region::EU868);
        // LoRa-only radio at DR8 (FHSS): the certified set stops at DR5,
        // so the backoff lands there.
        assert_eq!(next_lower_datarate(ModulationSupport::LORA, &region, DR::_8), Some(DR::_5));
        // With FSK support, DR8 backs off to the FSK DR7.
        let support = ModulationSupport { fsk: true, lr_fhss: false };
        assert_eq!(next_lower_datarate(support, &region, DR::_8), Some(DR::_7));
        // An FSK-capable radio left on DR7 backs off to DR6.
        assert_eq!(next_lower_datarate(support, &region, DR::_7), Some(DR::_6));
    }

    #[test]
    fn the_uplink_airtime_is_charged_to_the_band_ledger() {
        let mut mac = eu868_mac();
        let dr = mac.region.get_datarate(5).unwrap();
        let rf =
            RfConfig { frequency: 868_100_000, modulation: dr.modulation, max_payload_len: 255 };
        let tx_config = TxConfig { pw: 14, rf };
        let band = mac.region.duty_cycle_band(tx_config.rf.frequency).unwrap().clone();
        mac.account_uplink(&tx_config, 36_000, Some(0));
        assert_eq!(mac.scheduler.band_toa_ms(&band), Some(36_000));
    }

    #[test]
    fn the_join_airtime_is_charged_to_the_band_ledger() {
        use crate::mac::{JOIN_REQUEST_LEN, frame_airtime_ms};
        let mut mac = eu868_mac();
        let dr = mac.region.get_datarate(5).unwrap();
        let rf =
            RfConfig { frequency: 868_100_000, modulation: dr.modulation, max_payload_len: 255 };
        let tx_config = TxConfig { pw: 14, rf };
        let band = mac.region.duty_cycle_band(tx_config.rf.frequency).unwrap().clone();
        let join_toa = frame_airtime_ms(&tx_config.rf.modulation, JOIN_REQUEST_LEN);
        mac.account_join(&tx_config, Some(0));
        assert_eq!(mac.scheduler.band_toa_ms(&band), Some(join_toa));
    }

    #[test]
    #[cfg(feature = "region-in865")]
    fn a_region_without_band_tables_accounts_no_airtime() {
        let mut mac = Mac::new(
            region::Configuration::new(region::Region::IN865),
            14,
            0,
            ModulationSupport::LORA,
        );
        let dr = mac.region.get_datarate(5).unwrap();
        let rf =
            RfConfig { frequency: 865_100_000, modulation: dr.modulation, max_payload_len: 255 };
        let tx_config = TxConfig { pw: 14, rf };
        assert!(mac.region.duty_cycle_band(tx_config.rf.frequency).is_none());
        mac.account_uplink(&tx_config, 36_000, Some(0));
        mac.account_join(&tx_config, Some(0));
        assert_eq!(mac.scheduler.band_ledger_count(), 0);
    }
}
