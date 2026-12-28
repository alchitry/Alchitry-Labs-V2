package basic

import com.alchitry.labs2.parsers.hdl.ExprEvalMode
import com.alchitry.labs2.parsers.hdl.lucid.parsers.toSourceFile
import helpers.ProjectTester
import kotlinx.coroutines.runBlocking
import org.junit.jupiter.api.Test

class BuildingModeTests {
    @Test
    fun fakePullDownTest() = runBlocking {
        val tester = ProjectTester(
            """
            module fake_pull_down #(
                SIZE = 1 : SIZE > 0
            )(
                input clk,  // clock
                inout in[SIZE],
                output out[SIZE]
            ) {
            
                .clk(clk) {
                    dff flip[4]
                    dff saved[SIZE]
                }
            
                always {
                    flip.d = flip.q + 1
                    in = flip.q ? SIZEx{bz} : SIZEx{b0}
                    if (flip.q > 2)
                        saved.d = in
                    out = saved.q
                }
            }
            """.trimIndent().toSourceFile()
        )
        tester.fullParse(ExprEvalMode.Building)
        assert(tester.notationManager.hasNoIssues) { tester.notationManager.getReport() }
    }

    @Test
    fun fakePullDownTest2D() = runBlocking {
        val tester = ProjectTester(
            """
            module fake_pull_down2_d #(
                DIM_1 = 1 : DIM_1 > 0,
                DIM_2 = 1 : DIM_2 > 0
            )(
                input clk,  // clock
                inout in[DIM_2][DIM_1],
                output out[DIM_2][DIM_1]
            ) {
            
                .clk(clk) {
                    dff flip[4]
                    dff saved[DIM_2][DIM_1]
                }
            
                always {
                    flip.d = flip.q + 1
                    in = flip.q ? DIM_2x{{DIM_1x{bz}}} : DIM_2x{{DIM_1x{b0}}}
                    if (flip.q > 2)
                        saved.d = in
                    out = saved.q
                }
            }
            """.trimIndent().toSourceFile()
        )
        tester.fullParse(ExprEvalMode.Building)
        assert(tester.notationManager.hasNoIssues) { tester.notationManager.getReport() }
    }

    @Test
    fun paramExprAssignedToOneBitStructMember() = runBlocking {
        val tester = ProjectTester(
            """
            global BusDef {
                struct my_bus {
                    active,
                    count[8]
                }
            }

            module param_struct_bug #(
                MAX_COUNT ~ 100 : MAX_COUNT > 0
            )(
                input clk,
                output bus<BusDef.my_bus>
            ) {
                dff counter[8](.clk(clk))

                always {
                    counter.d = counter.q + 1
                    bus.count = counter.q
                    bus.active = counter.q < MAX_COUNT
                }
            }
            """.trimIndent().toSourceFile()
        )
        tester.fullParse(ExprEvalMode.Testing)
        assert(tester.notationManager.hasNoIssues) { tester.notationManager.getReport() }
    }

    @Test
    fun paramExprAssignedToNestedStructAndArrayMembers() = runBlocking {
        val tester = ProjectTester(
            """
            global BusDef {
                struct inner_bus {
                    active,
                    count[8]
                }
                struct outer_bus {
                    inner<inner_bus>,
                    arr[2][8]
                }
            }

            module param_nested_struct #(
                MAX_COUNT = 100 : MAX_COUNT > 0,
                SEL = 1 : SEL == 0 || SEL == 1
            )(
                input clk,
                input a<BusDef.inner_bus>,
                input b<BusDef.inner_bus>,
                input arr_a[2][8],
                input arr_b[2][8],
                output out<BusDef.outer_bus>,
                output buses[2]<BusDef.inner_bus>,
                output eq
            ) {
                dff counter[8](.clk(clk))
                sig out_sig<BusDef.outer_bus>
                sig buses_sig[2]<BusDef.inner_bus>

                always {
                    counter.d = counter.q + 1
                    out_sig.inner = SEL ? a : b
                    out_sig.arr = SEL ? arr_a : arr_b
                    buses_sig[0].active = counter.q < MAX_COUNT
                    buses_sig[0].count = counter.q
                    buses_sig[1] = SEL ? a : b
                    eq = (out_sig.inner == buses_sig[0]) && buses_sig[0].active
                    out = out_sig
                    buses = buses_sig
                }
            }
            """.trimIndent().toSourceFile()
        )
        tester.fullParse(ExprEvalMode.Building)
        assert(tester.notationManager.hasNoIssues) { tester.notationManager.getReport() }
    }
}