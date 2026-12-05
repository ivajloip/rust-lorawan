//! Compare this driver's SPI byte stream against Semtech's reference driver
//! (SWL2001, via the smtc-modem-cores bindings), and run the full LoRa
//! state machine against an emulated chip.
mod emulator;
mod fixtures;
use emulator::{Chip, FakeIv, FakeSpi, Mode, RxFate, get_emulated_sx1261};
use fixtures::{CommandStreamFixture, Delayer, Ops, get_sx126x, get_sx1262};

use crate::LoRa;
use crate::mod_params::{RadioError, RadioMode, RxMode};
use crate::mod_traits::RadioKind;
use crate::sx126x::{Register, Sx126x, Sx1261};
use lora_modulation::{Bandwidth, CodingRate, SpreadingFactor};
use smtc_modem_cores::sx126x::{
    Context, SleepCfg, sx126x_cad_exit_modes_e, sx126x_cad_params_t, sx126x_cad_symbs_e, sx126x_lora_bw_e,
    sx126x_lora_cr_e, sx126x_lora_pkt_len_modes_e, sx126x_lora_sf_e, sx126x_mod_params_lora_t, sx126x_pa_cfg_params_t,
    sx126x_pkt_params_lora_t, sx126x_pkt_types_e, sx126x_ramp_time_e, sx126x_standby_cfgs_e,
};

fn reference() -> Context<CommandStreamFixture> {
    Context::new(CommandStreamFixture::new())
}

#[tokio::test]
async fn test_sleep_cold_start() {
    let mut smtc_sx126x = Context::new(CommandStreamFixture::new());
    smtc_sx126x.set_sleep(SleepCfg::ColdStart);
    let mut sx1261 = get_sx126x();
    sx1261.set_sleep(false, &mut Delayer).await.unwrap();
    assert_eq!(sx1261.take_spi(), smtc_sx126x.inner);
}

#[tokio::test]
async fn test_sleep_warm_start() {
    let mut smtc_sx126x = Context::new(CommandStreamFixture::new());
    smtc_sx126x.set_sleep(SleepCfg::WarmStart);
    let mut sx1261 = get_sx126x();
    sx1261.set_sleep(true, &mut Delayer).await.unwrap();
    assert_eq!(sx1261.take_spi(), smtc_sx126x.inner);
}

