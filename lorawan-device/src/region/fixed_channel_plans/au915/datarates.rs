use super::{Bandwidth, Datarate, NUM_DATARATES, SpreadingFactor};

pub(crate) const DATARATES: [Option<Datarate>; NUM_DATARATES as usize] = [
    // DR0
    Some(Datarate::lora(SpreadingFactor::_12, Bandwidth::_125KHz, 59, 0)),
    // DR1
    Some(Datarate::lora(SpreadingFactor::_11, Bandwidth::_125KHz, 59, 0)),
    // DR2
    Some(Datarate::lora(SpreadingFactor::_10, Bandwidth::_125KHz, 59, 19)),
    // DR3
    Some(Datarate::lora(SpreadingFactor::_9, Bandwidth::_125KHz, 123, 61)),
    // DR4
    Some(Datarate::lora(SpreadingFactor::_8, Bandwidth::_125KHz, 250, 133)),
    // DR5
    Some(Datarate::lora(SpreadingFactor::_7, Bandwidth::_125KHz, 250, 250)),
    // DR6
    Some(Datarate::lora(SpreadingFactor::_8, Bandwidth::_500KHz, 250, 250)),
    // TODO: DR7: LR-FHSS CR1/3: 1.523 MHz BW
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
