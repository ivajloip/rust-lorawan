# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to [Semantic Versioning](https://semver.org/).

## Unreleased

- nb_device: a frame the device rejects (bad MIC, another network's frame) no
  longer ends the receive windows. Since the NbTrans retransmission change it
  put the device back to idle: RX2 was skipped and the uplink never completed
- Security: nb_device: with the `multicast` feature enabled, any data frame on
  FPort 201..=205 heard in a receive window, also one from another network,
  panicked the device, as did a downlink for the device on FPort 200. Reported
  by Marco Heite (@marco8154)
- multicast: a frame is handed to the multicast layer only when it is addressed
  to one of the device's groups (FPort range) or when a McKEKey is set (remote
  setup FPort). Frames for the device's own address on FPort 201..=205 are
  regular downlinks again, and enabling the `multicast` feature changes nothing
  for a device that does not set multicast up, nb_device included
- Security: multicast: reject replayed multicast downlinks. A frame with FCnt 0
  was accepted at any time and moved the session counter back to 0, so recorded
  frames of a group could be played back. The device now accepts the first frame
  from minMcFCnt on (included), then only counters that advance, up to maxMcFCnt
  (included), and rebuilds the 32-bit counter from the 16 bits on the wire.
  Reported by Marco Heite (@marco8154)
- multicast: the frame at maxMcFCnt is delivered to the application; it is
  reported as `MulticastResponse::SessionExpired` and its payload is taken with
  `take_downlink()`. It used to be dropped
- Breaking (unreleased API): `multicast::Session::fcnt_down` is now
  `next_fcnt_down`, the lowest counter the session still accepts. To continue a
  session after a reset, build it with the last received FCnt plus one
- Breaking: `RfConfig::bb` is now `RfConfig::modulation`, a `Modulation` that
  is LoRa, FSK or LR-FHSS. A `PhyRxTx` implementation gets the LoRa parameters
  with `rf.modulation.lora()`
- Add `PhyRxTx::MODULATION_SUPPORT` (LoRa only by default) for a radio to
  declare FSK and LR-FHSS support. A data rate is usable only when the radio
  covers a whole RP002 data rate option of the region
- Breaking: AS923 and EU433 no longer accept DR6 on a LoRa-only radio, since
  DR6 is part of the DR0 to DR7 option, which also needs FSK (DR7)
- A data rate set with `Device::set_datarate` (ADR disabled) is kept across
  joins, limited to what the default channels support. Enabling ADR again
  hands the data rate back to the network
- Add optional non-volatile storage to `async_device::Device` (`nvm` module).
  With a store (`Device::restore`, `Device::restore_with_seed`) the device
  follows the LoRaWAN 1.0.4 join rules: a persisted monotonic DevNonce and a
  JoinNonce replay check. Without a store nothing changes
- certification: persist the FPort 224 state in the identity and handle
  `DutFPort224DisableReq`; `Device::disable_certification` closes the port from
  the application
- certification: clip an EchoIncPayloadAns to the current data rate's maximum payload, counting the MAC answers it carries in FOpts
- Add `device.take_payload_dropped()` which signals the application to handle cases where pending MAC answers do not fit in FOpts, are sent automatically in FPort 0, and the application payload is dropped
- Move to Rust edition 2024 (requires Rust 1.85+)
- Add per-datarate receive-window timing to the async radio interface
- Deprecate NewSKey in favor of more commonly used NwkSKey
- Rename the defmt feature to defmt-03
- Add `class-c` feature flag
- Enable Adaptive Data Rate (ADR) by default: uplink FCtrl ADR bit, ADRACKReq
  after `ADR_ACK_LIMIT` missed downlinks, and data-rate backoff after
  `ADR_ACK_DELAY`. Controllable via `Device::set_adr` / `get_adr`.
- Add RU864 region (`region-ru864` feature)
- Add NbTrans automatic retransmission handling in `async_device` and
  `nb_device`. Confirmed uplinks wait `RETRANSMIT_TIMEOUT` before each repeat
  and before reporting `NoAck`, so `send()` returns later when no ACK arrives
- Breaking: `async_device::Timer` methods take `&self`; `at` and `delay_ms`
  return `impl Future` instead of being `async fn`
- Add `async_device::Timer::now_ms`: the monotonic milliseconds since the
  timer was created, or `None` when the timer keeps no clock
- Add join retransmission backoff per TS001 §7 (Table 56).
- Breaking: `join()` returns the new variant to signal application while
  backoff is due: `Error::DutyCycleBackoff { remaining_ms }`
- Breaking: `async_device::radio::PhyRxTx::tx` returns `Result<(), _>`. The
  `u32` was added to the RX window delays, and every radio returned 0; use
  `RxWindowTiming::offset_ms` to shift the windows

## [v0.12.1]

- Allow multilple RXC frames during RXC window ([#217](https://github.com/lora-rs/lora-rs/pull/217))
- Individually feature-gate all regions ([#216](https://github.com/lora-rs/lora-rs/pull/236))
- Fix log macro for error ([commit](https://github.com/lora-rs/lora-rs/pull/256/commits/99cb10b77baf0f1c51ae97b1830a80b4873864e1))

## [v0.12.0]

- Fixes bug related to FCntUp and confirmed uplink ([#182](https://github.com/lora-rs/lora-rs/pull/182))
- Extend PhyRxTx to support antenna gain and max power ([#159](https://github.com/lora-rs/lora-rs/pull/159))
- Implement Class C functionality for async_device ([#158](https://github.com/lora-rs/lora-rs/pull/159))
- Implement rapid subband acquisition, aka "Join Bias" for US915 & AU915
  ([#110](https://github.com/lora-rs/lora-rs/pull/110) / [#170](https://github.com/lora-rs/lora-rs/pull/170) )
- Develops `async_device` API to provide `JoinResponse` and `SendResponse` (#[144](https://github.com/lora-rs/lora-rs/pull/144))
- Develops `nb_device` API around sending a join to be consistent with  `async_device` (#[144](https://github.com/lora-rs/lora-rs/pull/144))
- Refactor `external-lora-phy` in `lorawan-device` as `lorawan-radio` in `lora-phy` ([#189](https://github.com/lora-rs/lora-rs/pull/189))
- Add `Timer` implementation based on embassy-time ([#171](https://github.com/lora-rs/lora-rs/pull/171))
- Use radio timeout for end of RX1 and RX2 windows; preamble detection cancels timeout ([#204](https://github.com/lora-rs/lora-rs/pull/204))
- Remove `async` feature-flag as async fn in traits is stable 

Change tracking starting at version 0.11.0.
