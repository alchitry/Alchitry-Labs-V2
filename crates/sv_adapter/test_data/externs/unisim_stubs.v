module BSCANE2 #(
    parameter JTAG_CHAIN = 1
) (
    output CAPTURE,
    output DRCK,
    output RESET,
    output RUNTEST,
    output SEL,
    output SHIFT,
    output TCK,
    output TDI,
    input TDO,
    output TMS,
    output UPDATE
);
endmodule

module IBUFDS(input I, input IB, output O);
endmodule

module IDELAYCTRL(input REFCLK, input RST, output RDY);
endmodule

module OBUFDS(input I, output O, output OB);
endmodule

module STARTUPE2 #(
    parameter PROG_USR = "FALSE"
) (
    output CFGCLK,
    output CFGMCLK,
    output EOS,
    output PREQ,
    input CLK,
    input GSR,
    input GTS,
    input KEYCLEARB,
    input PACK,
    input USRCCLKO,
    input USRCCLKTS,
    input USRDONEO,
    input USRDONETS
);
endmodule

module PLLE2_BASE #(
    parameter real CLKIN1_PERIOD = 0.0,
    parameter CLKFBOUT_MULT = 1,
    parameter CLKOUT0_DIVIDE = 1,
    parameter CLKOUT1_DIVIDE = 1,
    parameter real CLKFBOUT_PHASE = 0.0
) (
    input CLKFBIN,
    input CLKIN1,
    input RST,
    input PWRDWN,
    output CLKFBOUT,
    output CLKOUT0,
    output CLKOUT1,
    output LOCKED
);
endmodule

module BUFG(input I, output O);
endmodule

module OSERDESE2 #(
    parameter DATA_WIDTH = 8,
    parameter DATA_RATE_OQ = "DDR",
    parameter DATA_RATE_TQ = "SDR",
    parameter SERDES_MODE = "MASTER",
    parameter TRISTATE_WIDTH = 1
) (
    input RST,
    input CLK,
    input CLKDIV,
    input D1,
    input D2,
    input D3,
    input D4,
    input D5,
    input D6,
    input D7,
    input D8,
    input TCE,
    input OCE,
    input T1,
    input T2,
    input T3,
    input T4,
    output OQ,
    input SHIFTIN1,
    input SHIFTIN2,
    output SHIFTOUT1,
    output SHIFTOUT2
);
endmodule

module IDELAYE2 #(
    parameter CINVCTRL_SEL = "FALSE",
    parameter DELAY_SRC = "IDATAIN",
    parameter HIGH_PERFORMANCE_MODE = "FALSE",
    parameter IDELAY_TYPE = "FIXED",
    parameter IDELAY_VALUE = 0,
    parameter real REFCLK_FREQUENCY = 200.0,
    parameter PIPE_SEL = "FALSE",
    parameter SIGNAL_PATTERN = "DATA"
) (
    output DATAOUT,
    input DATAIN,
    input C,
    input CE,
    input INC,
    input IDATAIN,
    input LD,
    input REGRST,
    input LDPIPEEN,
    input [4:0] CNTVALUEIN,
    output [4:0] CNTVALUEOUT,
    input CINVCTRL
);
endmodule

module ISERDESE2 #(
    parameter DATA_RATE = "DDR",
    parameter DATA_WIDTH = 4,
    parameter INTERFACE_TYPE = "NETWORKING",
    parameter DYN_CLKDIV_INV_EN = "FALSE",
    parameter DYN_CLK_INV_EN = "FALSE",
    parameter NUM_CE = 2,
    parameter OFB_USED = "FALSE",
    parameter IOBDELAY = "NONE",
    parameter SERDES_MODE = "MASTER"
) (
    input D,
    input DDLY,
    input CLK,
    input CLKB,
    input CE1,
    input CE2,
    input RST,
    input CLKDIV,
    input CLKDIVP,
    input OCLK,
    input OCLKB,
    input BITSLIP,
    input SHIFTIN1,
    input SHIFTIN2,
    output SHIFTOUT1,
    output SHIFTOUT2,
    input OFB,
    input DYNCLKDIVSEL,
    input DYNCLKSEL,
    output Q1,
    output Q2,
    output Q3,
    output Q4,
    output Q5,
    output Q6,
    output Q7,
    output Q8,
    output O
);
endmodule