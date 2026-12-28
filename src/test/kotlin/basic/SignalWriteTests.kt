package basic

import com.alchitry.labs2.parsers.hdl.types.SelectionContext
import com.alchitry.labs2.parsers.hdl.types.SignalSelector
import com.alchitry.labs2.parsers.hdl.types.StructMember
import com.alchitry.labs2.parsers.hdl.types.StructType
import com.alchitry.labs2.parsers.hdl.values.*
import org.junit.jupiter.api.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

class SignalWriteTests {
    @Test
    fun singleBitWriteTest() {
        val signal = BitListValue("0000", 2, 4, false)
        val newSig =
            signal.write(listOf(SignalSelector.Bits(1..1, SelectionContext.Constant)), BitValue(Bit.B1, false))
        assertEquals(BitListValue("0010", 2, 4, false), newSig)
    }

    @Test
    fun multiBitWriteTest() {
        val signal = BitListValue("0000", 2, 4, false)
        val newSig = signal.write(
            listOf(SignalSelector.Bits(1..2, SelectionContext.Constant)),
            BitListValue("11", 2, 2, false)
        )
        assertEquals(BitListValue("0110", 2, 4, false), newSig)
    }

    @Test
    fun arrayWriteTest() {
        val baseValue = BitListValue("0000", 2, 4, false)
        val arrayValue = ArrayValue(listOf(baseValue, baseValue, baseValue, baseValue))
        val newValue = BitListValue("0110", 2, 4, false)
        val newArray = arrayValue.write(listOf(SignalSelector.Bits(1..1, SelectionContext.Constant)), newValue)
        assertEquals(ArrayValue(listOf(baseValue, newValue, baseValue, baseValue)), newArray)
    }

    @Test
    fun bitValueUndefinedWriteTest() {
        val bit = BitValue(Bit.B0, false)
        assertEquals(UndefinedValue(BitWidth), bit.write(emptyList(), UndefinedValue(BitWidth)))
        assertEquals(UndefinedValue(BitWidth), bit.write(emptyList(), UndefinedValue(UndefinedSimpleWidth())))
        assertFailsWith<IllegalArgumentException> {
            bit.write(emptyList(), UndefinedValue(BitListWidth(4)))
        }
    }

    @Test
    fun structValueUndefinedMemberWriteTest() {
        val structType = StructType(
            "my_bus",
            linkedMapOf(
                "active" to StructMember("active", BitWidth, false),
                "count" to StructMember("count", BitListWidth(8), false)
            ),
            null
        )
        val structValue = StructWidth(structType).filledWith(Bit.B0, false)

        val updated = structValue.write(
            listOf(SignalSelector.Struct("active")),
            UndefinedValue(BitWidth)
        )
        assertEquals(
            StructValue(
                structType,
                mapOf(
                    "active" to UndefinedValue(BitWidth),
                    "count" to BitListValue(0, 8, false)
                )
            ),
            updated
        )

        val wholeUndefined = structValue.write(emptyList(), UndefinedValue(StructWidth(structType)))
        assertEquals(UndefinedValue(StructWidth(structType)), wholeUndefined)
    }

    @Test
    fun arrayValueUndefinedSliceWriteTest() {
        val baseValue = BitListValue("0000", 2, 4, false)
        val arrayValue = ArrayValue(listOf(baseValue, baseValue, baseValue, baseValue))
        val sliceUndefined = UndefinedValue(DefinedArrayWidth(2, BitListWidth(4)))

        val updated = arrayValue.write(
            listOf(SignalSelector.Bits(1..2, SelectionContext.Constant)),
            sliceUndefined
        )
        assertEquals(
            ArrayValue(
                listOf(
                    baseValue,
                    UndefinedValue(BitListWidth(4)),
                    UndefinedValue(BitListWidth(4)),
                    baseValue
                )
            ),
            updated
        )

        val wholeUndefined = arrayValue.write(emptyList(), UndefinedValue(arrayValue.width))
        assertEquals(UndefinedValue(arrayValue.width), wholeUndefined)
    }
}