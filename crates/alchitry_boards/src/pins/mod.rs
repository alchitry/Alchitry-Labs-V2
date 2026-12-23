mod au;
mod cu;
mod pt;

use super::{
    ARTIX7_IO_STANDARDS, BankVoltage, BoardSide, ConverterVersion, ICE40_IO_STANDARDS, PinConverter,
};
use au::{AU_V1_PINS, AU_V2_PINS, AU_V2_TO_V1_PINS};
use cu::{CU_V1_PINS, CU_V2_PINS, CU_V2_TO_V1_PINS};
use pt::{PT_ALPHA_TOP_PINS, PT_BOTTOM_PINS, PT_TOP_PINS};

const ARTIX_V1_BANK_VOLTAGES: &[BankVoltage] = &[
    BankVoltage { bank: 0, vcco: &[] },
    BankVoltage {
        bank: 14,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 15,
        vcco: &["1.35"],
    },
    BankVoltage {
        bank: 34,
        vcco: &["3.3", "1.8"],
    },
    BankVoltage {
        bank: 35,
        vcco: &["3.3"],
    },
];

const ARTIX_V2_BANK_VOLTAGES: &[BankVoltage] = &[
    BankVoltage { bank: 0, vcco: &[] },
    BankVoltage {
        bank: 14,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 15,
        vcco: &["1.35"],
    },
    BankVoltage {
        bank: 34,
        vcco: &["3.3", "2.5", "1.8"],
    },
    BankVoltage {
        bank: 35,
        vcco: &["3.3"],
    },
];

const ARTIX_V1_ADAPTER_BANK_VOLTAGES: &[BankVoltage] = &[
    BankVoltage { bank: 0, vcco: &[] },
    BankVoltage {
        bank: 14,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 15,
        vcco: &["1.35"],
    },
    BankVoltage {
        bank: 34,
        vcco: &["3.3", "2.5", "1.8"],
    },
    BankVoltage {
        bank: 35,
        vcco: &["3.3"],
    },
];

const CU_BANK_VOLTAGES: &[BankVoltage] = &[
    BankVoltage {
        bank: 0,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 1,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 2,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 3,
        vcco: &["3.3"],
    },
];

const PT_BANK_VOLTAGES: &[BankVoltage] = &[
    BankVoltage { bank: 0, vcco: &[] },
    BankVoltage {
        bank: 13,
        vcco: &["3.3", "2.5", "1.8"],
    },
    BankVoltage {
        bank: 14,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 15,
        vcco: &["1.35"],
    },
    BankVoltage {
        bank: 16,
        vcco: &["3.3", "2.5", "1.8"],
    },
    BankVoltage {
        bank: 34,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 35,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 116,
        vcco: &[],
    },
];

const PT_ALPHA_BANK_VOLTAGES: &[BankVoltage] = &[
    BankVoltage { bank: 0, vcco: &[] },
    BankVoltage {
        bank: 13,
        vcco: &["3.3", "2.5", "1.8"],
    },
    BankVoltage {
        bank: 14,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 15,
        vcco: &["1.35"],
    },
    BankVoltage {
        bank: 16,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 34,
        vcco: &["3.3"],
    },
    BankVoltage {
        bank: 35,
        vcco: &["3.3"],
    },
];

static AU_V1: PinConverter = PinConverter {
    name: "AuPin",
    side: BoardSide::Top,
    version: ConverterVersion::V1,
    pins: AU_V1_PINS,
    standards: ARTIX7_IO_STANDARDS,
    bank_vcco: ARTIX_V1_BANK_VOLTAGES,
};

static AU_V2: PinConverter = PinConverter {
    name: "AuV2Pin",
    side: BoardSide::Top,
    version: ConverterVersion::V2,
    pins: AU_V2_PINS,
    standards: ARTIX7_IO_STANDARDS,
    bank_vcco: ARTIX_V2_BANK_VOLTAGES,
};

static AU_V2_TO_V1: PinConverter = PinConverter {
    name: "AuV2toV1Pin",
    side: BoardSide::Top,
    version: ConverterVersion::V1,
    pins: AU_V2_TO_V1_PINS,
    standards: ARTIX7_IO_STANDARDS,
    bank_vcco: ARTIX_V1_ADAPTER_BANK_VOLTAGES,
};

static CU_V1: PinConverter = PinConverter {
    name: "CuPin",
    side: BoardSide::Top,
    version: ConverterVersion::V1,
    pins: CU_V1_PINS,
    standards: ICE40_IO_STANDARDS,
    bank_vcco: CU_BANK_VOLTAGES,
};

static CU_V2: PinConverter = PinConverter {
    name: "CuV2Pin",
    side: BoardSide::Top,
    version: ConverterVersion::V2,
    pins: CU_V2_PINS,
    standards: ICE40_IO_STANDARDS,
    bank_vcco: CU_BANK_VOLTAGES,
};

static CU_V2_TO_V1: PinConverter = PinConverter {
    name: "CuV2toV1Pin",
    side: BoardSide::Top,
    version: ConverterVersion::V1,
    pins: CU_V2_TO_V1_PINS,
    standards: ICE40_IO_STANDARDS,
    bank_vcco: CU_BANK_VOLTAGES,
};

static PT_TOP: PinConverter = PinConverter {
    name: "PtV2TopPin",
    side: BoardSide::Top,
    version: ConverterVersion::V2,
    pins: PT_TOP_PINS,
    standards: ARTIX7_IO_STANDARDS,
    bank_vcco: PT_BANK_VOLTAGES,
};

static PT_BOTTOM: PinConverter = PinConverter {
    name: "PtV2BottomPin",
    side: BoardSide::Bottom,
    version: ConverterVersion::V2,
    pins: PT_BOTTOM_PINS,
    standards: ARTIX7_IO_STANDARDS,
    bank_vcco: PT_BANK_VOLTAGES,
};

static PT_ALPHA_TOP: PinConverter = PinConverter {
    name: "PtV2AlphaTopPin",
    side: BoardSide::Top,
    version: ConverterVersion::PtAlpha,
    pins: PT_ALPHA_TOP_PINS,
    standards: ARTIX7_IO_STANDARDS,
    bank_vcco: PT_ALPHA_BANK_VOLTAGES,
};

pub(super) static AU_CONVERTERS: [&PinConverter; 1] = [&AU_V1];
pub(super) static AU_V2_CONVERTERS: [&PinConverter; 2] = [&AU_V2, &AU_V2_TO_V1];
pub(super) static CU_CONVERTERS: [&PinConverter; 1] = [&CU_V1];
pub(super) static CU_V2_CONVERTERS: [&PinConverter; 2] = [&CU_V2, &CU_V2_TO_V1];
pub(super) static PT_100_CONVERTERS: [&PinConverter; 3] = [&PT_TOP, &PT_BOTTOM, &PT_ALPHA_TOP];
pub(super) static PT_200_CONVERTERS: [&PinConverter; 2] = [&PT_TOP, &PT_BOTTOM];
