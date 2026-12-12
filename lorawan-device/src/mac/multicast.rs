use crate::Downlink;
use crate::mac::FcntDown;
use crate::{async_device, mac};
use core::fmt::Debug;
use core::ops::RangeInclusive;
use lorawan::default_crypto::DefaultCrypto;
use lorawan::keys::McKEKey;
use lorawan::multicast::parse_downlink_multicast_commands;
pub use lorawan::multicast::{self, Session};
use lorawan::multicast::{
    DownlinkRemoteSetup, McGroupDeleteAnsCreator, McGroupSetupAnsCreator, McGroupStatusAnsCreator,
    PackageVersionAnsCreator,
};
pub use lorawan::parser::McAddr;
use lorawan::parser::{DecryptedDataPayload, EncryptedDataPayload, FrmPayload};

#[derive(Debug)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub enum Response {
    NewSession { group_id: u8 },
    // The frame at maxMcFCnt was received: the session accepts nothing more.
    SessionExpired { group_id: u8 },
    NoUpdate,
    // A setup answer was staged; it is sent on the next regular uplink.
    SetupAnswerStaged,
    DownlinkReceived { group_id: u8, fcnt: FcntDown },
}

#[derive(Debug)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub enum Error {}

/// The port used for multicast setup message. The messages are "unicast" and encrypted & sent at
/// the application layer.
const REMOTE_MULTICAST_SETUP_PORT: u8 = 200;
/// These ports are for actual multicast messages; they are encrypted and sent within a multicast
/// session
const DEFAULT_MC_PORT_RANGE: RangeInclusive<u8> = 201..=205;

pub struct Multicast {
    pub(crate) mc_k_e_key: Option<McKEKey>,
    pub(crate) sessions: [Option<Session>; multicast::MAX_GROUPS],
    range: RangeInclusive<u8>,
    remote_setup_port: u8,
}

impl Default for Multicast {
    fn default() -> Self {
        Self::new()
    }
}

impl Multicast {
    pub fn new() -> Self {
        Self {
            mc_k_e_key: None,
            range: DEFAULT_MC_PORT_RANGE,
            remote_setup_port: REMOTE_MULTICAST_SETUP_PORT,
            sessions: [None, None, None, None],
        }
    }

    pub(crate) fn handle_rx<const D: usize>(
        &mut self,
        dl: &mut heapless::Vec<Downlink, D>,
        bytes: &mut [u8],
    ) -> Response {
        let Ok(encrypted_data) = EncryptedDataPayload::parse(bytes) else {
            return Response::NoUpdate;
        };
        let wire_fcnt = encrypted_data.fhdr().fcnt();
        let Some((group_id, session)) = self.matching_session(encrypted_data.fhdr().mc_addr())
        else {
            return Response::NoUpdate;
        };
        let Some(fcnt) = next_multicast_fcnt_down(session, wire_fcnt) else {
            return Response::NoUpdate;
        };
        let nwk_crypto = DefaultCrypto::new(session.mc_net_s_key().inner());
        let app_crypto = DefaultCrypto::new(session.mc_app_s_key().inner());
        if !encrypted_data.validate_mic(&nwk_crypto, fcnt) {
            return Response::NoUpdate;
        }
        // The frame at maxMcFCnt is the last one of the session.
        session.next_fcnt_down =
            fcnt.checked_add(1).filter(|next| *next <= session.max_fcnt_down());
        // We can safely unwrap here because we already validated the MIC
        let decrypted = DecryptedDataPayload::decrypt_in_place(
            bytes,
            Some(&nwk_crypto),
            Some(&app_crypto),
            fcnt,
        )
        .unwrap();
        if let (Some(fport), FrmPayload::Data(data)) = (decrypted.f_port(), decrypted.frm_payload())
        {
            // heapless Vec from slice fails only if slice is too large.
            // A data FRM payload will never exceed 256 bytes.
            let data = heapless::Vec::from_slice(data).unwrap();
            // TODO: propagate error when heapless vec is full?
            let _ = dl.push(Downlink { data, fport });
        }
        if session.next_fcnt_down.is_none() {
            Response::SessionExpired { group_id }
        } else {
            Response::DownlinkReceived { group_id, fcnt }
        }
    }

