use super::{Bandwidth, Datarate, NUM_DATARATES, SpreadingFactor};
use lora_modulation::LrFhssCodingRate;

pub(crate) const DATARATES: [Option<Datarate>; NUM_DATARATES as usize] = [
    // DR0
    Some(Datarate::lora(SpreadingFactor::_10, Bandwidth::_125KHz, 19, 19)),
    // DR1
    Some(Datarate::lora(SpreadingFactor::_9, Bandwidth::_125KHz, 61, 61)),
    // DR2
    Some(Datarate::lora(SpreadingFactor::_8, Bandwidth::_125KHz, 133, 133)),
    // DR3
    Some(Datarate::lora(SpreadingFactor::_7, Bandwidth::_125KHz, 250, 250)),
    // DR4
    Some(Datarate::lora(SpreadingFactor::_8, Bandwidth::_500KHz, 250, 250)),
    // DR5: LR-FHSS CR1/3, 1.523 MHz BW
    Some(Datarate::lr_fhss(LrFhssCodingRate::_1_3, 58)),
    // DR6: LR-FHSS CR2/3, 1.523 MHz BW
    Some(Datarate::lr_fhss(LrFhssCodingRate::_2_3, 133)),
    // DR7: RFU
    None,
    // DR8
    Some(Datarate::lora(SpreadingFactor::_12, Bandwidth::_500KHz, 61, 61)),
    // DR9
    Some(Datarate::lora(SpreadingFactor::_11, Bandwidth::_500KHz, 137, 137)),
    // DR10
    Some(Datarate::lora(SpreadingFactor::_10, Bandwidth::_500KHz, 250, 250)),
    // DR11
    Some(Datarate::lora(SpreadingFactor::_9, Bandwidth::_500KHz, 250, 250)),
    // DR12
    Some(Datarate::lora(SpreadingFactor::_8, Bandwidth::_500KHz, 250, 250)),
    // DR13
    Some(Datarate::lora(SpreadingFactor::_7, Bandwidth::_500KHz, 250, 250)),
    // DR14: RFU
    None,
];