#[tokio::test]
async fn test_standby() {
    let mut reference = reference();
    reference.set_standby(sx126x_standby_cfgs_e::SX126X_STANDBY_CFG_RC);
    let mut sx1261 = get_sx126x();
    sx1261.set_standby().await.unwrap();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

#[tokio::test]
async fn test_set_channel() {
    for freq in [433_000_000u32, 868_100_000, TEST_FREQ_HZ] {
        let mut reference = reference();
        reference.set_rf_freq(freq);
        let mut sx1261 = get_sx126x();
        sx1261.set_channel(freq).await.unwrap();
        assert_eq!(sx1261.take_spi(), reference.inner, "freq {freq}");
    }
}

#[tokio::test]
async fn test_modulation_params() {
    // Second case exercises the 500 kHz TxModulation workaround branch and
    // the low-data-rate-optimize flag
    let cases = [
        (
            SpreadingFactor::_7,
            Bandwidth::_125KHz,
            sx126x_lora_sf_e::SX126X_LORA_SF7,
            sx126x_lora_bw_e::SX126X_LORA_BW_125,
            0u8,
        ),
        (
            SpreadingFactor::_12,
            Bandwidth::_500KHz,
            sx126x_lora_sf_e::SX126X_LORA_SF12,
            sx126x_lora_bw_e::SX126X_LORA_BW_500,
            0u8,
        ),
        (
            SpreadingFactor::_11,
            Bandwidth::_125KHz,
            sx126x_lora_sf_e::SX126X_LORA_SF11,
            sx126x_lora_bw_e::SX126X_LORA_BW_125,
            1u8,
        ),
        // symbol duration exactly 16.384ms
        (
            SpreadingFactor::_12,
            Bandwidth::_250KHz,
            sx126x_lora_sf_e::SX126X_LORA_SF12,
            sx126x_lora_bw_e::SX126X_LORA_BW_250,
            1u8,
        ),
        // symbol duration exactly 16.384ms
        (
            SpreadingFactor::_9,
            Bandwidth::_31KHz,
            sx126x_lora_sf_e::SX126X_LORA_SF9,
            sx126x_lora_bw_e::SX126X_LORA_BW_031,
            1u8,
        ),
    ];
    for (sf, bw, c_sf, c_bw, ldro) in cases {
        let mut reference = reference();
        reference.set_lora_mod_params(&sx126x_mod_params_lora_t {
            sf: c_sf,
            bw: c_bw,
            cr: sx126x_lora_cr_e::SX126X_LORA_CR_4_5,
            ldro,
        });
        let mut sx1261 = get_sx126x();
        let mdltn_params = sx1261
            .create_modulation_params(sf, bw, CodingRate::_4_5, TEST_FREQ_HZ)
            .unwrap();
        assert_eq!(mdltn_params.low_data_rate_optimize, ldro, "ldro for {sf:?}/{bw:?}");
        sx1261.set_modulation_params(&mdltn_params).await.unwrap();
        assert_eq!(sx1261.take_spi(), reference.inner, "{sf:?}/{bw:?}");
    }
}

#[test]
fn test_all_modulation_params_for_ldro() {
    // LDRO per (SF and BW), Semtech ral_compute_lora_ldro table
    let expected: [(SpreadingFactor, [u8; 10]); 8] = [
        (SpreadingFactor::_5, [1, 1, 1, 1, 1, 0, 0, 0, 0, 0]),
        (SpreadingFactor::_6, [1, 1, 1, 1, 1, 0, 0, 0, 0, 0]),
        (SpreadingFactor::_7, [1, 1, 1, 1, 1, 0, 0, 0, 0, 0]),
        (SpreadingFactor::_8, [1, 1, 1, 1, 1, 0, 0, 0, 0, 0]),
        (SpreadingFactor::_9, [1, 1, 1, 1, 1, 1, 0, 0, 0, 0]),
        (SpreadingFactor::_10, [1, 1, 1, 1, 1, 1, 1, 0, 0, 0]),
        (SpreadingFactor::_11, [1, 1, 1, 1, 1, 1, 1, 1, 0, 0]),
        (SpreadingFactor::_12, [1, 1, 1, 1, 1, 1, 1, 1, 1, 0]),
    ];
    let bws = [
        Bandwidth::_7KHz,
        Bandwidth::_10KHz,
        Bandwidth::_15KHz,
        Bandwidth::_20KHz,
        Bandwidth::_31KHz,
        Bandwidth::_41KHz,
        Bandwidth::_62KHz,
        Bandwidth::_125KHz,
        Bandwidth::_250KHz,
        Bandwidth::_500KHz,
    ];

    let sx1261 = get_sx126x();
    for (sf, row) in expected {
        for (bw, want) in bws.iter().zip(row) {
            let params = sx1261
                .create_modulation_params(sf, *bw, CodingRate::_4_5, TEST_FREQ_HZ)
                .unwrap();
            assert_eq!(params.low_data_rate_optimize, want, "ldro for {sf:?}/{bw:?}");
        }
    }
}

#[tokio::test]
async fn test_packet_params() {
    for iq_inverted in [false, true] {
        let mut reference = reference();
        reference.set_lora_pkt_params(&sx126x_pkt_params_lora_t {
            preamble_len_in_symb: 8,
            header_type: sx126x_lora_pkt_len_modes_e::SX126X_LORA_PKT_EXPLICIT,
            pld_len_in_bytes: 32,
            crc_is_on: true,
            invert_iq_is_on: iq_inverted,
        });
        let mut sx1261 = get_sx126x();
        let mdltn_params = sx1261
            .create_modulation_params(SpreadingFactor::_7, Bandwidth::_125KHz, CodingRate::_4_5, TEST_FREQ_HZ)
            .unwrap();
        let pkt_params = sx1261
            .create_packet_params(8, false, 32, true, iq_inverted, &mdltn_params)
            .unwrap();
        sx1261.set_packet_params(&pkt_params).await.unwrap();
        assert_eq!(sx1261.take_spi(), reference.inner, "iq_inverted {iq_inverted}");
    }
}

#[tokio::test]
async fn test_sync_word() {
    // Our driver skips the read-modify-write and writes the known reset
    // values (0x14 0x24) with the sync nibbles applied; prime the reference
    // with those reset values and both land on the same register write.
    let mut fixture = CommandStreamFixture::new();
    fixture.prime_read(&[0x1D, 0x07, 0x40, 0x00], &[0x14, 0x24]);
    let mut reference = Context::new(fixture);
    reference.set_lora_sync_word(0x34);
    match reference.inner.writes()[..] {
        [Ops::Write(bytes)] => assert_eq!(bytes, &[0x0D, 0x07, 0x40, 0x34, 0x44]),
        ref other => panic!("unexpected write stream {other:?}"),
    }
    // 0x34 -> [0x34, 0x44] legacy mapping is asserted in
    // mod_params::tests::test_sync_word_legacy_mapping
}

#[tokio::test]
async fn test_runtime_sync_word() {
    // The runtime setter skips the reference's read-modify-write and writes
    // both bytes directly; prime the reference with the reset values so both
    // land on the same register write. The reference API takes the legacy
    // single-byte form, ours the 16-bit register form.
    let mut fixture = CommandStreamFixture::new();
    fixture.prime_read(&[0x1D, 0x07, 0x40, 0x00], &[0x14, 0x24]);
    let mut reference = Context::new(fixture);
    reference.set_lora_sync_word(0x34);

    let mut sx1261 = get_sx126x();
    sx1261.set_lora_sync_word(0x3444).await.unwrap();
    assert_eq!(sx1261.take_spi().writes(), reference.inner.writes());

    // sync words with no legacy equivalent reach the registers unchanged
    let mut sx1261 = get_sx126x();
    sx1261.set_lora_sync_word(0xAB12).await.unwrap();
    match sx1261.take_spi().writes()[..] {
        [Ops::Write(bytes)] => assert_eq!(bytes, &[0x0D, 0x07, 0x40, 0xAB, 0x12]),
        ref other => panic!("unexpected write stream {other:?}"),
    }
}

#[tokio::test]
async fn test_buffer_base_address() {
    let mut reference = reference();
    reference.set_buffer_base_address(0, 0);
    let mut sx1261 = get_sx126x();
    sx1261.set_tx_rx_buffer_base_address(0, 0).await.unwrap();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

#[tokio::test]
async fn test_write_buffer() {
    let payload = b"hello reference driver";
    let mut reference = reference();
    reference.write_buffer(0, payload);
    let mut sx1261 = get_sx126x();
    sx1261.set_payload(payload).await.unwrap();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

#[tokio::test]
async fn test_set_tx() {
    let mut reference = reference();
    reference.set_tx(0);
    let mut sx1261 = get_sx126x();
    sx1261.do_tx().await.unwrap();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

#[tokio::test]
async fn test_dio_irq_params() {
    // Transmit mode masks: TxDone | RxTxTimeout
    let mask = 0x0201;
    let mut reference = reference();
    reference.set_dio_irq_params(mask, mask, 0, 0);
    let mut sx1261 = get_sx126x();
    sx1261.set_irq_params(Some(RadioMode::Transmit)).await.unwrap();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

#[tokio::test]
async fn test_clear_irq_status() {
    let mut reference = reference();
    reference.clear_irq_status(0xFFFF);
    let mut sx1261 = get_sx126x();
    sx1261.clear_irq_status().await.unwrap();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

#[tokio::test]
async fn test_do_rx() {
    // (mode, symbol timeout the driver programs, SetRx timeout in rtc steps)
    let cases = [
        ("continuous", RxMode::Continuous, 0u8, 0xFFFFFF_u32),
        ("single8", RxMode::Single(8), 8, 0),
        // wall-clock close: no symbol timeout, SetRx at 64 ticks/ms
        ("single_72ms", RxMode::SingleMs(72), 0, 72 * 64),
    ];
    for (label, mode, symbs, rtc_timeout) in cases {
        let mut reference = reference();
        reference.stop_timer_on_preamble(true);
        reference.set_lora_symb_nb_timeout(symbs);
        reference.cfg_rx_boosted(true);
        reference.set_rx_with_timeout_in_rtc_step(rtc_timeout);

        let mut sx1261 = get_sx126x();
        sx1261.do_rx(mode).await.unwrap();
        assert_eq!(sx1261.take_spi(), reference.inner, "{label}");
    }
}

#[tokio::test]
async fn test_do_cad() {
    let mut reference = reference();
    reference.cfg_rx_boosted(true);
    reference.set_cad_params(&sx126x_cad_params_t {
        cad_symb_nb: sx126x_cad_symbs_e::SX126X_CAD_08_SYMB,
        cad_detect_peak: 7 + 13, // SF7 + 13, per Semtech's CAD application note
        cad_detect_min: 10,
        cad_exit_mode: sx126x_cad_exit_modes_e::SX126X_CAD_ONLY,
        cad_timeout: 0,
    });
    reference.set_cad();

    let mut sx1261 = get_sx126x();
    let mdltn_params = sx1261
        .create_modulation_params(SpreadingFactor::_7, Bandwidth::_125KHz, CodingRate::_4_5, TEST_FREQ_HZ)
        .unwrap();
    sx1261.do_cad(&mdltn_params).await.unwrap();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

#[tokio::test]
async fn test_get_rx_payload() {
    // Chip reports 4 bytes at offset 0. Ours reads a status byte our
    // reference discards via a NOP write; wire streams are canonically equal.
    let mut sx1261 = get_sx126x();
    sx1261.spi_mut().prime_read(&[0x13], &[0x00, 4, 0]);
    let mdltn_params = sx1261
        .create_modulation_params(SpreadingFactor::_7, Bandwidth::_125KHz, CodingRate::_4_5, TEST_FREQ_HZ)
        .unwrap();
    let pkt_params = sx1261
        .create_packet_params(8, false, 255, true, false, &mdltn_params)
        .unwrap();
    let mut buf = [0u8; 255];
    let len = sx1261.get_rx_payload(&pkt_params, &mut buf).await.unwrap();
    assert_eq!(len, 4);

    let mut reference = reference();
    let (_, rx_status) = reference.get_rx_buffer_status();
    let mut c_buf = [0u8; 4];
    reference.read_buffer(rx_status.buffer_start_pointer, &mut c_buf);
    assert_eq!(sx1261.take_spi(), reference.inner);
}

#[tokio::test]
async fn test_get_packet_status() {
    // Raw chip bytes: rssi 160, snr 20, signal rssi 162
    let mut sx1261 = get_sx126x();
    sx1261.spi_mut().prime_read(&[0x14], &[0x00, 160, 20, 162]);
    let pkt_status = sx1261.get_rx_packet_status().await.unwrap();

    let mut fixture = CommandStreamFixture::new();
    fixture.prime_read(&[0x14, 0x00], &[160, 20, 162]);
    let mut reference = Context::new(fixture);
    let (_, c_status) = reference.get_lora_pkt_status();

    // Byte streams and the whole-unit values both match the reference
    assert_eq!(sx1261.take_spi(), reference.inner);
    assert_eq!(pkt_status.rssi.dbm(), c_status.rssi_pkt_in_dbm as i16);
    assert_eq!(pkt_status.snr.db(), c_status.snr_pkt_in_db as i16);
    // and the chip's own resolution is kept: -80 dBm, 5 dB
    assert_eq!(pkt_status.rssi.quarter_dbm(), -320);
    assert_eq!(pkt_status.snr.quarter_db(), 20);
}

#[tokio::test]
async fn test_get_packet_status_half_db() {
    // Odd raw values: rssi 179 = -89.5 dBm, snr 0xF9 = -7 = -1.75 dB, snr 10 = 2.5 dB
    for (raw_rssi, raw_snr) in [(179u8, 0xF9u8), (179, 10), (0, 0x80), (255, 0x7F)] {
        let mut sx1261 = get_sx126x();
        sx1261.spi_mut().prime_read(&[0x14], &[0x00, raw_rssi, raw_snr, 0]);
        let pkt_status = sx1261.get_rx_packet_status().await.unwrap();

        let mut fixture = CommandStreamFixture::new();
        fixture.prime_read(&[0x14, 0x00], &[raw_rssi, raw_snr, 0]);
        let mut reference = Context::new(fixture);
        let (_, c_status) = reference.get_lora_pkt_status();

        assert_eq!(pkt_status.rssi.quarter_dbm(), -2 * raw_rssi as i16);
        assert_eq!(pkt_status.snr.quarter_db(), raw_snr as i8 as i16);
        assert_eq!(
            pkt_status.rssi.dbm(),
            c_status.rssi_pkt_in_dbm as i16,
            "rssi raw {raw_rssi}"
        );
        assert_eq!(pkt_status.snr.db(), c_status.snr_pkt_in_db as i16, "snr raw {raw_snr}");
    }
}

#[tokio::test]
async fn test_get_rssi() {
    let mut sx1261 = get_sx126x();
    sx1261.spi_mut().prime_read(&[0x15], &[0x00, 161]);
    let rssi = sx1261.get_rssi().await.unwrap();

    let mut fixture = CommandStreamFixture::new();
    fixture.prime_read(&[0x15, 0x00], &[161]);
    let mut reference = Context::new(fixture);
    let (_, c_rssi) = reference.get_rssi_inst();

    assert_eq!(sx1261.take_spi(), reference.inner);
    assert_eq!(rssi, c_rssi);
}

#[tokio::test]
async fn test_get_irq_status() {
    use crate::mod_traits::IrqState;
    let mut sx1261 = get_sx126x();
    sx1261.spi_mut().prime_read(&[0x12], &[0x00, 0x00, 0x01]); // TxDone
    let state = sx1261.process_irq_event(RadioMode::Transmit, false).await.unwrap();
    assert!(matches!(state, Some(IrqState::Done)));

    let mut fixture = CommandStreamFixture::new();
    fixture.prime_read(&[0x12, 0x00], &[0x00, 0x01]);
    let mut reference = Context::new(fixture);
    let (_, c_irq) = reference.get_irq_status();

    assert_eq!(sx1261.take_spi(), reference.inner);
    assert_eq!(c_irq, 0x0001);
}

#[tokio::test]
async fn test_ensure_ready_after_sleep() {
    // Waking from sleep: ours writes GetStatus + NOP, the reference reads one
    // status byte after GetStatus — same bytes on the wire
    let mut sx1261 = get_sx126x();
    sx1261.ensure_ready(RadioMode::Sleep).await.unwrap();

    let mut reference = reference();
    reference.get_status();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

#[tokio::test]
async fn test_calibrate_image() {
    // Our band table follows datasheet Table 9-2. The reference's Hz helper
    // (cal_img_in_mhz) computes ceil(band_end/4) instead, which lands one
    // step short of the table for most bands (e.g. 928 MHz -> 0xE8 vs 0xE9),
    // so compare against cal_img with the table bytes.
    let cases = [
        (903_900_000u32, 0xE1u8, 0xE9u8),
        (868_100_000, 0xD7, 0xDB),
        (433_000_000, 0x6B, 0x6F),
    ];
    for (freq_hz, f1, f2) in cases {
        let mut reference = reference();
        reference.cal_img(f1, f2);
        let mut sx1261 = get_sx126x();
        sx1261.calibrate_image(freq_hz).await.unwrap();
        assert_eq!(sx1261.take_spi(), reference.inner, "freq {freq_hz}");
    }
}

#[tokio::test]
async fn test_tx_continuous_wave() {
    let mut reference = reference();
    reference.set_tx_cw();
    let mut sx1261 = get_sx126x();
    sx1261.set_tx_continuous_wave_mode().await.unwrap();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

/// Reference-side mirror of one row of datasheet Table 13-21 (PA Operating
/// Modes with Optimal Settings): SetPaConfig values + the SetTxParams power
/// the chip should be handed for a requested dBm. The table itself lives in
/// our driver; SWL2001 leaves it to the BSP layer, so the C driver is fed
/// these values and verifies the command encoding around them.
fn reference_tx_power(
    reference: &mut Context<CommandStreamFixture>,
    pa_duty_cycle: u8,
    hp_max: u8,
    device_sel: u8,
    tx_power: i8,
    ramp: sx126x_ramp_time_e,
) {
    reference.set_pa_cfg(&sx126x_pa_cfg_params_t {
        pa_duty_cycle,
        hp_max,
        device_sel,
        pa_lut: 0x01,
    });
    reference.set_tx_params(tx_power, ramp);
}

#[tokio::test]
async fn test_tx_power_sx1261() {
    // (requested dBm, paDutyCycle, hpMax, SetTxParams power)
    // -30 clamps to the low-power PA floor of -17
    let cases = [
        (15i32, 0x06u8, 0x00u8, 14i8),
        (14, 0x04, 0x00, 14),
        (10, 0x01, 0x00, 13),
        (0, 0x01, 0x00, 3),
        (-17, 0x01, 0x00, -14),
        (-30, 0x01, 0x00, -14),
    ];
    for (dbm, duty, hp_max, tx_power) in cases {
        let mut reference = reference();
        reference_tx_power(
            &mut reference,
            duty,
            hp_max,
            1, // device_sel: SX1261
            tx_power,
            sx126x_ramp_time_e::SX126X_RAMP_40_US,
        );
        let mut sx1261 = get_sx126x();
        sx1261.set_tx_power_and_ramp_time(dbm, None, true).await.unwrap();
        assert_eq!(sx1261.take_spi(), reference.inner, "{dbm} dBm");
    }
}

#[tokio::test]
async fn test_tx_power_sx1262() {
    // The high-power path first applies the TX clamp workaround (datasheet
    // §15.2), matching the reference's cfg_tx_clamp read-modify-write.
    // 30 clamps to 22. The discrete SX1262 takes datasheet Table 13-21
    // throughout: the 14 dBm-and-below rows keep PA config 0x02/0x02 and
    // interpolate SetTxParams from the +22 setpoint (txp + 8); the ST table
    // for that row belongs to the Stm32wl variant only.
    // 21 interpolates within the +22 row (the old range code over-commanded
    // 22 for a 21 dBm request)
    let cases = [
        (22i32, 0x04u8, 0x07u8, 22i8),
        (30, 0x04, 0x07, 22),
        (21, 0x04, 0x07, 21),
        (20, 0x03, 0x05, 22),
        (17, 0x02, 0x03, 22),
        (14, 0x02, 0x02, 22),
        (-9, 0x02, 0x02, -1),
    ];
    for (dbm, duty, hp_max, tx_power) in cases {
        let mut reference = reference();
        reference.cfg_tx_clamp();
        reference_tx_power(
            &mut reference,
            duty,
            hp_max,
            0, // device_sel: SX1262
            tx_power,
            sx126x_ramp_time_e::SX126X_RAMP_40_US,
        );
        let mut sx1262 = get_sx1262();
        sx1262.set_tx_power_and_ramp_time(dbm, None, true).await.unwrap();
        assert_eq!(sx1262.take_spi(), reference.inner, "{dbm} dBm");
    }
}

#[tokio::test]
async fn test_tx_power_init_ramp() {
    // Outside TX prep (e.g. at init) the driver uses the slower 200 us ramp
    let mut reference = reference();
    reference_tx_power(&mut reference, 0x01, 0x00, 1, 3, sx126x_ramp_time_e::SX126X_RAMP_200_US);
    let mut sx1261 = get_sx126x();
    sx1261.set_tx_power_and_ramp_time(0, None, false).await.unwrap();
    assert_eq!(sx1261.take_spi(), reference.inner);
}

const TEST_FREQ_HZ: u32 = 903_900_000;

fn modulation(lora: &mut LoRa<impl RadioKind, Delayer>) -> crate::mod_params::ModulationParams {
    lora.create_modulation_params(SpreadingFactor::_7, Bandwidth::_125KHz, CodingRate::_4_5, TEST_FREQ_HZ)
        .unwrap()
}

#[tokio::test]
async fn test_emulated_tx_end_to_end() {
    let chip = Chip::new();
    let mut lora = LoRa::new(get_emulated_sx1261(&chip), true, Delayer).await.unwrap();

    let mdltn_params = modulation(&mut lora);
    let mut tx_pkt_params = lora
        .create_tx_packet_params(8, false, true, false, &mdltn_params)
        .unwrap();

    let payload = b"hello lora";
    lora.prepare_for_tx(&mdltn_params, &mut tx_pkt_params, 10, payload)
        .await
        .unwrap();
    lora.tx().await.unwrap();

    chip.with_model(|m| {
        assert_eq!(m.tx_log.len(), 1);
        assert_eq!(m.tx_log[0].payload, payload);
        assert_eq!(m.mode, Mode::Standby);

        // Frequency round-trips through the chip's PLL-step encoding
        let hz = (m.tx_log[0].frequency_raw as u64 * 32_000_000) >> 25;
        assert!((hz as i64 - TEST_FREQ_HZ as i64).abs() <= 1, "freq {hz}");

        // LoRa public network sync word 0x34 lands in register 0x0740 as 0x34 0x44
        assert_eq!(m.registers[&0x0740], 0x34);
        assert_eq!(m.registers[&0x0741], 0x44);
    });
}

#[tokio::test]
async fn test_emulated_rx_end_to_end() {
    let chip = Chip::new();
    let mut lora = LoRa::new(get_emulated_sx1261(&chip), true, Delayer).await.unwrap();

    let mdltn_params = modulation(&mut lora);
    let rx_pkt_params = lora
        .create_rx_packet_params(8, false, 255, true, false, &mdltn_params)
        .unwrap();
    lora.prepare_for_rx(RxMode::Continuous, &mdltn_params, &rx_pkt_params)
        .await
        .unwrap();

    chip.inject_rx(b"ping", -80, 5);

    let mut buf = [0u8; 255];
    let (len, status) = lora.rx(&rx_pkt_params, &mut buf).await.unwrap();
    assert_eq!(&buf[..len as usize], b"ping");
    assert_eq!(status.rssi.dbm(), -80);
    assert_eq!(status.snr.db(), 5);
}

#[tokio::test]
async fn test_emulated_rx_crc_error_is_reported_not_handed_up() {
    let chip = Chip::new();
    let mut lora = LoRa::new(get_emulated_sx1261(&chip), true, Delayer).await.unwrap();

    let mdltn_params = modulation(&mut lora);
    let rx_pkt_params = lora
        .create_rx_packet_params(8, false, 255, true, false, &mdltn_params)
        .unwrap();
    lora.prepare_for_rx(RxMode::Continuous, &mdltn_params, &rx_pkt_params)
        .await
        .unwrap();

    // RxDone together with CrcErr: the chip received something, and it was
    // not what was sent.
    chip.inject_rx_with_fate(b"garbled", -100, -8, RxFate::CrcError);

    let mut buf = [0u8; 255];
    assert!(matches!(
        lora.rx(&rx_pkt_params, &mut buf).await,
        Err(RadioError::CrcError)
    ));

    // Continuous receive stays armed: the next intact packet arrives.
    chip.inject_rx(b"clean", -80, 5);
    let (len, _) = lora.rx(&rx_pkt_params, &mut buf).await.unwrap();
    assert_eq!(&buf[..len as usize], b"clean");
}

#[tokio::test]
async fn test_emulated_rx_header_error_is_reported() {
    let chip = Chip::new();
    let mut lora = LoRa::new(get_emulated_sx1261(&chip), true, Delayer).await.unwrap();

    let mdltn_params = modulation(&mut lora);
    let rx_pkt_params = lora
        .create_rx_packet_params(8, false, 255, true, false, &mdltn_params)
        .unwrap();
    lora.prepare_for_rx(RxMode::Continuous, &mdltn_params, &rx_pkt_params)
        .await
        .unwrap();

    // HeaderErr and no RxDone: nothing was received.
    chip.inject_rx_with_fate(b"", -110, -12, RxFate::HeaderError);

    let mut buf = [0u8; 255];
    assert!(matches!(
        lora.rx(&rx_pkt_params, &mut buf).await,
        Err(RadioError::HeaderError)
    ));
}

#[tokio::test]
async fn test_emulated_rx_switch_channel() {
    let chip = Chip::new();
    let mut lora = LoRa::new(get_emulated_sx1261(&chip), true, Delayer).await.unwrap();

    let mdltn_params = modulation(&mut lora);
    let rx_pkt_params = lora
        .create_rx_packet_params(8, false, 255, true, false, &mdltn_params)
        .unwrap();
    lora.prepare_for_rx(RxMode::Continuous, &mdltn_params, &rx_pkt_params)
        .await
        .unwrap();
    lora.start_rx().await.unwrap();
    chip.with_model(|m| {
        assert_eq!(m.mode, Mode::Rx);
        assert_eq!(
            m.frequency_raw,
            Sx126x::<FakeSpi, FakeIv, Sx1261>::convert_freq_in_hz_to_pll_step(TEST_FREQ_HZ)
        );
    });

    // switch while receiving: chip must end up back in RX on the new
    // frequency, and the switched-to session must still receive (the model
    // delivers a pending packet at SetRx time, i.e. through the switch's
    // own re-enter into RX)
    chip.inject_rx(b"hop", -80, 5);
    let new_freq = TEST_FREQ_HZ + 200_000;
    lora.rx_switch_channel(new_freq).await.unwrap();
    chip.with_model(|m| {
        assert_eq!(m.mode, Mode::Rx);
        assert_eq!(
            m.frequency_raw,
            Sx126x::<FakeSpi, FakeIv, Sx1261>::convert_freq_in_hz_to_pll_step(new_freq)
        );
    });

    let mut buf = [0u8; 255];
    let (len, _) = lora.complete_rx(&rx_pkt_params, &mut buf).await.unwrap();
    assert_eq!(&buf[..len as usize], b"hop");

    // switching while not receiving is rejected
    lora.sleep(true).await.unwrap();
    assert_eq!(
        lora.rx_switch_channel(TEST_FREQ_HZ).await,
        Err(crate::mod_params::RadioError::InvalidRadioMode)
    );
}

#[tokio::test]
async fn test_emulated_sleep_and_wake() {
    let chip = Chip::new();
    let mut lora = LoRa::new(get_emulated_sx1261(&chip), true, Delayer).await.unwrap();

    lora.sleep(true).await.unwrap();
    chip.with_model(|m| assert_eq!(m.mode, Mode::Sleep));

    // Wake back up into a working tx
    let mdltn_params = modulation(&mut lora);
    let mut tx_pkt_params = lora
        .create_tx_packet_params(8, false, true, false, &mdltn_params)
        .unwrap();
    lora.prepare_for_tx(&mdltn_params, &mut tx_pkt_params, 10, b"wake")
        .await
        .unwrap();
    lora.tx().await.unwrap();
    chip.with_model(|m| {
        assert_eq!(m.tx_log.len(), 1);
        assert_eq!(m.tx_log[0].payload, b"wake");
    });
}

#[tokio::test]
async fn test_init_rejects_impossible_retention_count() {
    for count in [5, 0xFF] {
        let chip = Chip::new();
        chip.with_model(|m| m.registers.insert(Register::RetentionList as u16, count));
        let got = get_emulated_sx1261(&chip).init_lora(0x3444).await;
        assert!(
            matches!(got, Err(RadioError::InvalidConfiguration)),
            "count {count}: {got:?}"
        );
    }
}

#[tokio::test]
async fn test_retention_list_skips_register_already_present() {
    // One entry, RxGain (0x08AC): adding it again must not rewrite the list.
    const RETENTION_READ: [u8; 4] = [0x1D, 0x02, 0x9F, 0x00];
    const RETENTION_WITH_RX_GAIN: [u8; 9] = [1, 0x08, 0xAC, 0, 0, 0, 0, 0, 0];

    let mut sx1261 = get_sx126x();
    sx1261.spi_mut().prime_read(&RETENTION_READ, &RETENTION_WITH_RX_GAIN);

    assert_eq!(sx1261.add_register_to_retention_list(Register::RxGain).await, Ok(()));
    assert!(sx1261.take_spi().writes().is_empty());
}

#[tokio::test]
async fn test_retention_list_full_rejects_new_register() {
    // Four entries, none of them TxModulation (0x0889).
    const RETENTION_READ: [u8; 4] = [0x1D, 0x02, 0x9F, 0x00];
    const RETENTION_FULL: [u8; 9] = [4, 0x08, 0xAC, 0x07, 0x36, 0x08, 0xE2, 0x08, 0xE5];

    let mut sx1261 = get_sx126x();
    sx1261.spi_mut().prime_read(&RETENTION_READ, &RETENTION_FULL);

    assert_eq!(
        sx1261.add_register_to_retention_list(Register::TxModulation).await,
        Err(RadioError::InvalidConfiguration)
    );
    assert!(sx1261.take_spi().writes().is_empty());
}

#[tokio::test]
async fn test_init_lora_composed() {
    // The whole init_lora sequence against the reference calls chained in
    // the same order. Writes-only comparison, same as the single sync-word
    // test: the C sync word setter is a read-modify-write where ours writes
    // the known reset-derived values directly, so the read halves differ by
    // design (primed with the reset values, the write halves converge).
    const RETENTION_READ: [u8; 4] = [0x1D, 0x02, 0x9F, 0x00];
    const RETENTION_AFTER_RX_GAIN: [u8; 9] = [1, 0x08, 0xAC, 0, 0, 0, 0, 0, 0];

    let mut reference_radio = reference();
    reference_radio.set_dio2_as_rf_sw_ctrl(true);
    reference_radio.set_pkt_type(sx126x_pkt_types_e::SX126X_PKT_TYPE_LORA);
    reference_radio
        .inner
        .prime_read(&[0x1D, 0x07, 0x40, 0x00], &[0x14, 0x24]);
    reference_radio.set_lora_sync_word(0x34);
    reference_radio.set_buffer_base_address(0, 0);
    // Retention list, mirroring ours' one-register-at-a-time factoring; the
    // queued second response lets the second add see the first (the batch
    // form add_registers_to_retention_list(&[both]) would collapse this to
    // one read + one write — a different transaction count by design)
    reference_radio.inner.prime_read(&RETENTION_READ, &[0u8; 9]);
    reference_radio.add_registers_to_retention_list(&[0x08AC]);
    reference_radio
        .inner
        .prime_read(&RETENTION_READ, &RETENTION_AFTER_RX_GAIN);
    reference_radio.add_registers_to_retention_list(&[0x0889]);

    let mut sx1261 = get_sx126x();
    sx1261.spi_mut().prime_read(&RETENTION_READ, &[0u8; 9]);
    sx1261.spi_mut().prime_read(&RETENTION_READ, &RETENTION_AFTER_RX_GAIN);
    sx1261.init_lora(0x3444).await.unwrap();

    assert_eq!(sx1261.take_spi().writes(), reference_radio.inner.writes());
}

#[tokio::test]
async fn test_emulated_cad_end_to_end() {
    let chip = Chip::new();
    let mut lora = LoRa::new(get_emulated_sx1261(&chip), true, Delayer).await.unwrap();

    // Quiet channel
    let mdltn_params = modulation(&mut lora);
    lora.prepare_for_cad(&mdltn_params).await.unwrap();
    assert!(!lora.cad(&mdltn_params).await.unwrap());

    // Busy channel
    chip.with_model(|m| m.cad_activity = true);
    lora.prepare_for_cad(&mdltn_params).await.unwrap();
    assert!(lora.cad(&mdltn_params).await.unwrap());

    // CAD completion returns the chip to standby and the wrapper's cached
    // mode follows, so another cad() requires a fresh prepare_for_cad
    chip.with_model(|m| assert_eq!(m.mode, Mode::Standby));
    assert!(matches!(
        lora.cad(&mdltn_params).await,
        Err(crate::mod_params::RadioError::InvalidRadioMode)
    ));
}

/// A wake-up with no CAD flag behind it must not end the CAD. On STM32WL an
/// interrupt that fires after its awaiting operation was cancelled stays
/// latched and ends the next wait at once (lora-rs/lora-rs#418); the driver
/// has to go back to waiting and hand back the chip's real result.
#[tokio::test]
async fn test_emulated_cad_rides_through_spurious_wake() {
    let chip = Chip::new();
    let mut lora = LoRa::new(get_emulated_sx1261(&chip), true, Delayer).await.unwrap();
    let mdltn_params = modulation(&mut lora);

    chip.with_model(|m| {
        m.cad_activity = true;
        m.hold_cad = true;
        m.spurious_irq_wakes = 1;
    });
    // The result lands once the driver is back waiting on the IRQ line
    let later = chip.clone();
    tokio::spawn(async move {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        later.finish_cad();
    });

    lora.prepare_for_cad(&mdltn_params).await.unwrap();
    assert!(lora.cad(&mdltn_params).await.unwrap());
    chip.with_model(|m| {
        assert_eq!(m.spurious_irq_wakes, 0, "the spurious wake was never consumed");
        assert_eq!(m.mode, Mode::Standby);
    });
}

#[tokio::test]
async fn test_emulated_rx_single_timeout() {
    let chip = Chip::new();
    let mut lora = LoRa::new(get_emulated_sx1261(&chip), true, Delayer).await.unwrap();

    // Nothing injected: single-mode reception must surface ReceiveTimeout
    // (the model collapses the symbol-timeout wait to zero)
    let mdltn_params = modulation(&mut lora);
    let rx_pkt_params = lora
        .create_rx_packet_params(8, false, 255, true, false, &mdltn_params)
        .unwrap();
    lora.prepare_for_rx(RxMode::Single(8), &mdltn_params, &rx_pkt_params)
        .await
        .unwrap();

    let mut buf = [0u8; 255];
    let result = lora.rx(&rx_pkt_params, &mut buf).await;
    assert!(matches!(result, Err(crate::mod_params::RadioError::ReceiveTimeout)));

    // The same radio still receives fine afterwards
    lora.prepare_for_rx(RxMode::Continuous, &mdltn_params, &rx_pkt_params)
        .await
        .unwrap();
    chip.inject_rx(b"after-timeout", -90, 2);
    let (len, _) = lora.rx(&rx_pkt_params, &mut buf).await.unwrap();
    assert_eq!(&buf[..len as usize], b"after-timeout");
}

#[tokio::test]
async fn test_tx_power_stm32wl() {
    // The Stm32wl variant takes ST's table: identical to the datasheet on
    // every row except 14 dBm and below, where ST commands the target dBm
    // directly with the same 0x02/0x02 PA config (STM32CubeWL
    // SUBGRF_SetTxParams). Each part uses the table it was characterized
    // with — the STM32WL is an SX126x die integrated into ST's package.
    use crate::sx126x::Stm32wl;
    let cases = [
        (22i32, 0x04u8, 0x07u8, 22i8),
        (17, 0x02, 0x03, 22),
        (14, 0x02, 0x02, 14),
        (-9, 0x02, 0x02, -9),
    ];
    for (dbm, duty, hp_max, tx_power) in cases {
        let mut reference = reference();
        reference.cfg_tx_clamp();
        reference_tx_power(
            &mut reference,
            duty,
            hp_max,
            0, // device_sel: high-power PA
            tx_power,
            sx126x_ramp_time_e::SX126X_RAMP_40_US,
        );
        let mut radio = crate::sx126x::Sx126x::new(
            fixtures::CommandStreamFixture::new(),
            fixtures::DummyVariant,
            crate::sx126x::Config {
                chip: Stm32wl {
                    use_high_power_pa: true,
                },
                tcxo_ctrl: None,
                use_dcdc: false,
                rx_boost: true,
            },
        );
        radio.set_tx_power_and_ramp_time(dbm, None, true).await.unwrap();
        assert_eq!(radio.take_spi(), reference.inner, "{dbm} dBm");
    }
}

/// Pin every `OpCode` discriminant to Semtech's SWL2001 command values
/// (`sx126x_commands_e`, SWL2001 sx126x_driver/src/sx126x.c). The driver
/// builds every SPI command from this enum and the emulator dispatches on
/// it, so a wrong byte here silently talks to the wrong command on real
/// hardware. The transaction-comparison tests above only pin the opcodes
/// their flows exercise; this pins all of them in one place. The vendor
/// values are transcribed independently of the driver enum, so a typo in
/// either side won't match the other.
#[test]
fn opcodes_match_swl2001() {
    use crate::sx126x::radio_kind_params::OpCode;
    // (name, our driver's byte, SWL2001's byte)
    let cases: &[(&str, u8, u8)] = &[
        ("GetStatus", OpCode::GetStatus as u8, 0xC0),
        ("WriteRegister", OpCode::WriteRegister as u8, 0x0D),
        ("ReadRegister", OpCode::ReadRegister as u8, 0x1D),
        ("WriteBuffer", OpCode::WriteBuffer as u8, 0x0E),
        ("ReadBuffer", OpCode::ReadBuffer as u8, 0x1E),
        ("SetSleep", OpCode::SetSleep as u8, 0x84),
        ("SetStandby", OpCode::SetStandby as u8, 0x80),
        ("SetFS", OpCode::SetFS as u8, 0xC1),
        ("SetTx", OpCode::SetTx as u8, 0x83),
        ("SetRx", OpCode::SetRx as u8, 0x82),
        ("SetRxDutyCycle", OpCode::SetRxDutyCycle as u8, 0x94),
        ("SetCAD", OpCode::SetCAD as u8, 0xC5),
        ("SetTxContinuousWave", OpCode::SetTxContinuousWave as u8, 0xD1),
        ("SetTxContinuousPremable", OpCode::SetTxContinuousPremable as u8, 0xD2),
        ("SetPacketType", OpCode::SetPacketType as u8, 0x8A),
        ("GetPacketType", OpCode::GetPacketType as u8, 0x11),
        ("SetRFFrequency", OpCode::SetRFFrequency as u8, 0x86),
        ("SetTxParams", OpCode::SetTxParams as u8, 0x8E),
        ("SetPAConfig", OpCode::SetPAConfig as u8, 0x95),
        ("SetCADParams", OpCode::SetCADParams as u8, 0x88),
        ("SetBufferBaseAddress", OpCode::SetBufferBaseAddress as u8, 0x8F),
        ("SetModulationParams", OpCode::SetModulationParams as u8, 0x8B),
        ("SetPacketParams", OpCode::SetPacketParams as u8, 0x8C),
        ("GetRxBufferStatus", OpCode::GetRxBufferStatus as u8, 0x13),
        ("GetPacketStatus", OpCode::GetPacketStatus as u8, 0x14),
        ("GetRSSIInst", OpCode::GetRSSIInst as u8, 0x15),
        ("GetStats", OpCode::GetStats as u8, 0x10),
        ("ResetStats", OpCode::ResetStats as u8, 0x00),
        ("CfgDIOIrq", OpCode::CfgDIOIrq as u8, 0x08),
        ("GetIrqStatus", OpCode::GetIrqStatus as u8, 0x12),
        ("ClrIrqStatus", OpCode::ClrIrqStatus as u8, 0x02),
        ("Calibrate", OpCode::Calibrate as u8, 0x89),
        ("CalibrateImage", OpCode::CalibrateImage as u8, 0x98),
        ("SetRegulatorMode", OpCode::SetRegulatorMode as u8, 0x96),
        ("GetDeviceErrors", OpCode::GetDeviceErrors as u8, 0x17),
        ("ClearDeviceErrors", OpCode::ClearDeviceErrors as u8, 0x07),
        ("SetTCXOMode", OpCode::SetTCXOMode as u8, 0x97),
        ("SetTxFallbackMode", OpCode::SetTxFallbackMode as u8, 0x93),
        ("SetDIO2AsRfSwitchCtrl", OpCode::SetDIO2AsRfSwitchCtrl as u8, 0x9D),
        ("SetStopRxTimerOnPreamble", OpCode::SetStopRxTimerOnPreamble as u8, 0x9F),
        ("SetLoRaSymbTimeout", OpCode::SetLoRaSymbTimeout as u8, 0xA0),
    ];
    for (name, driver, vendor) in cases {
        assert_eq!(
            driver, vendor,
            "OpCode::{name} = {driver:#04x}, SWL2001 = {vendor:#04x}"
        );
    }
}

// Drive the LoRaWAN adapter over the emulated chip: this is the path
// lorawan-device takes for RX1/RX2 and Class C, not the raw rx() the PR
// tests above cover.
#[cfg(feature = "lorawan-radio")]
mod lorawan_adapter {
    use super::*;
    use crate::lorawan_radio::{Error, LorawanRadio};
    use lora_modulation::{BaseBandModulationParams, Modulation};
    use lorawan_device::async_device::radio::{PhyRxTx, RfConfig, RxConfig, RxMode as LorawanRxMode, RxStatus};
    use std::string::String;

    const TEST_FREQ_HZ: u32 = 868_100_000;

    fn rx_config(mode: LorawanRxMode) -> RxConfig {
        RxConfig {
            rf: RfConfig {
                frequency: TEST_FREQ_HZ,
                modulation: Modulation::LoRa(BaseBandModulationParams::new(
                    SpreadingFactor::_7,
                    Bandwidth::_125KHz,
                    CodingRate::_4_5,
                )),
                max_payload_len: 222,
            },
            mode,
        }
    }

    fn describe(got: &Result<RxStatus, Error>) -> String {
        match got {
            Ok(RxStatus::RxTimeout) => "Ok(RxTimeout)".into(),
            Ok(RxStatus::Rx(n, _)) => format!("Ok(Rx({n} bytes))"),
            Err(Error::Radio(e)) => format!("Err(Radio({e:?}))"),
            Err(Error::NoRxParams) => "Err(NoRxParams)".into(),
            Err(Error::UnsupportedModulation) => "Err(UnsupportedModulation)".into(),
        }
    }

    async fn adapter(chip: &Chip) -> LorawanRadio<Sx126x<FakeSpi, FakeIv, Sx1261>, Delayer, 14, 0> {
        LoRa::new(get_emulated_sx1261(chip), true, Delayer)
            .await
            .unwrap()
            .into()
    }

    /// RX1/RX2 window: a header CRC failure is what a marginal downlink or a
    /// false sync looks like to the chip. The window is over either way, so
    /// the stack must see a timeout and go on to RX2, exactly as it does for
    /// ReceiveTimeout.
    #[tokio::test]
    async fn rx_window_header_error_is_a_window_timeout() {
        let chip = Chip::new();
        let mut radio = adapter(&chip).await;
        radio
            .setup_rx(rx_config(LorawanRxMode::Single { ms: 10 }))
            .await
            .unwrap();

        chip.inject_rx_with_fate(b"", -110, -12, RxFate::HeaderError);

        let mut buf = [0u8; 255];
        let got = radio.rx_single(&mut buf).await;
        assert!(
            matches!(got, Ok(RxStatus::RxTimeout)),
            "rx_single after HeaderErr: expected Ok(RxTimeout), got {}",
            describe(&got)
        );
    }

    /// Same window, payload CRC failure (cannot happen on a LoRaWAN downlink,
    /// which carries no payload CRC, but a P2P caller over the same adapter
    /// can see it).
    #[tokio::test]
    async fn rx_window_crc_error_is_a_window_timeout() {
        let chip = Chip::new();
        let mut radio = adapter(&chip).await;
        radio
            .setup_rx(rx_config(LorawanRxMode::Single { ms: 10 }))
            .await
            .unwrap();

        chip.inject_rx_with_fate(b"garbled", -100, -8, RxFate::CrcError);

        let mut buf = [0u8; 255];
        let got = radio.rx_single(&mut buf).await;
        assert!(
            matches!(got, Ok(RxStatus::RxTimeout)),
            "rx_single after CrcErr: expected Ok(RxTimeout), got {}",
            describe(&got)
        );
    }

    /// Class C: the chip stays armed after a bad frame in continuous mode
    /// (the PR's own test shows that), so one rx_continuous call must ride
    /// through it and hand back the next intact frame.
    #[tokio::test]
    async fn class_c_listen_rides_through_a_bad_frame() {
        let chip = Chip::new();
        let mut radio = adapter(&chip).await;
        radio.setup_rx(rx_config(LorawanRxMode::Continuous)).await.unwrap();

        chip.inject_rx_with_fate(b"garbled", -100, -8, RxFate::CrcError);
        // The clean frame lands once the driver is back waiting on the IRQ
        // line (await_irq yields to the runtime between polls).
        let later = chip.clone();
        tokio::spawn(async move {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            later.inject_rx(b"clean", -80, 5);
        });

        let mut buf = [0u8; 255];
        let got = radio.rx_continuous(&mut buf).await;
        match got {
            Ok((len, _)) => assert_eq!(&buf[..len], b"clean"),
            Err(Error::Radio(e)) => panic!("rx_continuous surfaced the bad frame as an error: {e:?}"),
            Err(Error::NoRxParams) => panic!("no rx params"),
            Err(Error::UnsupportedModulation) => panic!("unexpected modulation error"),
        }
    }
}
