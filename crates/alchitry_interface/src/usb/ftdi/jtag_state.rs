use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JtagState {
    TestLogicReset,
    RunTestIdle,
    SelectDrScan,
    CaptureDr,
    ShiftDr,
    Exit1Dr,
    PauseDr,
    Exit2Dr,
    UpdateDr,
    SelectIrScan,
    CaptureIr,
    ShiftIr,
    Exit1Ir,
    PauseIr,
    Exit2Ir,
    UpdateIr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transitions {
    pub current_state: JtagState,
    pub tms: u32,
    pub moves: u32,
}

impl Transitions {
    pub fn bit_string(&self) -> String {
        (0..self.moves)
            .rev()
            .map(|i| if (self.tms >> i) & 1 == 1 { '1' } else { '0' })
            .collect()
    }
}

impl JtagState {
    pub const fn name(self) -> &'static str {
        match self {
            Self::TestLogicReset => "TEST_LOGIC_RESET",
            Self::RunTestIdle => "RUN_TEST_IDLE",
            Self::SelectDrScan => "SELECT_DR_SCAN",
            Self::CaptureDr => "CAPTURE_DR",
            Self::ShiftDr => "SHIFT_DR",
            Self::Exit1Dr => "EXIT1_DR",
            Self::PauseDr => "PAUSE_DR",
            Self::Exit2Dr => "EXIT2_DR",
            Self::UpdateDr => "UPDATE_DR",
            Self::SelectIrScan => "SELECT_IR_SCAN",
            Self::CaptureIr => "CAPTURE_IR",
            Self::ShiftIr => "SHIFT_IR",
            Self::Exit1Ir => "EXIT1_IR",
            Self::PauseIr => "PAUSE_IR",
            Self::Exit2Ir => "EXIT2_IR",
            Self::UpdateIr => "UPDATE_IR",
        }
    }

    pub const fn next(self, tms: bool) -> Self {
        match self {
            Self::TestLogicReset => {
                if tms {
                    Self::TestLogicReset
                } else {
                    Self::RunTestIdle
                }
            }
            Self::RunTestIdle => {
                if tms {
                    Self::SelectDrScan
                } else {
                    Self::RunTestIdle
                }
            }
            Self::SelectDrScan => {
                if tms {
                    Self::SelectIrScan
                } else {
                    Self::CaptureDr
                }
            }
            Self::CaptureDr => {
                if tms {
                    Self::Exit1Dr
                } else {
                    Self::ShiftDr
                }
            }
            Self::ShiftDr => {
                if tms {
                    Self::Exit1Dr
                } else {
                    Self::ShiftDr
                }
            }
            Self::Exit1Dr => {
                if tms {
                    Self::UpdateDr
                } else {
                    Self::PauseDr
                }
            }
            Self::PauseDr => {
                if tms {
                    Self::Exit2Dr
                } else {
                    Self::PauseDr
                }
            }
            Self::Exit2Dr => {
                if tms {
                    Self::UpdateDr
                } else {
                    Self::ShiftDr
                }
            }
            Self::UpdateDr => {
                if tms {
                    Self::SelectDrScan
                } else {
                    Self::RunTestIdle
                }
            }
            Self::SelectIrScan => {
                if tms {
                    Self::TestLogicReset
                } else {
                    Self::CaptureIr
                }
            }
            Self::CaptureIr => {
                if tms {
                    Self::Exit1Ir
                } else {
                    Self::ShiftIr
                }
            }
            Self::ShiftIr => {
                if tms {
                    Self::Exit1Ir
                } else {
                    Self::ShiftIr
                }
            }
            Self::Exit1Ir => {
                if tms {
                    Self::UpdateIr
                } else {
                    Self::PauseIr
                }
            }
            Self::PauseIr => {
                if tms {
                    Self::Exit2Ir
                } else {
                    Self::PauseIr
                }
            }
            Self::Exit2Ir => {
                if tms {
                    Self::UpdateIr
                } else {
                    Self::ShiftIr
                }
            }
            Self::UpdateIr => {
                if tms {
                    Self::SelectDrScan
                } else {
                    Self::RunTestIdle
                }
            }
        }
    }

    pub fn get_transitions(self, end: Self) -> Transitions {
        Self::transitions_between(self, end)
    }

    pub fn transitions_between(start: Self, end: Self) -> Transitions {
        let mut queue = VecDeque::new();
        queue.push_back(Transitions {
            current_state: start,
            tms: 0,
            moves: 0,
        });

        while let Some(mut t) = queue.pop_front() {
            if t.current_state == end {
                return t;
            }
            let s0 = t.current_state.next(false);
            let s1 = t.current_state.next(true);
            t.moves += 1;
            let bit = 1u32 << (t.moves - 1);

            t.tms &= !bit;
            t.current_state = s0;
            queue.push_back(t);

            t.tms |= bit;
            t.current_state = s1;
            queue.push_back(t);
        }

        unreachable!("JTAG state graph is strongly connected")
    }
}

#[cfg(test)]
mod tests {
    use super::{JtagState, Transitions};

    #[test]
    fn transitions_bit_string_formats_msb_first() {
        let empty = Transitions {
            current_state: JtagState::RunTestIdle,
            tms: 0,
            moves: 0,
        };
        assert_eq!(empty.bit_string(), "");

        let trans = Transitions {
            current_state: JtagState::ShiftDr,
            tms: 0b001,
            moves: 3,
        };
        assert_eq!(trans.bit_string(), "001");

        let five_ones = Transitions {
            current_state: JtagState::TestLogicReset,
            tms: 0b11111,
            moves: 5,
        };
        assert_eq!(five_ones.bit_string(), "11111");
    }

    #[test]
    fn jtag_state_names_match_standard_tap_names() {
        let expected = [
            (JtagState::TestLogicReset, "TEST_LOGIC_RESET"),
            (JtagState::RunTestIdle, "RUN_TEST_IDLE"),
            (JtagState::SelectDrScan, "SELECT_DR_SCAN"),
            (JtagState::CaptureDr, "CAPTURE_DR"),
            (JtagState::ShiftDr, "SHIFT_DR"),
            (JtagState::Exit1Dr, "EXIT1_DR"),
            (JtagState::PauseDr, "PAUSE_DR"),
            (JtagState::Exit2Dr, "EXIT2_DR"),
            (JtagState::UpdateDr, "UPDATE_DR"),
            (JtagState::SelectIrScan, "SELECT_IR_SCAN"),
            (JtagState::CaptureIr, "CAPTURE_IR"),
            (JtagState::ShiftIr, "SHIFT_IR"),
            (JtagState::Exit1Ir, "EXIT1_IR"),
            (JtagState::PauseIr, "PAUSE_IR"),
            (JtagState::Exit2Ir, "EXIT2_IR"),
            (JtagState::UpdateIr, "UPDATE_IR"),
        ];
        for (state, name) in expected {
            assert_eq!(state.name(), name);
        }
    }
}
