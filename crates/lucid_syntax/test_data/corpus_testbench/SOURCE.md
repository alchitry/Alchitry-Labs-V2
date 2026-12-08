# Testbench corpus source

These Lucid testbench inputs are extracted from the inline testbench strings in
`TestBenchTests.kt` in the upstream Alchitry-Labs-V2 repository at commit
`c1524e1`:

<https://github.com/alchitry/Alchitry-Labs-V2/blob/c1524e1/src/test/kotlin/basic/TestBenchTests.kt>

The `.luc` files contain the contents of the Kotlin raw strings after
`trimIndent()`, with Kotlin's `${"$"}` interpolation expanded to `$`, trailing
whitespace removed, and a final newline added. The
counter module sources paired with several examples were not included because
they contain no testbench syntax.