    /// Sets a custom range for the multicast.
    pub fn set_range(&mut self, range: RangeInclusive<u8>) {
        self.range = range;
    }

    /// Checks if a given port is within the current range.
    pub(crate) fn is_in_range(&self, port: u8) -> bool {
        self.range.contains(&port)
    }

    /// Checks if a given port is the remote multicast setup port
    pub(crate) fn set_remote_setup_port(&mut self, port: u8) {
        self.remote_setup_port = port;
    }

    /// Checks if a given port is the remote multicast setup port
    pub(crate) fn is_remote_setup_port(&self, port: u8) -> bool {
        self.remote_setup_port == port
    }

    /// The current remote multicast setup port.
    pub(crate) fn remote_setup_port(&self) -> u8 {
        self.remote_setup_port
    }

    pub(crate) fn handle_setup_message(
        &mut self,
        data: &[u8],
        scheduler: &mut super::scheduler::Scheduler,
    ) -> Response {
        if self.mc_k_e_key.is_none() {
            return Response::NoUpdate;
        }
        let mc_k_e_key = self.mc_k_e_key.as_ref().unwrap();
        let messages = parse_downlink_multicast_commands(data);
        let mut new_session: Option<u8> = None;
        let mut answer: heapless::Vec<u8, 256> = heapless::Vec::new();
        for message in messages {
            let Ok(message) = message else {
                break;
            };
            match message {
                DownlinkRemoteSetup::McGroupSetupReq(mc_group_setup_req) => {
                    let crypto = DefaultCrypto::new(mc_k_e_key.inner());
                    let (group_id, session) = mc_group_setup_req.derive_session(&crypto);
                    self.sessions[group_id as usize] = Some(session);
                    let mut ans = McGroupSetupAnsCreator::new();
                    ans.mc_group_id_header(group_id);
                    answer.extend_from_slice(ans.build()).unwrap();
                    new_session = Some(group_id);
                }
                DownlinkRemoteSetup::PackageVersionReq(_) => {
                    const MULTICAST_CONTROL_PACKAGE: u8 = 2;
                    const MULTICAST_CONTROL_PACKAGE_VERSION: u8 = 2;
                    let mut ans = PackageVersionAnsCreator::new();
                    ans.package_identifier(MULTICAST_CONTROL_PACKAGE);
                    ans.package_version(MULTICAST_CONTROL_PACKAGE_VERSION);
                    answer.extend_from_slice(ans.build()).unwrap();
                }
                DownlinkRemoteSetup::McGroupDeleteReq(req) => {
                    let group_id = req.mc_group_id_header();
                    let mut ans = McGroupDeleteAnsCreator::new();
                    if self.sessions[group_id as usize].is_some() {
                        ans.mc_group_id_header(group_id);
                        self.sessions[group_id as usize] = None;
                    } else {
                        ans.mc_group_undefined(true);
                    }
                    answer.extend_from_slice(ans.build()).unwrap();
                }
                DownlinkRemoteSetup::McGroupStatusReq(r) => {
                    let bm = r.req_group_mask();
                    let mut ans = McGroupStatusAnsCreator::new();
                    let mut nb_total_groups = 0;
                    // enumerate the groups checking if they are active and requested
                    for (group_id, session) in self.sessions.iter().enumerate() {
                        if let Some(session) = session {
                            nb_total_groups += 1;
                            // check if the group is requested
                            if bm & (1 << group_id) != 0 {
                                ans.push(group_id as u8, session.multicast_addr())
                                    .expect("Failed to push group");
                            }
                        }
                    }
                    ans.nb_total_groups(nb_total_groups);
                    answer.extend_from_slice(ans.build()).unwrap();
                }
                m => {
                    warn!("Unhandled multicast message: {}", m);
                }
            }
        }
        if answer.is_empty() {
            Response::NoUpdate
        } else {
            // The answers are sent on the next regular uplink.
            scheduler.stage_multicast_setup(&answer);
            if let Some(group_id) = new_session {
                Response::NewSession { group_id }
            } else {
                Response::SetupAnswerStaged
            }
        }
    }

