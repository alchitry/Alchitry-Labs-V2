module clk_wiz_0(
    input logic clk_in,
    input logic resetn,
    output logic locked,
    output logic clk_100,
    output logic clk_200,
    output logic pclk,
    output logic pclkx5
);
endmodule

module clk_wiz_hd(
    input logic reset,
    input logic clk_in_100,
    output logic locked,
    output logic pclk,
    output logic pclkx5
);
endmodule

module mig_7series_0(
    inout logic [15:0] ddr3_dq,
    inout logic [1:0] ddr3_dqs_n,
    inout logic [1:0] ddr3_dqs_p,
    output logic [13:0] ddr3_addr,
    output logic [2:0] ddr3_ba,
    output logic ddr3_ras_n,
    output logic ddr3_cas_n,
    output logic ddr3_we_n,
    output logic ddr3_reset_n,
    output logic ddr3_ck_p,
    output logic ddr3_ck_n,
    output logic ddr3_cke,
    output logic ddr3_cs_n,
    output logic [1:0] ddr3_dm,
    output logic ddr3_odt,
    input logic sys_clk_i,
    input logic clk_ref_i,
    input logic sys_rst,
    input logic app_sr_req,
    input logic app_ref_req,
    input logic app_zq_req,
    input logic [127:0] app_wdf_data,
    input logic app_wdf_end,
    input logic app_wdf_wren,
    input logic [15:0] app_wdf_mask,
    input logic [2:0] app_cmd,
    input logic app_en,
    input logic [27:0] app_addr,
    output logic [127:0] app_rd_data,
    output logic app_rd_data_valid,
    output logic app_rdy,
    output logic app_wdf_rdy,
    output logic ui_clk_sync_rst,
    output logic ui_clk
);
endmodule

module fifo_generator_0(
    input logic wr_clk,
    input logic rd_clk,
    input logic rst,
    input logic wr_en,
    input logic rd_en,
    input logic [127:0] din,
    output logic [127:0] dout,
    output logic full,
    output logic prog_full,
    output logic wr_rst_busy
);
endmodule

module cordic(
    input logic aclk,
    input logic [15:0] s_axis_phase_tdata,
    input logic s_axis_phase_tvalid,
    input logic m_axis_dout_tready,
    output logic s_axis_phase_tready,
    output logic [25:0] m_axis_dout_tdata,
    output logic m_axis_dout_tvalid
);
endmodule

module div_gen_0(
    input logic aclk,
    input logic s_axis_divisor_tvalid,
    input logic [3:0] s_axis_divisor_tuser,
    input logic [31:0] s_axis_divisor_tdata,
    input logic s_axis_dividend_tvalid,
    input logic [31:0] s_axis_dividend_tdata,
    input logic m_axis_dout_tready,
    output logic s_axis_divisor_tready,
    output logic s_axis_dividend_tready,
    output logic m_axis_dout_tvalid,
    output logic [3:0] m_axis_dout_tuser,
    output logic [50:0] m_axis_dout_tdata
);
endmodule

module sqrt_calc(
    input logic aclk,
    input logic s_axis_cartesian_tvalid,
    input logic [31:0] s_axis_cartesian_tuser,
    input logic [31:0] s_axis_cartesian_tdata,
    input logic m_axis_dout_tready,
    output logic s_axis_cartesian_tready,
    output logic m_axis_dout_tvalid,
    output logic [31:0] m_axis_dout_tuser,
    output logic [31:0] m_axis_dout_tdata
);
endmodule

module div_gen_16_16(
    input logic aclk,
    input logic s_axis_dividend_tvalid,
    input logic s_axis_divisor_tvalid,
    input logic [31:0] s_axis_dividend_tdata,
    input logic [15:0] s_axis_divisor_tdata,
    input logic m_axis_dout_tready,
    output logic s_axis_dividend_tready,
    output logic s_axis_divisor_tready,
    output logic m_axis_dout_tvalid,
    output logic [21:0] m_axis_dout_tdata
);
endmodule