pub const SYNTAX_ERROR: &str = "L0001";
pub const UNSUPPORTED_TESTBENCH: &str = "L0002";
pub const UNSUPPORTED_TEST_BUILTIN: &str = "L0003";
pub const DUPLICATE_MODULE: &str = "L0101";
pub const DUPLICATE_GLOBAL: &str = "L0102";
pub const MODULE_NAME_CASE: &str = "L0103";
pub const GLOBAL_NAME_CASE: &str = "L0104";
pub const UNKNOWN_SIGNAL: &str = "L0110";
pub const UNKNOWN_GLOBAL: &str = "L0111";
pub const ENUM_WIDTH_RESERVED: &str = "L0106";
pub const DUPLICATE_HEADER_NAME: &str = "L0108";
pub const DEFAULT_CONSTRAINT: &str = "L0109";
pub const UNKNOWN_FUNCTION: &str = "L0112";
pub const UNKNOWN_STRUCT: &str = "L0113";
pub const UNKNOWN_STRUCT_MEMBER: &str = "L0114";
pub const MISSING_DFF_SUFFIX: &str = "L0115";
pub const INVALID_DIMENSIONS: &str = "L0201";
pub const INVALID_CONSTANT: &str = "L0202";
pub const INVALID_BOUNDS: &str = "L0203";
pub const INVALID_FUNCTION: &str = "L0204";
pub const WIDTH_TRUNCATION: &str = "L0205";
pub const WIDTH_DIMENSION_DEPRECATED: &str = "L0206";
pub const DECLARATION_NAME_CASE: &str = "L0301";
pub const DUPLICATE_BODY_NAME: &str = "L0302";
pub const WRITE_READ_ONLY: &str = "L0303";
pub const INVALID_STATEMENT: &str = "L0304";
pub const INVALID_ATTRIBUTE: &str = "L0305";
pub const DUPLICATE_CASE_VALUE: &str = "L0310";
pub const CASE_JUNK: &str = "L0311";
pub const INVALID_REPEAT_VARIABLE: &str = "L0312";
pub const UNKNOWN_MODULE: &str = "L0401";
pub const MISSING_PARAMETER: &str = "L0402";
pub const UNKNOWN_PARAMETER: &str = "L0403";
pub const DUPLICATE_CONNECTION: &str = "L0404";
pub const UNKNOWN_PORT: &str = "L0405";
pub const MISSING_PORT: &str = "L0406";
pub const PARAMETER_CONSTRAINT: &str = "L0410";
pub const MISSING_CLOCK: &str = "L0411";
pub const DFF_RESET_CONFLICT: &str = "L0412";
pub const UNKNOWN_DFF_CONNECTION: &str = "L0413";
pub const UNKNOWN_DFF_PARAMETER: &str = "L0414";
pub const INSTANTIATION_LOOP: &str = "L0415";
pub const UNKNOWN_TOP: &str = "L0416";
pub const MISSING_CONNECTION_VALUE: &str = "L0417";
pub const INPUT_NEVER_READ: &str = "L0501";
pub const OUTPUT_NEVER_DRIVEN: &str = "L0502";
pub const INOUT_NOT_CONNECTED: &str = "L0503";
pub const INOUT_NEVER_READ: &str = "L0504";
pub const INOUT_NEVER_DRIVEN: &str = "L0505";
pub const SIGNAL_NO_DRIVER: &str = "L0506";
pub const SIGNAL_NEVER_READ: &str = "L0507";
pub const CONST_NEVER_USED: &str = "L0508";
pub const DFF_D_NEVER_DRIVEN: &str = "L0509";
pub const DFF_Q_NEVER_READ: &str = "L0510";
pub const INSTANCE_OUTPUT_UNCONNECTED: &str = "L0511";
pub const MULTIPLE_DRIVERS: &str = "L0512";
pub const LATCH_IN_ALWAYS: &str = "L0513";
pub const READ_BEFORE_WRITE: &str = "L0514";
pub const PARTIAL_DRIVER: &str = "L0515";
pub const HLS_PAR_WRITE_CONFLICT: &str = "L0601";
pub const HLS_PAR_MEM_CONFLICT: &str = "L0602";
pub const HLS_PAR_CALL_CONFLICT: &str = "L0603";
pub const HLS_INVALID_ATTRIBUTE: &str = "L0604";
pub const HLS_INVALID_FIXED_TYPE: &str = "L0605";
pub const HLS_INVALID_CALL: &str = "L0606";
pub const HLS_INVALID_MEM_PORT: &str = "L0607";
pub const HLS_INVALID_FOR_LOOP: &str = "L0608";
pub const HLS_RTL_INSTANCE_FORBIDDEN: &str = "L0609";
pub const HLS_FLOAT_TYPE_MISMATCH: &str = "L0610";
pub const HLS_INVALID_FLOAT_OP: &str = "L0611";
pub const FABRIC_CLOCK: &str = "L0701";

pub fn syntax_error_code(message: &str) -> &'static str {
    if message.contains("not supported; use a Python testbench") {
        UNSUPPORTED_TESTBENCH
    } else {
        SYNTAX_ERROR
    }
}

#[cfg(test)]
mod tests {
    use super::{SYNTAX_ERROR, UNSUPPORTED_TESTBENCH, syntax_error_code};

    #[test]
    fn maps_unsupported_python_testbench_constructs_separately() {
        assert_eq!(
            syntax_error_code("testbenches are not supported; use a Python testbench"),
            UNSUPPORTED_TESTBENCH
        );
        assert_eq!(
            syntax_error_code("fun blocks are not supported; use a Python testbench"),
            UNSUPPORTED_TESTBENCH
        );
        assert_eq!(syntax_error_code("expected expression"), SYNTAX_ERROR);
    }
}