    pub(crate) fn matching_session(
        &mut self,
        multicast_addr: McAddr,
    ) -> Option<(u8, &mut Session)> {
        self.sessions.iter_mut().enumerate().find_map(|(group_id, s)| {
            if let Some(s) = s
                && s.multicast_addr() == multicast_addr
            {
                return Some((group_id as u8, s));
            }
            None
        })
    }
}

/// Rebuild the 32-bit frame counter of a multicast downlink from the 16 bits
/// carried on the wire. Returns `None` when the session cannot accept the
/// frame: it is a replay, it is past maxMcFCnt, or the session has expired.
///
/// The result is the lowest counter the session still accepts whose low 16
/// bits match `wire`. The caller checks the MIC, which covers all 32 bits, so
/// a frame from another 16-bit epoch is rejected there.
///
/// Unlike for unicast downlinks, there is no maximum gap: a group is only
/// bounded by maxMcFCnt, and a device may miss any number of frames of it.
/// Only this one candidate is tried, though. A device that misses 2^16 or more
/// frames in a row no longer finds the right epoch and stays deaf to the group
/// until a new McGroupSetupReq (TS005 recommends a small McFCnt range for this
/// reason).
fn next_multicast_fcnt_down(session: &Session, wire: u16) -> Option<u32> {
    let next = session.next_fcnt_down?;
    let candidate = (next & 0xFFFF_0000) | u32::from(wire);
    let fcnt = if candidate >= next {
        candidate
    } else {
        // The low half wrapped, so the frame belongs to the next 16-bit epoch.
        candidate.checked_add(0x1_0000)?
    };
    (fcnt <= session.max_fcnt_down()).then_some(fcnt)
}

impl From<Response> for mac::Response {
    fn from(m: Response) -> Self {
        mac::Response::Multicast(m)
    }
}

impl From<Response> for async_device::MulticastResponse {
    fn from(r: Response) -> async_device::MulticastResponse {
        match r {
            Response::NewSession { group_id } => {
                async_device::MulticastResponse::NewSession { group_id }
            }
            Response::SessionExpired { group_id } => {
                async_device::MulticastResponse::SessionExpired { group_id }
            }
            Response::DownlinkReceived { group_id, fcnt } => {
                async_device::MulticastResponse::DownlinkReceived { group_id, fcnt }
            }
            r => panic!("Invalid async_device::MulticastResponse::from {:?}", r),
        }
    }
}

impl Response {
    pub fn is_for_async_mc_response(&self) -> bool {
        matches!(
            self,
            Response::NewSession { .. }
                | Response::SessionExpired { .. }
                | Response::DownlinkReceived { .. }
        )
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use core::num::NonZeroU8;
    use lorawan::creator::{DataFrame, Payload};
    use lorawan::keys::{McAppSKey, McNetSKey};
    use lorawan::parser::{DataFrameType, DevAddr};

    /// A group of the tests: address and keys follow from its index.
    #[derive(Clone, Copy)]
    struct Group(u8);

    impl Group {
        fn addr(self) -> [u8; 4] {
            [0x78, 0x56, 0x34, self.0]
        }

        fn net_s_key(self) -> McNetSKey {
            McNetSKey::from([0x10 + self.0; 16])
        }

        fn app_s_key(self) -> McAppSKey {
            McAppSKey::from([0x20 + self.0; 16])
        }

        fn session(self, min_fcnt: u32, max_fcnt: u32) -> Session {
            Session::new(
                McAddr::from_wire_bytes(self.addr()),
                self.net_s_key(),
                self.app_s_key(),
                min_fcnt,
                max_fcnt,
            )
        }

        /// A multicast downlink of the group, as the server sends it.
        fn frame(self, fcnt: u32) -> heapless::Vec<u8, 256> {
            let mut buf = [0u8; 256];
            let nwk_crypto = DefaultCrypto::new(self.net_s_key().inner());
            let app_crypto = DefaultCrypto::new(self.app_s_key().inner());
            let frame = DataFrame {
                frame_type: DataFrameType::UnconfirmedDown,
                dev_addr: DevAddr::from_wire_bytes(self.addr()),
                fcnt,
                payload: Payload::Data { f_port: NonZeroU8::new(201).unwrap(), data: b"OPEN" },
                ..Default::default()
            };
            let packet = frame.build_into(&mut buf, &nwk_crypto, Some(&app_crypto)).unwrap();
            heapless::Vec::from_slice(packet).unwrap()
        }
    }

    const GROUP: Group = Group(0);

    /// A device in `GROUP`, with the given minMcFCnt and maxMcFCnt.
    fn multicast(min_fcnt: u32, max_fcnt: u32) -> Multicast {
        let mut mc = Multicast::new();
        mc.sessions[0] = Some(GROUP.session(min_fcnt, max_fcnt));
        mc
    }

    /// Receive `bytes`; returns the response and the payloads handed to the application.
    fn rx_bytes(mc: &mut Multicast, bytes: &mut [u8]) -> (Response, usize) {
        let mut dl: heapless::Vec<Downlink, 1> = heapless::Vec::new();
        let response = mc.handle_rx(&mut dl, bytes);
        for downlink in &dl {
            assert_eq!((downlink.fport, downlink.data.as_slice()), (201, b"OPEN".as_slice()));
        }
        (response, dl.len())
    }

    /// Whether the frame of `group` with this counter is accepted and its payload delivered.
    fn rx_group(mc: &mut Multicast, group: Group, fcnt: u32) -> bool {
        match rx_bytes(mc, &mut group.frame(fcnt)) {
            (Response::DownlinkReceived { group_id, fcnt: reported }, 1) => {
                assert_eq!((group_id, reported), (group.0, fcnt));
                true
            }
            (Response::NoUpdate, 0) => false,
            (response, payloads) => panic!("unexpected {response:?} with {payloads} payloads"),
        }
    }

    fn rx(mc: &mut Multicast, fcnt: u32) -> bool {
        rx_group(mc, GROUP, fcnt)
    }

    /// Whether the frame is accepted as the last one of the session, payload included.
    fn rx_last(mc: &mut Multicast, fcnt: u32) -> bool {
        matches!(
            rx_bytes(mc, &mut GROUP.frame(fcnt)),
            (Response::SessionExpired { group_id: 0 }, 1)
        )
    }

    #[test]
    fn first_frame_at_zero_is_accepted_once() {
        let mut mc = multicast(0, u32::MAX);
        assert!(rx(&mut mc, 0));
        assert!(!rx(&mut mc, 0));
        assert!(rx(&mut mc, 1));
        assert!(!rx(&mut mc, 0));
        assert!(!rx(&mut mc, 1));
    }

    #[test]
    fn stale_frames_are_rejected() {
        let mut mc = multicast(0, u32::MAX);
        for fcnt in [3, 4, 9] {
            assert!(rx(&mut mc, fcnt));
        }
        // A recorded stream cannot be played back, in order or not.
        for fcnt in [0, 3, 4, 8, 9] {
            assert!(!rx(&mut mc, fcnt));
        }
        assert!(rx(&mut mc, 10));
    }

    #[test]
    fn minimum_counter_is_inclusive() {
        let mut mc = multicast(5, u32::MAX);
        assert!(!rx(&mut mc, 0));
        assert!(!rx(&mut mc, 4));
        assert!(rx(&mut mc, 5));
        assert!(!rx(&mut mc, 5));
        assert!(rx(&mut mc, 6));
    }

    #[test]
    fn minimum_counter_above_16_bits() {
        let mut mc = multicast(0x1_0005, u32::MAX);
        // Same 16 bits on the wire as the minimum, one epoch earlier.
        assert!(!rx(&mut mc, 5));
        assert!(!rx(&mut mc, 0x1_0004));
        assert!(rx(&mut mc, 0x1_0005));
        assert!(!rx(&mut mc, 0x1_0005));
        assert!(rx(&mut mc, 0x1_0006));

        // The first frame may be in the epoch after the minimum's.
        let mut mc = multicast(0x1_FFF0, u32::MAX);
        assert!(rx(&mut mc, 0x2_0005));
        assert!(!rx(&mut mc, 0x1_FFF0));
    }

    #[test]
    fn counter_rolls_over_16_bits() {
        let mut mc = multicast(0xFFFE, u32::MAX);
        for fcnt in [0xFFFE, 0xFFFF, 0x1_0000, 0x1_0001] {
            assert!(rx(&mut mc, fcnt));
            assert!(!rx(&mut mc, fcnt));
        }
        assert!(!rx(&mut mc, 0xFFFF));
        assert!(!rx(&mut mc, 0));
    }

    #[test]
    fn missed_frames_do_not_lock_the_group_out() {
        let mut mc = multicast(0, u32::MAX);
        assert!(rx(&mut mc, 0));
        // Further ahead than a unicast downlink may jump.
        assert!(rx(&mut mc, 0x8000));
        assert!(rx(&mut mc, 0x1_0005));
        assert!(!rx(&mut mc, 0x8000));
        assert!(rx(&mut mc, 0x1_FFF0));
        assert!(rx(&mut mc, 0x2_FFEF));
        assert!(!rx(&mut mc, 0x1_FFF0));
    }

    /// Only the lowest counter matching the wire is tried, so a frame 2^16 or
    /// more ahead of the lowest one that is accepted fails the MIC check.
    #[test]
    fn gap_of_a_whole_epoch_is_not_bridged() {
        let mut mc = multicast(0, u32::MAX);
        assert!(rx(&mut mc, 0));
        assert!(!rx(&mut mc, 0x1_0001));
        // The rejected frame changed nothing, and 2^16 - 1 missed frames are fine.
        assert!(rx(&mut mc, 0x1_0000));
    }

    #[test]
    fn maximum_counter_is_the_last_frame() {
        let mut mc = multicast(0, 10);
        assert!(rx(&mut mc, 9));
        assert!(rx_last(&mut mc, 10));
        for fcnt in [10, 11, 0x1_000A] {
            assert!(!rx(&mut mc, fcnt));
        }

        // A session of a single frame.
        let mut mc = multicast(7, 7);
        assert!(!rx(&mut mc, 6));
        assert!(rx_last(&mut mc, 7));
        assert!(!rx(&mut mc, 7));

        // An empty range accepts nothing.
        let mut mc = multicast(8, 7);
        for fcnt in [7, 8, 9] {
            assert!(!rx(&mut mc, fcnt));
        }
    }

    #[test]
    fn frames_above_the_maximum_change_nothing() {
        let mut mc = multicast(0, 10);
        assert!(!rx(&mut mc, 11));
        assert!(!rx(&mut mc, 0xFFFF_FFFF));
        assert!(rx(&mut mc, 1));

        // The maximum cuts the epoch of the wire counter short.
        let mut mc = multicast(0xFFF0, 0x1_0002);
        assert!(!rx(&mut mc, 0x1_0003));
        assert!(rx(&mut mc, 0x1_0001));
        assert!(rx_last(&mut mc, 0x1_0002));
    }

    #[test]
    fn counter_space_ends_without_overflow() {
        let mut mc = multicast(0xFFFF_FFF0, u32::MAX);
        assert!(!rx(&mut mc, 0));
        assert!(rx(&mut mc, 0xFFFF_FFFE));
        assert!(!rx(&mut mc, 0xFFFF_FFF5));
        assert!(rx_last(&mut mc, 0xFFFF_FFFF));
        for fcnt in [0xFFFF_FFFF, 0, 0xFFFF] {
            assert!(!rx(&mut mc, fcnt));
        }
    }

    #[test]
    fn invalid_mic_changes_nothing() {
        let mut mc = multicast(0, 6);
        assert!(rx(&mut mc, 2));
        for fcnt in [3, 5, 6] {
            let mut forged = GROUP.frame(fcnt);
            *forged.last_mut().unwrap() ^= 0x01;
            assert!(matches!(rx_bytes(&mut mc, &mut forged), (Response::NoUpdate, 0)));
        }
        // Neither the counter nor the end of the session moved.
        assert!(rx(&mut mc, 3));
        assert!(rx(&mut mc, 5));
        assert!(rx_last(&mut mc, 6));
    }

    #[test]
    fn groups_keep_separate_counters() {
        let other = Group(1);
        let mut mc = multicast(0, u32::MAX);
        mc.sessions[1] = Some(other.session(0, 4));

        assert!(rx(&mut mc, 100));
        assert!(rx_group(&mut mc, other, 0));
        assert!(!rx(&mut mc, 100));
        assert!(!rx_group(&mut mc, other, 0));
        assert!(rx_group(&mut mc, other, 3));
        assert!(rx(&mut mc, 101));

        // One group expiring leaves the other running.
        assert!(matches!(
            rx_bytes(&mut mc, &mut other.frame(4)),
            (Response::SessionExpired { group_id: 1 }, 1)
        ));
        assert!(!rx_group(&mut mc, other, 4));
        assert!(rx(&mut mc, 102));
    }

    #[test]
    fn frame_with_the_keys_of_another_group_is_rejected() {
        let other = Group(1);
        let mut mc = multicast(0, u32::MAX);
        mc.sessions[1] = Some(other.session(0, u32::MAX));

        // Addressed to `GROUP`, protected with the keys of `other`.
        let mut buf = [0u8; 256];
        let frame = DataFrame {
            frame_type: DataFrameType::UnconfirmedDown,
            dev_addr: DevAddr::from_wire_bytes(GROUP.addr()),
            fcnt: 0,
            payload: Payload::Data { f_port: NonZeroU8::new(201).unwrap(), data: b"OPEN" },
            ..Default::default()
        };
        let len = frame
            .build_into(
                &mut buf,
                &DefaultCrypto::new(other.net_s_key().inner()),
                Some(&DefaultCrypto::new(other.app_s_key().inner())),
            )
            .unwrap()
            .len();
        assert!(matches!(rx_bytes(&mut mc, &mut buf[..len]), (Response::NoUpdate, 0)));
        assert!(rx(&mut mc, 0));
        assert!(rx_group(&mut mc, other, 0));
    }

    #[test]
    fn frame_of_an_unknown_group_is_rejected() {
        let mut mc = multicast(0, u32::MAX);
        assert!(!rx_group(&mut mc, Group(1), 0));
        assert!(!rx_group(&mut Multicast::new(), GROUP, 0));
    }

    #[test]
    fn replaced_session_starts_at_its_own_minimum() {
        let mut mc = multicast(0, 10);
        assert!(rx(&mut mc, 5));
        assert!(rx_last(&mut mc, 10));

        // Neither the last counter nor the expiry of the old session is kept.
        mc.sessions[0] = Some(GROUP.session(3, u32::MAX));
        assert!(!rx(&mut mc, 2));
        assert!(rx(&mut mc, 3));
        assert!(!rx(&mut mc, 3));
        assert!(rx(&mut mc, 11));
    }

    #[test]
    fn restored_session_rejects_what_was_received_before() {
        let mut mc = multicast(0x1_0000, u32::MAX);
        assert!(rx(&mut mc, 0x1_0007));

        // After a reset, the application continues one past the last counter.
        let mut mc = multicast(0x1_0007 + 1, u32::MAX);
        for fcnt in [0, 7, 0x1_0006, 0x1_0007] {
            assert!(!rx(&mut mc, fcnt));
        }
        assert!(rx(&mut mc, 0x1_0008));
    }

    #[test]
    fn deleted_session_rejects_its_frames() {
        let mut mc = multicast(0, u32::MAX);
        assert!(rx(&mut mc, 0));
        mc.sessions[0] = None;
        assert!(!rx(&mut mc, 1));

        // Set up again, the group starts from the minimum it is given.
        mc.sessions[0] = Some(GROUP.session(1, u32::MAX));
        assert!(!rx(&mut mc, 0));
        assert!(rx(&mut mc, 1));
    }
}
